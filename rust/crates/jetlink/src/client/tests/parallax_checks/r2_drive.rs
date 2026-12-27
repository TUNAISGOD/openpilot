use super::*;
use crate::transition::{ControlState, Source};
use std::{fs, sync::atomic::Ordering};

const R2: Grid8 = Grid8::NooV8R2;
const APPROVAL: &str = "nx4-r2-parked-v1.json";

fn peer() -> Value {
    let mut hello = nx4_peer(R2.id());
    // Session._greet resets the request, so engine_state is "none" even
    // when the process-wide EngineHost already has the exact loaded plan.
    hello["engine_state"] = json!("none");
    hello["telemetry"] = json!({"carrot_health":{"severity":"ok","age_s":0.1}});
    hello
}

fn state() -> Value {
    json!({"engine_state":"ready","loaded":R2.model(),"carrot_health":{"severity":"ok","age_s":0.1}})
}

fn warmup(cache: &Path) -> Client<AppWire> {
    let mut client = usb(
        cache,
        peer(),
        serde_json::to_value(R2.spec().unwrap()).unwrap(),
        grid::REPLY,
        true,
    );
    // No live receiver in tests. Emulate the pinned ALREADY acknowledgement.
    client.app.as_mut().unwrap().release_check = |_, keep| keep();
    client
}

fn approved() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path();
    px::save_grid8(cache, R2.id(), true).unwrap();
    let mut parked = warmup(cache);
    parked.connect().unwrap();
    assert_eq!(parked.transport.sent.len(), 39);
    assert_eq!(px::profile(cache).current_id, Some(R2.id()));
    assert!(R2.spec().unwrap().extra_inputs.is_empty());
    assert_eq!(
        selection::approved(cache).unwrap(),
        Some(R2.spec().unwrap())
    );
    assert!(cache.join(APPROVAL).exists());
    // New kernel boot. Preserve the saved choice, selected.json and release.
    let boot = cache.join("nx4-switch-boot");
    let mut previous: Value = serde_json::from_slice(&fs::read(&boot).unwrap()).unwrap();
    previous["boot"] = json!("previous");
    fs::write(boot, serde_json::to_vec(&previous).unwrap()).unwrap();
    assert_eq!(px::profile(cache).current_id, None);
    dir
}

fn drive(cache: &Path) -> Client<AppWire> {
    let mut client = warmup(cache);
    let app = client.app.as_mut().unwrap();
    app.parked = Arc::new(|| false);
    app.drive = Arc::new(|| true);
    let replies = &mut client.transport.replies;
    for message in replies.iter_mut().skip(1) {
        message.header.sequence += 1;
    }
    replies.insert(1, json_reply(2, 2, peer()));
    replies.push_back(json_reply(13, 41, state()));
    client
}

fn kinds(client: &Client<AppWire>) -> Vec<u16> {
    client
        .transport
        .sent
        .iter()
        .map(|m| Header::decode(m[..32].try_into().unwrap()).unwrap().kind)
        .collect()
}

fn rejected(client: &mut Client<AppWire>) -> Error {
    let cache = client.app.as_ref().unwrap().cache.clone();
    let selected = || fs::read(cache.join("selected.json")).ok();
    let before = selected();
    let err = client.connect().unwrap_err();
    assert!(client.transport.closed && !client.ready);
    assert_ne!(client.status.lock().unwrap()["state"], "ready");
    assert_eq!(px::profile(&cache).current_id, None);
    assert_eq!(selected(), before);
    err
}

#[test]
fn drive_can_confirm_the_installed_v8_boot_but_only_a_fresh_runtime_can_qualify_r2() {
    let dir = approved();
    let mut client = drive(dir.path());
    let mut gate = peer();
    gate["carrot_boot_update_v1"] = json!(true);
    gate["usb_source_commit"] = json!(px::NX4_BASE);
    client.transport.replies[0] = json_reply(2, 1, gate);
    client.transport.replies[1] = json_reply(13, 3, json!({"carrot_update":{"state":"ready"}}));

    // Even a gate advertising the saved r2 closes after the signed V8 check.
    // It cannot consume the D attempt, bind an engine or publish ready.
    assert!(matches!(rejected(&mut client), Error::Closed));
    assert_eq!(kinds(&client), [1, 0x4003, 12]);
    let (_, release) = packet(&client.transport.sent[1]);
    assert_eq!(release["source_commit"], px::NX4_BASE);
    assert!(release["signature"].is_string());
    assert_eq!(
        client.status.lock().unwrap()["host_update"]["state"],
        "ready"
    );

    let mut runtime = drive(dir.path());
    runtime.connect().unwrap();
    assert_eq!(kinds(&runtime).iter().filter(|k| **k == 8).count(), 37);
    assert!(runtime.ready);
}

#[test]
fn drive_boot_gate_refuses_unknown_missing_or_different_installed_commit() {
    let dir = approved();
    for source in [
        None,
        Some(Value::Null),
        Some(json!("unknown")),
        Some(json!("0".repeat(40))),
        Some(json!(px::SOURCE)),
        Some(json!(R2.source())),
    ] {
        let mut client = drive(dir.path());
        let mut gate = json!({"protocol":2, "carrot_host":"jetson", "carrot_boot_update_v1":true});
        if let Some(value) = source {
            gate["usb_source_commit"] = value;
        }
        client.transport.replies[0] = json_reply(2, 1, gate);
        assert!(matches!(
            rejected(&mut client),
            Error::Contract("orin_park_required")
        ));
        assert_eq!(kinds(&client), [1]);
    }
}

#[test]
fn approved_drive_rechecks_loaded_hello_qualifies_then_rejoins_in_one_frame() {
    for preloading in [false, true] {
        let dir = approved();
        let cache = dir.path();
        let selected = fs::read(cache.join("selected.json")).unwrap();
        let approval = fs::read(cache.join(APPROVAL)).unwrap();
        let mut client = drive(cache);
        let offset = usize::from(preloading);
        if preloading {
            let mut initial = peer();
            initial["loaded"] = Value::Null;
            let replies = &mut client.transport.replies;
            replies[0] = json_reply(2, 1, initial);
            for message in replies.iter_mut().skip(1) {
                message.header.sequence += 1;
            }
            replies.insert(1, json_reply(13, 2, state()));
        }
        let identity = client.connect().unwrap();
        assert_eq!(identity["grid8_profile"], R2.id());
        assert!(client.ready);
        assert_eq!(client.last_frame, None);
        assert_eq!(px::profile(cache).current_id, Some(R2.id()));
        let sent = &client.transport.sent;
        assert_eq!(sent.len(), 41 + offset);
        if preloading {
            assert_eq!(packet(&sent[1]).0, 12);
        }
        assert_eq!(packet(&sent[0]), packet(&sent[1 + offset]));
        assert!(packet(&sent[0]).1.get("tuna_nx4_select_v1").is_none());
        let (kind, request) = packet(&sent[2 + offset]);
        assert_eq!(kind, 3);
        assert_eq!(request["sha256"], R2.model());
        for (i, frame) in sent[3 + offset..40 + offset].iter().enumerate() {
            assert_eq!(
                Header::decode(frame[..32].try_into().unwrap())
                    .unwrap()
                    .kind,
                8
            );
            assert_eq!(wire::word(frame, 32), i as u32);
            assert_eq!(wire::word(frame, 36), u32::from(i == 0 || i == 36));
        }
        assert_eq!(packet(sent.last().unwrap()).0, 12);
        assert_eq!(fs::read(cache.join("selected.json")).unwrap(), selected);
        assert_eq!(fs::read(cache.join(APPROVAL)).unwrap(), approval);
        let mut rejoin = usb(
            cache,
            peer(),
            serde_json::to_value(R2.spec().unwrap()).unwrap(),
            grid::REPLY,
            false,
        );
        rejoin.connect().unwrap();
        assert_eq!(kinds(&rejoin), [1, 3, 8]);
    }
}

#[test]
fn missing_release_confirmation_keeps_parked_setup_and_rejoin_but_never_grants_drive() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path();
    px::save_grid8(cache, R2.id(), true).unwrap();
    let mut parked = warmup(cache);
    parked.app.as_mut().unwrap().release_check = |_, _| false;
    parked.connect().unwrap();
    assert!(!cache.join(APPROVAL).exists());
    let mut rejoin = usb(
        cache,
        peer(),
        serde_json::to_value(R2.spec().unwrap()).unwrap(),
        grid::REPLY,
        false,
    );
    rejoin.connect().unwrap();
    assert_eq!(kinds(&rejoin), [1, 3, 8]);
    px::save_grid8(cache, R2.id(), true).unwrap();
    let mut changed = drive(cache);
    assert!(changed.connect().is_err());
    assert_eq!(kinds(&changed), [1, 12]);
}

#[test]
fn extra_input_rollback_guard_and_parked_grant_are_independent() {
    let dir = approved();
    let cache = dir.path();
    let selected = fs::read(cache.join("selected.json")).unwrap();
    let proof = fs::read(cache.join(APPROVAL)).unwrap();
    let conditioned = crate::model_spec::ModelSpec::parse(include_bytes!(
        "../../../../data/behavior_conditioning.json"
    ))
    .unwrap();
    assert!(!conditioned.extra_inputs.is_empty());
    selection::remember(cache, &conditioned).unwrap();
    assert_eq!(fs::read(cache.join("selected.json")).unwrap(), selected);
    assert_eq!(fs::read(cache.join(APPROVAL)).unwrap(), proof);
    // Losing the optional file cannot disable P or replace the legacy record.
    fs::remove_file(cache.join(APPROVAL)).unwrap();
    fs::create_dir(cache.join(APPROVAL)).unwrap();
    warmup(cache).connect().unwrap();
    assert_eq!(px::profile(cache).current_id, Some(R2.id()));
    assert_eq!(fs::read(cache.join("selected.json")).unwrap(), selected);
}

#[test]
fn no_drive_permission_from_an_old_selection_alone_or_another_choice() {
    let dir = approved();
    let cache = dir.path();
    let path = cache.join(APPROVAL);
    let proof: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    for key in [
        "request",
        "source",
        "model",
        "profile",
        "spec",
        "plan",
        "release",
        "capability",
    ] {
        let mut wrong = proof.clone();
        wrong[key] = json!("different");
        fs::write(&path, wrong.to_string()).unwrap();
        let mut client = drive(cache);
        rejected(&mut client);
        assert_eq!(kinds(&client), [1, 12], "{key}");
    }
    fs::remove_file(&path).unwrap();
    let mut old = drive(cache);
    rejected(&mut old);
    assert_eq!(kinds(&old), [1, 12]);
    fs::write(&path, proof.to_string()).unwrap();
    selection::remember(cache, &jetson_pick::ls2_spec().unwrap()).unwrap();
    let mut ls2 = drive(cache);
    rejected(&mut ls2);
    assert_eq!(kinds(&ls2), [1, 12]);
    fs::remove_file(cache.join("selected.json")).unwrap();
    let mut fresh = drive(cache);
    rejected(&mut fresh);
    assert_eq!(kinds(&fresh), [1, 12]);
    selection::remember(cache, &R2.spec().unwrap()).unwrap();
    for id in [Px421.id(), R2.id()] {
        px::save_grid8(cache, id, true).unwrap();
        let mut changed = drive(cache);
        rejected(&mut changed);
        assert_eq!(kinds(&changed), [1, 12]);
    }
}

#[test]
fn unhealthy_changed_or_updating_peers_cannot_start_drive_inference() {
    let dir = approved();
    for (key, value) in [
        ("loaded", json!(jetson_pick::LS2_SHA)),
        ("loaded", json!(Px421.model())),
        (NX4_LINK, json!(Px421.id())),
        ("carrot_source_commit", json!(grid::R2_PX420_SOURCE)),
        (grid::R2_PLAN_KEY, json!(grid::MODEL_SHA)),
        (R2.capability(), json!(grid::SPEC_SHA)),
        (Px421.capability(), json!(grid::SPEC_SHA)),
        ("engine_state", json!("failed")),
        ("carrot_boot_update_v1", json!(true)),
        ("protocol", json!(3)),
        ("carrot_aux_v1", json!(false)),
        ("carrot_nav_u8_v1", json!(false)),
        ("telemetry", json!({"carrot_health":{"severity":"error"}})),
        ("severity", json!("error")),
        (PROBE_KEY, json!(true)),
    ] {
        let mut changed = peer();
        changed[key] = value;
        let mut client = drive(dir.path());
        client.transport.replies[0] = json_reply(2, 1, changed);
        rejected(&mut client);
        assert!(kinds(&client).iter().all(|k| matches!(k, 1 | 12)), "{key}");
        assert_eq!(
            kinds(&client).iter().filter(|k| **k == 1).count(),
            1,
            "{key}"
        );
    }
    let mut base = drive(dir.path());
    base.transport.replies[0] = json_reply(2, 1, nx4_peer("base"));
    rejected(&mut base);
    assert_eq!(kinds(&base), [1, 12]);
    let mut serial = drive(dir.path());
    serial.app.as_mut().unwrap().release_check = |_, _| false;
    assert!(matches!(
        rejected(&mut serial),
        Error::Contract("park before changing the Orin model")
    ));
    assert_eq!(kinds(&serial), [1]);
}

#[test]
fn no_cached_load_or_stale_confirmation_and_no_usb_retry_after_failure() {
    for reason in [
        "not-drive",
        "stale",
        "loading",
        "bad-spec",
        "forecast",
        "late",
        "over",
        "failed",
        "timeout",
        "changed",
        "health",
    ] {
        let dir = approved();
        let mut client = drive(dir.path());
        let replies = &mut client.transport.replies;
        match reason {
            "not-drive" => client.app.as_mut().unwrap().drive = Arc::new(|| false),
            "stale" => {
                let mut next = peer();
                next["loaded"] = Value::Null;
                replies[1] = json_reply(2, 2, next);
            }
            "loading" => {
                replies[2] = json_reply(4, 3, json!({"state":"loading","sha256":R2.model()}))
            }
            "bad-spec" => {
                let mut spec = R2.spec().unwrap();
                spec.frame_skip = 2;
                replies[2] = json_reply(
                    4,
                    3,
                    json!({"state":"ready","sha256":R2.model(),"spec":spec}),
                );
            }
            "forecast" => {
                for n in 30..36 {
                    replies[3 + n] = reply(4 + n as u32, n as u32, 0, &[0.; grid::REPLY]);
                }
            }
            "late" => replies[8].payload[16..20].copy_from_slice(&50_000u32.to_le_bytes()),
            "over" => replies[8].payload[16..20].copy_from_slice(&50_001u32.to_le_bytes()),
            "failed" => replies[8] = reply(9, 5, 3, &[]),
            "timeout" => replies.truncate(8),
            "changed" | "health" => {
                let mut end = state();
                if reason == "changed" {
                    end["loaded"] = json!(Px421.model());
                } else {
                    end["carrot_health"]["severity"] = json!("error");
                }
                replies[40] = json_reply(13, 41, end);
            }
            _ => unreachable!(),
        }
        let err = rejected(&mut client);
        let frames = kinds(&client).iter().filter(|k| **k == 8).count();
        match reason {
            "forecast" => {
                // r2 rejects the first missing eligible forecast in Session::finish.
                assert!(
                    matches!(err, Error::Contract("Grid8 reply identity")),
                    "{err}"
                );
                assert_eq!(frames, 31);
            }
            "late" | "over" | "failed" | "timeout" => assert_eq!(frames, 6, "{reason}"),
            "changed" | "health" => assert_eq!(frames, 37),
            _ => assert_eq!(frames, 0, "{reason}"),
        }
        assert!(!px::profile(dir.path()).failed);
        let mut next = drive(dir.path());
        rejected(&mut next);
        assert_eq!(kinds(&next), [1, 12], "{reason}");
        warmup(dir.path()).connect().unwrap();
    }
}

struct Paced {
    wire: AppWire,
    socket: std::path::PathBuf,
    status: Arc<std::sync::Mutex<Value>>,
    delay: Duration,
    ticks: u32,
}
impl Transport for Paced {
    fn send(&mut self, bytes: &[u8], deadline: Deadline) -> Result<(), Error> {
        let header = Header::decode(bytes[..32].try_into().unwrap())?;
        if self.wire.replies.is_empty() && self.socket.exists() {
            // After approval, answer idle polls and real Runtime RPCs. Count
            // fresh camera history separately from the synthetic warmup.
            let response = match header.kind {
                12 => json_reply(13, header.sequence, state()),
                8 => {
                    if wire::word(bytes, 36) & 1 != 0 {
                        self.ticks = 0;
                    }
                    self.ticks += 1;
                    let mut row = vec![0.; grid::REPLY];
                    if self.ticks >= 31 {
                        row[grid::PREFIX..grid::ACTION_END].copy_from_slice(&[2., -0.5, 0.002, 0.]);
                        row[grid::ACTION_END..grid::ACTION_END + 5]
                            .copy_from_slice(&[0., 5., 10., 15., 20.]);
                    }
                    reply(header.sequence, wire::word(bytes, 32), 0, &row)
                }
                kind => panic!("unexpected post-approval message {kind}"),
            };
            self.wire.replies.push_back(response);
            return Ok(());
        }
        assert!(!self.socket.exists());
        if header.kind == 8 {
            assert!(deadline.remaining()? <= crate::runtime::WARM_FRAME);
            let status = self.status.lock().unwrap();
            assert_eq!(status["state"], "loading");
            assert!(status["grid8_profile"].is_null());
        }
        self.wire.send(bytes, deadline)
    }
    fn receive(&mut self, deadline: Deadline) -> Result<Message, Error> {
        let msg = self.wire.receive(deadline)?;
        if msg.header.kind == 9 && self.ticks == 0 {
            std::thread::sleep(self.delay);
            deadline.remaining()?;
        }
        Ok(msg)
    }
    fn close(&mut self) {
        self.wire.close();
    }
}

fn paced(cache: &Path, ms: u64) -> Client<Paced> {
    let client = drive(cache);
    let mut paced = Client::new(Paced {
        wire: client.transport,
        socket: cache.join("owner.sock"),
        status: client.status.clone(),
        delay: Duration::from_millis(ms),
        ticks: 0,
    });
    paced.app = client.app;
    paced.status = client.status;
    paced
}

#[test]
fn real_timeout_never_exposes_ready_or_retries_an_inference() {
    let dir = approved();
    let mut client = paced(dir.path(), 55);
    assert!(matches!(client.connect(), Err(Error::Deadline)));
    assert_eq!(client.transport.wire.sent.len(), 4);
    assert!(client.dead() && !client.ready);
    assert_ne!(client.status.lock().unwrap()["state"], "ready");
    assert_eq!(px::profile(dir.path()).current_id, None);
}

#[test]
fn owner_keeps_socket_closed_and_runtime_native_through_all_drive_frames() {
    use crate::{
        parallax::{Motion, SideSampler},
        runtime::{FrameInput, Runtime, WARM_JOIN_FRAMES},
    };
    let dir = approved();
    let client = paced(dir.path(), 28);
    let path = client.transport.socket.clone();
    let mut runtime = Runtime::new(&path).unwrap();
    let mut server = crate::owner::Server::spawn(client, &path).unwrap();
    let start = Instant::now();
    let mut max_tick = Duration::ZERO;
    let mut frame = 0;
    let input = |frame| FrameInput {
        controls: ControlState {
            join_allowed: false,
            warm_join: true,
        },
        frame,
        source_sof: crate::now_ns(),
        prepare_only: false,
        camera_ready: true,
        reverse: false,
        desire: [0.; 8],
        traffic: [1., 0.],
        action: [0.; 2],
        navigation: [0.; 47],
        navigation_mode: 1,
        speed: 15.,
        route_id: 0,
        route_changed_ns: 0,
    };
    while !server.ready.load(Ordering::Acquire) {
        let now = Instant::now();
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "{}",
            server.error.lock().unwrap()
        );
        runtime.begin(input(frame), || panic!("no warp before owner approval"));
        assert!(!runtime.awaiting_frame());
        assert_eq!(runtime.status.decision.source, Source::Native);
        assert!(!runtime.status.validated && runtime.grid8_receipt().is_none());
        runtime.count_native_output();
        assert!(runtime.finish(None).is_none());
        frame += 1;
        max_tick = max_tick.max(now.elapsed());
        std::thread::sleep(Duration::from_millis(50).saturating_sub(now.elapsed()));
    }
    eprintln!(
        "owner warmup {:?}, native polls {frame}, max runtime poll {max_tick:?}",
        start.elapsed()
    );
    assert!(frame >= 15 && max_tick < crate::runtime::WARM_FRAME);
    // Continue on the very same runtime, including the normal socket retry.
    let mut side = SideSampler::default();
    let mut shadow = 0;
    loop {
        let now = Instant::now();
        assert!(
            start.elapsed() < Duration::from_secs(12),
            "shadow {shadow}, owner {}",
            server.error.lock().unwrap()
        );
        let motion = Motion {
            mode: 2,
            speed: 15.,
            curvature: 0.,
            left: false,
            right: false,
            left_blindspot: false,
            right_blindspot: false,
            frame,
            eof: u64::from(frame) * 50_000_000,
        };
        let mut warped = false;
        runtime.begin_with_parallax(
            input(frame),
            |_| {
                warped = true;
                Ok(())
            },
            || {
                side.sample(
                    motion,
                    &[0; 4],
                    [2, 2, 2],
                    [1., 0., 0., 0., 1., 0., 0., 0., 1.],
                )
            },
        );
        if runtime.status.decision.source == Source::Jetlink {
            assert_eq!(shadow, WARM_JOIN_FRAMES);
            assert!(runtime.awaiting_frame() && runtime.finish(None).is_some());
            assert_eq!(runtime.grid8_receipt().unwrap().0, R2);
            assert!(runtime.grid8_on_time(now));
            eprintln!(
                "first r2 result {:?}, shadow frames {shadow}",
                start.elapsed()
            );
            break;
        }
        shadow += u32::from(warped);
        assert!(runtime.grid8_receipt().is_none() && runtime.finish(None).is_none());
        runtime.count_native_output();
        frame += 1;
        std::thread::sleep(Duration::from_millis(50).saturating_sub(now.elapsed()));
    }
    drop(runtime);
    server.stop(Duration::from_secs(2)).unwrap();
}

#[test]
fn losing_drive_or_the_saved_choice_during_warmup_cancels_approval() {
    for change in [false, true] {
        let dir = approved();
        let mut client = drive(dir.path());
        let path = dir.path().to_owned();
        let status = client.status.clone();
        client.app.as_mut().unwrap().drive = Arc::new(move || {
            if status.lock().unwrap()["preparation"]["stage"] != "warmup" {
                return true;
            }
            if change {
                px::save_grid8(&path, Px421.id(), true).unwrap();
            }
            change
        });
        rejected(&mut client);
        assert_eq!(kinds(&client), [1, 1, 3]);
    }
}
