use super::*;
use crate::{
    callbacks::{self, AlertParams},
    car_specific::CarSpecificParams,
    controller::{
        car_frame::CarFrame,
        config::{Config, Mode},
        effects::{Personality, Publications},
        Error,
    },
};
use capnp::dynamic_value;
use openpilot_cereal::{
    car_capnp::{car_params, car_state},
    log_capnp::{event, live_calibration_data::Status, onroad_event::EventName as E},
};
use openpilot_logging::Fields;
use openpilot_msgq::VisionStream;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::atomic::{AtomicU32, Ordering},
    time::{Duration, Instant},
};

#[derive(Default)]
struct Params {
    now: f64,
    fault: Option<String>,
    logged: Vec<String>,
}
impl AlertParams for Params {
    fn text(&mut self, _: &str) -> Result<Option<String>, callbacks::Error> {
        Ok(None)
    }
    fn integer(&mut self, _: &str) -> Result<i32, callbacks::Error> {
        Ok(0)
    }
    fn boolean(&mut self, _: &str) -> Result<bool, callbacks::Error> {
        Ok(false)
    }
}
impl CarSpecificParams for Params {
    type Error = callbacks::Error;
    fn get_bool(&mut self, _: &str) -> Result<bool, Self::Error> {
        Ok(false)
    }
    fn put_bool(&mut self, _: &str, _: bool) -> Result<(), Self::Error> {
        Ok(())
    }
}
impl Effects for Params {
    fn jetlink_fault_raw(&mut self) -> Option<String> {
        self.fault.clone()
    }
    fn presence(&mut self, _: &str) -> Result<bool, Error> {
        Ok(false)
    }
    fn wide_camera(&mut self) -> Result<bool, Error> {
        Ok(false)
    }
    fn personality(&mut self) -> Result<Personality, Error> {
        Ok(Personality::standard())
    }
    fn remove(&mut self, _: &str) -> Result<(), Error> {
        Ok(())
    }
    fn offroad(&mut self, _: &str, _: Option<&str>) -> Result<(), Error> {
        Ok(())
    }
    fn event(&mut self, name: &str, _: Fields) -> Result<(), Error> {
        self.logged.push(name.into());
        Ok(())
    }
    fn monotonic(&mut self) -> f64 {
        self.now
    }
    fn timestamp(&mut self) -> Result<u64, Error> {
        Ok((self.now * 1e9) as u64)
    }
    fn available_streams(&mut self) -> Result<Vec<VisionStream>, Error> {
        Ok(Vec::new())
    }
}
struct Ignore;
impl Publications for Ignore {
    fn send(&mut self, _: &str, _: &[u8]) -> Result<(), Error> {
        Ok(())
    }
}

/// Every subscribed service at its own rate through the real 100 Hz frame.
struct Drive {
    controller: Controller,
    effects: Params,
    state: State,
    car: CarFrame,
    names: Vec<&'static str>,
    tick: u64,
    silent: BTreeSet<&'static str>,
    invalid: BTreeSet<&'static str>,
    periods: BTreeMap<&'static str, u64>,
    records: Receiver<Record>,
}

fn message(name: &str, valid: bool, now: f64) -> Vec<u8> {
    let mut message = capnp::message::Builder::new_default();
    let mut root = message.init_root::<event::Builder>();
    root.set_valid(valid);
    root.set_log_mono_time((now * 1e9) as u64);
    let dynamic_value::Builder::Struct(mut root) = root.into() else {
        panic!("Event is a struct");
    };
    if root.reborrow().init_named(name).is_err() {
        root.initn_named(name, 0).unwrap();
    }
    let root = message.get_root::<event::Builder>().unwrap();
    match name {
        "deviceState" => root.init_device_state().set_free_space_percent(50.0),
        "liveCalibration" => {
            let mut calibration = root.init_live_calibration();
            calibration.set_cal_status(Status::Calibrated);
            calibration.init_rpy_calib(3);
        }
        "liveParameters" => root.init_live_parameters().set_valid(true),
        "livePose" => {
            let mut pose = root.init_live_pose();
            pose.set_inputs_o_k(true);
            pose.set_sensors_o_k(true);
            pose.set_posenet_o_k(true);
        }
        _ => {}
    }
    capnp::serialize::write_message_to_words(&message)
}

impl Drive {
    /// Six healthy seconds: rates are settled, selfdrived is engaged and nothing
    /// is recorded yet.
    fn healthy() -> Self {
        let mut cp = capnp::message::Builder::new_default();
        cp.init_root::<car_params::Builder>();
        let config = Config::read(cp.get_root_as_reader().unwrap()).unwrap();
        let mode = Mode {
            replay: false,
            simulation: false,
            testing_closet: false,
            device_type: "mici".into(),
            nvme_present: false,
            branch: "dev-md".into(),
        };
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../openpilot/selfdrive/ui/translations");
        let language =
            openpilot_ui_framework::multilang::Multilang::new(&root, Some("en")).unwrap();
        let mut effects = Params::default();
        let mut controller = Controller::new(config, (mode, language), &mut effects).unwrap();
        controller.initialized = true;
        controller.config.passive = false;
        let (sink, records) = mpsc::sync_channel(64);
        controller.comm_log.sink = Some(sink);
        let (state, names) = {
            let (names, options) = controller.subscription();
            let state = State::new(&names, options).unwrap();
            let names = state.topics().iter().map(|t| t.service.name).collect();
            (state, names)
        };
        let mut car = capnp::message::Builder::new_default();
        let mut cs = car.init_root::<car_state::Builder>();
        cs.set_can_valid(true);
        let mut cruise = cs.init_cruise_state();
        cruise.set_available(true);
        cruise.set_enabled(true);
        let mut drive = Self {
            controller,
            effects,
            state,
            car: CarFrame::read(capnp::serialize::write_message_to_words(&car)).unwrap(),
            names,
            tick: 1000,
            silent: BTreeSet::new(),
            invalid: BTreeSet::new(),
            periods: BTreeMap::new(),
            records,
        };
        for _ in 0..600 {
            drive.receive();
        }
        assert!(drive.state.all_checks(&[]).unwrap());
        drive.frame();
        assert!(drive.written().is_empty());
        assert_eq!(drive.controller.events.names(), [E::PcmEnable]);
        assert!(drive.controller.enabled);
        drive
    }
    fn receive(&mut self) {
        self.tick += 1;
        let now = self.tick as f64 * 0.01;
        self.effects.now = now;
        let mut batch = Vec::new();
        for (name, topic) in self.names.iter().zip(self.state.topics()) {
            let frequency = topic.service.frequency;
            if frequency < 1e-5 || *name == "alertDebug" || self.silent.contains(name) {
                continue;
            }
            let period = self
                .periods
                .get(name)
                .copied()
                .unwrap_or(((100.0 / frequency).round() as u64).max(1));
            if self.tick.is_multiple_of(period) {
                batch.push(message(name, !self.invalid.contains(name), now));
            }
        }
        self.state.update(now, &batch).unwrap();
    }
    fn frame(&mut self) {
        self.receive();
        self.controller
            .step(
                (&self.car, &mut self.state, false),
                &mut self.effects,
                &mut Ignore,
            )
            .unwrap();
    }
    fn frames(&mut self, count: usize) {
        for _ in 0..count {
            self.frame();
        }
    }
    fn raised(&self, event: E) -> bool {
        self.controller.events.names().contains(&event)
    }
    fn written(&self) -> Vec<Value> {
        self.records
            .try_iter()
            .map(|record| serde_json::to_value(record).unwrap())
            .collect()
    }
}
fn reasons(records: &[Value]) -> Vec<&str> {
    records
        .iter()
        .map(|record| record["reason"].as_str().unwrap())
        .collect()
}

static NEXT: AtomicU32 = AtomicU32::new(0);
struct Directory(PathBuf);
impl Directory {
    fn new() -> Self {
        let next = NEXT.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("selfdrived-comm-{}-{next}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn log(&self) -> PathBuf {
        self.0.join("comm.jsonl")
    }
    fn previous(&self) -> PathBuf {
        self.0.join("comm.previous.jsonl")
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn jetlink_fault_is_recorded_with_its_file_and_clears_when_it_expires() {
    let mut drive = Drive::healthy();
    // An expired file is only context and raises nothing.
    drive.effects.fault = Some(format!("{:.17}", drive.effects.now - 10.0));
    drive.frame();
    assert!(!drive.raised(E::CommIssue));
    assert!(drive.written().is_empty());

    let written = drive.effects.now;
    drive.effects.fault = Some(format!("{written:.17}\n"));
    drive.frame();
    assert!(drive.raised(E::CommIssue));
    let records = drive.written();
    assert_eq!(reasons(&records), ["jetlink_fault"]);
    let record = &records[0];
    assert_eq!(record["event_name"], "commIssue");
    assert_eq!(record["enabled"], true);
    assert_eq!(record["state"], "enabled");
    assert_eq!(record["lagging"], false);
    assert_eq!(record["model_starting_current"], false);
    assert_eq!(record["jetlink_handoff_blocked"], false);
    assert_eq!(record["jetlink_fault_raw"], format!("{written:.17}"));
    assert_eq!(record["jetlink_fault_age_s"], 0.01);
    assert_eq!(record["mono_s"], drive.effects.now);
    assert_eq!(record["frame"], drive.state.frame());
    assert!(record["wall_s"].as_f64().unwrap() > 1e9);
    for list in ["invalid", "not_alive", "not_freq_ok"] {
        assert!(record[list].as_array().unwrap().is_empty());
    }
    let topics = record["topics"].as_object().unwrap();
    assert_eq!(topics.len(), CONTEXT_TOPICS.len());
    let model = &topics["modelV2"];
    assert_eq!(model["valid"], true);
    assert_eq!(model["seen"], true);
    assert_eq!(model["avg_hz"], 20.0);
    assert_eq!(model["recent_hz"], 20.0);
    assert!(model["receive_age_ms"].as_f64().unwrap() < 50.0);
    assert!(model["receive_frame"].as_i64().unwrap() > 0);
    // selfdrived's own commIssue log line exists only for the third site.
    assert!(drive.effects.logged.is_empty());

    // A second fault is a new cause; expiry five seconds later is a clear.
    drive.frames(10);
    drive.effects.fault = Some(format!("{:.17}", drive.effects.now));
    drive.frame();
    assert_eq!(reasons(&drive.written()), ["jetlink_fault"]);
    drive.frames(510);
    assert!(!drive.raised(E::CommIssue));
    let records = drive.written();
    let last = records.last().unwrap();
    assert_eq!(last["reason"], "cleared");
    assert_eq!(last["cleared_reason"], "jetlink_fault");
    assert_eq!(last["event_name"], "commIssue");
    assert!((5000.0..5300.0).contains(&last["active_ms"].as_f64().unwrap()));
}

#[test]
fn unreadable_fault_text_is_bounded_and_has_no_age() {
    let mut drive = Drive::healthy();
    drive.effects.fault = Some("\u{ac00}\"\n".repeat(1000));
    drive.invalid.insert("radarState");
    drive.frames(5);
    let record = &drive.written()[0];
    assert_eq!(record["reason"], "radar_invalid");
    let raw = record["jetlink_fault_raw"].as_str().unwrap();
    assert_eq!(raw.chars().count(), MAX_FAULT_CHARS);
    assert!(record["jetlink_fault_age_s"].is_null());
}

#[test]
fn invalid_radar_is_its_own_cause_and_not_the_overall_check() {
    let mut drive = Drive::healthy();
    drive.invalid.insert("radarState");
    drive.frames(5);
    assert!(drive.raised(E::CommIssue));
    let records = drive.written();
    assert_eq!(reasons(&records), ["radar_invalid"]);
    assert_eq!(records[0]["event_name"], "commIssue");
    assert_eq!(records[0]["invalid"], serde_json::json!(["radarState"]));
    assert_eq!(records[0]["topics"]["radarState"]["valid"], false);
    assert_eq!(records[0]["topics"]["radarState"]["alive"], true);
    assert!(drive.effects.logged.is_empty());
    drive.invalid.clear();
    drive.frames(5);
    assert!(!drive.raised(E::CommIssue));
    let records = drive.written();
    assert_eq!(reasons(&records), ["cleared"]);
    assert_eq!(records[0]["cleared_reason"], "radar_invalid");
    assert_eq!(records[0]["active_ms"], 50.0);
}

#[test]
fn overall_check_names_the_dead_the_invalid_and_the_slow_service() {
    let mut drive = Drive::healthy();
    drive.silent.insert("driverAssistance");
    drive.frames(60);
    assert!(drive.raised(E::CommIssue));
    let records = drive.written();
    assert_eq!(reasons(&records), ["comm_issue_alive"]);
    assert_eq!(records[0]["event_name"], "commIssue");
    assert_eq!(
        records[0]["not_alive"],
        serde_json::json!(["driverAssistance"])
    );
    let topic = &records[0]["topics"]["driverAssistance"];
    assert_eq!(topic["alive"], false);
    assert_eq!(topic["receive_age_ms"], 500.0);
    assert_eq!(drive.effects.logged, ["commIssue"]);

    let mut drive = Drive::healthy();
    drive.invalid.insert("longitudinalPlan");
    drive.frames(6);
    assert!(drive.raised(E::CommIssue));
    let records = drive.written();
    assert_eq!(reasons(&records), ["comm_issue_valid"]);
    assert_eq!(records[0]["event_name"], "commIssue");
    assert_eq!(
        records[0]["invalid"],
        serde_json::json!(["longitudinalPlan"])
    );

    let mut drive = Drive::healthy();
    drive.periods.insert("driverAssistance", 20);
    let mut frames = 0;
    while !drive.raised(E::CommIssueAvgFreq) {
        drive.frame();
        frames += 1;
        assert!(frames < 1000);
    }
    assert!(!drive.raised(E::CommIssue));
    let records = drive.written();
    assert_eq!(reasons(&records), ["comm_issue_freq"]);
    assert_eq!(records[0]["event_name"], "commIssueAvgFreq");
    assert_eq!(
        records[0]["not_freq_ok"],
        serde_json::json!(["driverAssistance"])
    );
    let topic = &records[0]["topics"]["driverAssistance"];
    assert_eq!(topic["freq_ok"], false);
    assert_eq!(topic["min_hz"], 16.0);
    assert_eq!(topic["max_hz"], 24.0);
    assert!(topic["avg_hz"].as_f64().unwrap() < 16.0);
}

#[test]
fn an_ignored_service_is_never_reported_as_the_cause() {
    let mut drive = Drive::healthy();
    drive.silent.insert("liveTracks");
    drive.invalid.insert("longitudinalPlan");
    drive.frames(500);
    assert!(!drive.state.topic("liveTracks").unwrap().alive);
    for record in drive.written() {
        assert_eq!(record["invalid"], serde_json::json!(["longitudinalPlan"]));
        assert_eq!(record["not_alive"], serde_json::json!([]));
        assert!(record["topics"].get("liveTracks").is_none());
    }
}

#[test]
fn an_unchanged_cause_is_repeated_once_a_second_and_a_changed_one_at_once() {
    let mut drive = Drive::healthy();
    drive.invalid.insert("longitudinalPlan");
    drive.frames(5);
    assert_eq!(reasons(&drive.written()), ["comm_issue_valid"]);
    drive.frames(95);
    assert!(drive.written().is_empty());
    drive.frames(200);
    assert_eq!(reasons(&drive.written()), ["comm_issue_valid"; 2]);
    // One more invalid service changes the cause without waiting for a repeat.
    drive.invalid.insert("driverAssistance");
    drive.frames(6);
    let records = drive.written();
    assert_eq!(reasons(&records), ["comm_issue_valid"]);
    assert_eq!(records[0]["invalid"].as_array().unwrap().len(), 2);
    assert!(records[0]["active_ms"].as_f64().unwrap() > 2900.0);
}

#[test]
fn a_cause_flapping_every_frame_is_capped_and_says_how_much_was_withheld() {
    let mut drive = Drive::healthy();
    let fault = format!("{:.17}", drive.effects.now);
    for frame in 0..99 {
        drive.effects.fault = (frame % 2 == 0).then(|| fault.clone());
        drive.frame();
        assert_eq!(drive.raised(E::CommIssue), frame % 2 == 0);
    }
    let records = drive.written();
    assert_eq!(records.len(), MAX_RECORDS_PER_S as usize);
    assert_eq!(
        reasons(&records[..4]),
        ["jetlink_fault", "cleared", "jetlink_fault", "cleared"]
    );
    drive.effects.fault = Some(fault);
    drive.frames(2);
    let records = drive.written();
    assert_eq!(reasons(&records), ["jetlink_fault"]);
    assert!(records[0]["suppressed"].as_u64().unwrap() > 30);
}

#[test]
fn a_full_queue_or_a_dead_worker_leaves_events_and_state_unchanged() {
    // The same frames with the log off, blocked and dead must agree.
    let mut outcomes = Vec::new();
    for sink in 0..3 {
        let mut drive = Drive::healthy();
        let (full, blocked) = mpsc::sync_channel(0);
        drive.controller.comm_log.sink = (sink > 0).then_some(full);
        if sink == 2 {
            drop(blocked);
        }
        drive.invalid.insert("radarState");
        let mut seen = Vec::new();
        for _ in 0..320 {
            drive.frame();
            seen.push((
                drive.controller.events.names().to_vec(),
                drive.controller.enabled,
                drive.controller.alerts.current().alert_type.clone(),
            ));
        }
        assert_eq!(drive.controller.comm_log.sink.is_some(), sink == 1);
        outcomes.push(seen);
    }
    assert!(outcomes[0]
        .iter()
        .any(|frame| frame.2 == "commIssue/softDisable"));
    assert!(!outcomes[0].last().unwrap().1);
    assert!(outcomes[1] == outcomes[0] && outcomes[2] == outcomes[0]);
}

#[test]
fn the_log_rotates_into_one_previous_file_and_stays_bounded() {
    let directory = Directory::new();
    let (path, previous) = (directory.log(), directory.previous());
    for index in 0..10 {
        let line = format!("{index:03}\n");
        append(&path, &previous, line.as_bytes(), 12).unwrap();
        assert!(fs::metadata(&path).unwrap().len() <= 12);
    }
    assert_eq!(fs::read_to_string(&previous).unwrap(), "006\n007\n008\n");
    assert_eq!(fs::read_to_string(&path).unwrap(), "009\n");
    append(&path, &previous, &[b'x'; 13], 12).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), "009\n");
    assert_eq!(fs::read_dir(&directory.0).unwrap().count(), 2);
    assert_eq!(
        Path::new(PATH).with_extension("previous.jsonl"),
        Path::new("/dev/shm/carrot-selfdrived-comm-issue.previous.jsonl")
    );
}

#[test]
fn the_worker_writes_one_json_line_per_record() {
    let directory = Directory::new();
    let mut drive = Drive::healthy();
    drive.controller.start_comm_diagnostics(&directory.log());
    drive.invalid.insert("radarState");
    drive.frames(5);
    drive.invalid.clear();
    drive.frames(5);
    let deadline = Instant::now() + Duration::from_secs(10);
    let text = loop {
        let text = fs::read_to_string(directory.log()).unwrap_or_default();
        if text.matches('\n').count() == 2 || Instant::now() > deadline {
            break text;
        }
        thread::sleep(Duration::from_millis(5));
    };
    let records: Vec<Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(reasons(&records), ["radar_invalid", "cleared"]);
}

#[test]
fn an_unwritable_log_never_fails_or_delays_the_controller() {
    let directory = Directory::new();
    // The log path is a directory: every append fails.
    fs::create_dir(directory.log()).unwrap();
    assert!(append(
        &directory.log(),
        &directory.previous(),
        b"x\n",
        MAX_LOG_BYTES
    )
    .is_err());
    // A full log that cannot be rotated must stop growing.
    let full = directory.0.join("full.jsonl");
    fs::write(&full, "full").unwrap();
    assert!(append(&full, &directory.log(), b"x\n", 4).is_err());
    assert_eq!(fs::read_to_string(&full).unwrap(), "full");

    let mut drive = Drive::healthy();
    for path in [directory.log(), directory.0.join("missing/comm.jsonl")] {
        let (sink, records) = mpsc::sync_channel(32);
        let worker = spawn(path, records).unwrap();
        drive.controller.comm_log.sink = Some(sink);
        drive.invalid.insert("radarState");
        drive.frames(20);
        assert!(drive.raised(E::CommIssue));
        assert!(drive.controller.comm_log.active[1].is_some());
        // Failed writes neither end the worker nor disable the log.
        assert!(!worker.is_finished());
        drive.controller.comm_log.sink = None;
        worker.join().unwrap();
    }
}
