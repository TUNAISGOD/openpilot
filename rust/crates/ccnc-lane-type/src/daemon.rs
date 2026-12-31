//! Per-modelV2 step and StripNet v1 marking packet.

use std::collections::VecDeque;

use serde_json::{json, Map, Value};

use crate::display::{Confirmed, DisplayPolicy};
use crate::messages::{
    Calibration, CarState, DeviceState, Event, ModelV2, Payload, RadarState, DEVICE_TYPES,
    IMAGE_SENSORS,
};
use crate::recogniser::{Frame, Recogniser};
use crate::result::SideResult;
use crate::strip::{LineF64, Nv12};

pub const PACKET_TYPE: &str = "ccncLaneMarking";
pub const PACKET_VERSION: u64 = 1;
pub const FRAME_BUFFER: usize = 3;
pub const MAX_FRAME_OFFSET_NS: i64 = 50_000_000;
pub const MAX_HOLD_NS: i64 = 500_000_000;
pub const LEAD_MAX_AGE_NS: i64 = 200_000_000;
/// cereal SubMaster: a service is alive while its last message is newer than 10 periods (carState 100 Hz).
pub const CAR_STATE_ALIVE_NS: i64 = 100_000_000;
pub const COUNTERS: [&str; 10] = [
    "processed",
    "exact",
    "nearest",
    "frame_mismatch",
    "stale_inputs",
    "errors",
    "drop_hold_before",
    "drop_frame_id_before",
    "drop_hold_after",
    "drop_frame_id_after",
];

// Keep counters numeric and bounded. Peer-provided text is never a key.
const ERROR_REASONS: [&str; 7] = [
    "frame_budget",
    "aux_busy",
    "aux_timeout",
    "aux_unavailable",
    "invalid_geometry",
    "camera_model",
    "other",
];

fn error_reason(error: &str) -> &'static str {
    match error.split(':').next().unwrap_or_default() {
        "StripNet frame budget exhausted" => "frame_budget",
        "primary_busy" | "slot_busy" | "superseded" => "aux_busy",
        "timeout" | "expired" | "stale" => "aux_timeout",
        "jetlinkd socket"
            if error.contains("timed out") || error.contains("temporarily unavailable") =>
        {
            "aux_timeout"
        }
        "loading" | "unavailable" | "jetlinkd is not running" | "jetlinkd socket" | "no socket" => {
            "aux_unavailable"
        }
        "laneLineProbs" | "invalid_lane_geometry" => "invalid_geometry",
        "camera_model" => "camera_model",
        _ => "other",
    }
}

#[derive(Default)]
struct StepErrors {
    counts: [u64; ERROR_REASONS.len()],
    last_log: [Option<i64>; ERROR_REASONS.len()],
}

impl StepErrors {
    fn record(&mut self, reason: &str, frame: u32, now: i64) -> Option<Value> {
        let category = error_reason(reason);
        let i = ERROR_REASONS
            .iter()
            .position(|&r| r == category)
            .expect("fixed category");
        self.counts[i] = self.counts[i].saturating_add(1);
        if self.last_log[i].is_some_and(|last| (0..5_000_000_000).contains(&(now - last))) {
            return None;
        }
        self.last_log[i] = Some(now);
        Some(
            json!({"event":"ccncLaneMarkingError","frameId":frame,"at_ns":now,
            "category":category,"count":self.counts[i],"reason":reason.chars().take(160).collect::<String>()}),
        )
    }
}

/// common.transformations.camera DEVICE_CAMERAS fcam: (width, height, focal length).
pub fn road_camera(device: &str, sensor: &str) -> Option<(usize, usize, f64)> {
    const AR_OX: (usize, usize, f64) = (1928, 1208, 2648.);
    const OS: (usize, usize, f64) = (2688 / 2, 1520 / 2, 1522. * 3. / 4.);
    match (device, sensor) {
        ("neo", "unknown") => Some((1164, 874, 910.)),
        ("tici", "unknown")
        | ("unknown", "ar0231")
        | ("unknown", "ox03c10")
        | ("pc", "unknown") => Some(AR_OX),
        ("tici" | "tizi" | "mici", "ar0231" | "ox03c10") => Some(AR_OX),
        ("tici" | "tizi" | "mici", "os04c10") => Some(OS),
        _ => None,
    }
}

/// K scaled to the buffer size (marking_daemon.main: k[0] *= width/camera.width, k[1] *= height/camera.height).
pub fn intrinsics(camera: (usize, usize, f64), width: usize, height: usize) -> [[f64; 3]; 3] {
    let (cw, ch, f) = camera;
    let mut k = [
        [f, 0., cw as f64 / 2.],
        [0., f, ch as f64 / 2.],
        [0., 0., 1.],
    ];
    let (sx, sy) = (width as f64 / cw as f64, height as f64 / ch as f64);
    for v in k[0].iter_mut() {
        *v *= sx;
    }
    for v in k[1].iter_mut() {
        *v *= sy;
    }
    k
}

/// One buffered camera frame: its own frameId / EOF captured at receive time, and the receive time.
pub struct Buffered<B> {
    pub frame_id: u32,
    pub eof: u64,
    pub buf: B,
    pub recv_ns: i64,
}

pub struct FrameBuffer<B> {
    pub frames: VecDeque<Buffered<B>>,
}

impl<B> Default for FrameBuffer<B> {
    fn default() -> Self {
        FrameBuffer {
            frames: VecDeque::with_capacity(FRAME_BUFFER + 1),
        }
    }
}

impl<B> FrameBuffer<B> {
    pub fn push(&mut self, f: Buffered<B>) {
        self.frames.push_back(f);
        while self.frames.len() > FRAME_BUFFER {
            self.frames.pop_front();
        }
    }

    /// FrameBuffer.select: the exact frame first, else the nearest EOF within MAX_FRAME_OFFSET_NS.
    pub fn select(&self, frame_id: u32, eof: u64) -> Option<(&Buffered<B>, &'static str)> {
        if let Some(f) = self
            .frames
            .iter()
            .find(|f| f.frame_id == frame_id && f.eof == eof)
        {
            return Some((f, "exact"));
        }
        let mut best: Option<&Buffered<B>> = None;
        for f in &self.frames {
            if best.is_none_or(|b| f.eof.abs_diff(eof) < b.eof.abs_diff(eof)) {
                best = Some(f);
            }
        }
        best.filter(|f| f.eof.abs_diff(eof) <= MAX_FRAME_OFFSET_NS as u64)
            .map(|f| (f, "nearest"))
    }

    pub fn clear(&mut self) {
        self.frames.clear();
    }
}

/// buffer_drop_reason: 'hold' past MAX_HOLD_NS, 'frame_id' when the slot was republished, else None.
/// The camera clock went back: a new stream. A forward gap (stale inputs,
/// slow model) is not one; marking_daemon.py keeps its state across it.
pub fn camera_restarted(last_stamp: Option<i64>, stamp: i64) -> bool {
    last_stamp.is_some_and(|last| stamp < last)
}

pub fn buffer_drop_reason(
    frame_id: u32,
    buf_frame_id: u32,
    recv_ns: i64,
    now_ns: i64,
) -> Option<&'static str> {
    if now_ns - recv_ns >= MAX_HOLD_NS {
        Some("hold")
    } else if buf_frame_id != frame_id {
        Some("frame_id")
    } else {
        None
    }
}

#[derive(Default)]
pub struct Latest {
    pub calibration: Option<(Calibration, bool, i64)>,
    pub car: Option<(CarState, i64)>,
    pub device: Option<(DeviceState, i64)>,
    pub sensor: Option<u16>,
    pub radar: Option<(RadarState, i64)>,
}

impl Latest {
    /// SubMaster.update for one non-model event (log_mono: the message's logMonoTime).
    pub fn take(&mut self, e: &Event) {
        let mono = e.log_mono_time as i64;
        match &e.payload {
            Payload::Calibration(c) => self.calibration = Some((c.clone(), e.valid, mono)),
            Payload::CarState(c) => self.car = c.map(|car| (car, mono)),
            Payload::DeviceState(d) => self.device = Some((*d, mono)),
            Payload::RoadCameraState { sensor } => self.sensor = *sensor,
            Payload::RadarState(r) => self.radar = Some((*r, mono)),
            _ => {}
        }
    }
}

pub fn lead_d_rel(radar: Option<&(RadarState, i64)>, stamp: i64) -> Option<f64> {
    let (r, mono) = radar?;
    if *mono == 0 || (stamp - mono).abs() > LEAD_MAX_AGE_NS {
        return None;
    }
    r.lead_status.then_some(r.lead_d_rel as f64)
}

pub fn line_of(line: &crate::messages::Line, shift: f64) -> LineF64 {
    LineF64 {
        x: line.x.iter().map(|&v| v as f64 - shift).collect(),
        y: line.y.iter().map(|&v| v as f64).collect(),
        z: line.z.iter().map(|&v| v as f64).collect(),
    }
}

pub struct ModelInfo {
    pub name: String,
    pub version: Value,
    pub sha256: String,
}

/// What one modelV2 led to.
pub enum Step {
    Published {
        packet: Value,
        raw: [SideResult; 2],
        frame: Frame,
    },
    Mismatch,
    Stale,
    Error(String),
    Dropped(&'static str),
}

pub struct Daemon {
    pub latest: Latest,
    pub recogniser: Recogniser,
    pub policy: DisplayPolicy,
    pub counters: [u64; 10],
    errors: StepErrors,
    invalid_geometry_sides: u64,
    deferred_sides: u64,
    pub odometer: f64,
    pub last_stamp: Option<i64>,
    pub info: ModelInfo,
    white_dash: [crate::reacquire::WhiteDash; 2],
    display_reset: [Option<i64>; 2],
}

fn count(counters: &mut [u64; 10], name: &str) {
    counters[COUNTERS.iter().position(|c| *c == name).expect("counter")] += 1;
}

/// Confirmed yellow colour per side (`[left, right]`) for the automatic
/// lane-change block. Yellow on both sides at once is treated as a misread of
/// the right boundary: the left (centre line) block stays, the right one drops.
fn alc_yellow_heads<T>(yellow: [Option<T>; 2]) -> [Option<T>; 2] {
    let [left, right] = yellow;
    if left.is_some() && right.is_some() {
        [left, None]
    } else {
        [left, right]
    }
}

#[cfg(test)]
mod tests {
    use super::alc_yellow_heads;

    #[test]
    fn step_errors_are_bounded_and_throttled_per_reason_across_successes() {
        let mut errors = super::StepErrors::default();
        for (i, message) in [
            "StripNet frame budget exhausted",
            "primary_busy: no slot",
            "expired: input",
            "loading: session",
            "laneLineProbs",
            "camera_model: x/y",
            "other text",
        ]
        .iter()
        .enumerate()
        {
            let entry = errors.record(message, 12, 1).unwrap();
            assert_eq!(entry["category"], super::ERROR_REASONS[i]);
            assert_eq!(entry["frameId"], 12);
            assert_eq!(entry["reason"], *message);
            assert_eq!(entry["count"], 1);
        }
        assert!(errors
            .record("slot_busy: different detail", 13, 5_000_000_000)
            .is_none());
        let entry = errors
            .record(
                &format!("primary_busy: {}", "가".repeat(200)),
                14,
                5_000_000_001,
            )
            .unwrap();
        assert_eq!(entry["reason"].as_str().unwrap().chars().count(), 160);
        assert_eq!(entry["count"], 3);
        assert_eq!(errors.counts.iter().sum::<u64>(), 9);
        assert_eq!(
            super::error_reason("jetlinkd socket: Resource temporarily unavailable (os error 11)"),
            "aux_timeout"
        );
    }

    #[test]
    fn block_only_publishes_fresh_unknowns_even_with_a_confirmed_yellow_boundary() {
        use super::{Daemon, Nv12, Recogniser, Step};
        use crate::{
            messages::{encode, Calibration, CarState, DeviceState, Line, ModelV2},
            model::StripModel,
            result::filter_input,
        };
        use openpilot_carrot_state::lane_marking::DisplayOptions;

        let model = StripModel::load(
            include_bytes!("../assets/lane_strip_v4.json"),
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../../openpilot/selfdrive/carrot/xiaoge/assets/lane_strip_v4.onnx"),
        )
        .unwrap();
        let mut daemon = Daemon::new(Recogniser::new(model));
        // Seed two confirmations. A probability dip retains them without a Jetlink request.
        for stamp in [800_000_000, 900_000_000] {
            let raw = [
                filter_input("dashed", "yellow", 1., 1., stamp, true, "strip_model"),
                filter_input("solid", "white", 1., 1., stamp, false, "strip_model"),
            ];
            daemon.policy.confirm(stamp, &raw, stamp);
        }
        let camera = 1_000_000_000;
        let sent = 1_050_000_000;
        daemon.latest.calibration = Some((
            Calibration {
                cal_status: 1,
                rpy_calib: vec![0.; 3],
            },
            true,
            camera,
        ));
        daemon.latest.car = Some((CarState::default(), camera));
        daemon.latest.device = Some((
            DeviceState {
                started: true,
                device_type: 5,
            },
            camera,
        ));
        let inputs = ModelV2 {
            frame_id: 7,
            timestamp_eof: camera as u64,
            lane_lines: vec![Line::default(); 3],
            lane_line_probs: vec![0.2; 3],
            ..Default::default()
        };
        let image = Nv12::from_buffer(&[0; 6], 2, 2, 2, 4).unwrap();
        let bad = ModelV2 {
            lane_lines: vec![Line::default(); 3],
            ..Default::default()
        };
        assert!(
            matches!(daemon.step(&bad, camera, Some((7, camera as u64, &image, "exact", camera)),
            || sent, |_| None, DisplayOptions::default(), true), Step::Error(e) if e == "laneLineProbs")
        );
        let Step::Published { packet, .. } = daemon.step(
            &inputs,
            camera,
            Some((
                inputs.frame_id,
                inputs.timestamp_eof,
                &image,
                "exact",
                camera,
            )),
            || sent,
            |_| None,
            DisplayOptions::default(),
            true,
        ) else {
            panic!("expected a block-only StripNet packet")
        };
        for key in super::COUNTERS {
            assert!(packet["counters"][key].is_u64(), "{key}");
        }
        assert_eq!(packet["counters"]["processed"], 1);
        assert_eq!(packet["counters"]["errors"], 1);
        assert_eq!(packet["counters"]["error_invalid_geometry"], 1);
        assert_eq!(packet["counters"]["error_other"], 0);
        assert_eq!(packet["alcBlock"]["left"], "yellow");
        for side in ["left", "right"] {
            assert_eq!(packet[side]["type"], "unknown");
            assert_eq!(packet[side]["color"], "unknown");
            assert_eq!(packet[side]["typeAgeNs"], serde_json::Value::Null);
            assert_eq!(packet[side]["colorAgeNs"], serde_json::Value::Null);
        }

        // Use the same cereal encoding and publish timestamp as the runtime.
        let bytes = encode(
            &serde_json::to_vec(&packet).unwrap(),
            packet["publishMonoTimeNanos"].as_u64().unwrap(),
        );
        let msg = capnp::serialize::read_message_from_flat_slice(
            &mut bytes.as_slice(),
            Default::default(),
        )
        .unwrap();
        let event = msg
            .get_root::<openpilot_cereal::log_capnp::event::Reader>()
            .unwrap();
        let read = |now| openpilot_carrot_state::lane_marking::read_stamped_frame(event, now);
        let frame = read(sent as u64).unwrap();
        assert_eq!(frame.camera_ns, camera as u64);
        assert_eq!(frame.markings, [None; 2]);
        assert_eq!(
            openpilot_carrot_state::lane_marking::read_stamped(event, sent as u64),
            [None; 2]
        );
        assert!(read(1_500_000_000).is_some());
        assert!(read(1_500_000_001).is_none());
    }

    #[test]
    fn both_sides_yellow_keeps_only_the_left_block() {
        assert_eq!(alc_yellow_heads([Some(1), Some(2)]), [Some(1), None]);
    }

    #[test]
    fn single_side_yellow_is_unchanged() {
        assert_eq!(alc_yellow_heads([Some(1), None]), [Some(1), None]);
        assert_eq!(alc_yellow_heads([None, Some(2)]), [None, Some(2)]);
        assert_eq!(alc_yellow_heads::<u8>([None, None]), [None, None]);
    }
}

impl Daemon {
    pub fn new(recogniser: Recogniser) -> Self {
        let m = &recogniser.model;
        let info = ModelInfo {
            name: m.name.clone(),
            version: m.version.clone(),
            sha256: m.sha256[..12].to_string(),
        };
        Daemon {
            latest: Latest::default(),
            recogniser,
            policy: DisplayPolicy::default(),
            counters: [0; 10],
            errors: StepErrors::default(),
            invalid_geometry_sides: 0,
            deferred_sides: 0,
            odometer: 0.,
            last_stamp: None,
            info,
            white_dash: Default::default(),
            display_reset: [None; 2],
        }
    }

    /// Computes the inclusive Y row range `(y_min, y_max)` required by strip extraction for this
    /// `modelV2` step, or `None` when `step()` will not read any frame pixels (stale inputs,
    /// unsupported camera/sensor, or invalid lane geometry on both sides).
    pub fn strip_y_bounds(
        &self,
        model: &ModelV2,
        model_mono: i64,
        frame_eof: i64,
        width: usize,
        height: usize,
    ) -> Option<(usize, usize)> {
        let calibrated = self.latest.calibration.as_ref().filter(|(c, valid, mono)| {
            *valid
                && c.cal_status == 1
                && c.rpy_calib.len() == 3
                && c.rpy_calib.iter().all(|x| x.is_finite())
                && (0..2_500_000_000).contains(&(model_mono - mono))
        });
        let car = self
            .latest
            .car
            .filter(|(_, mono)| (0..CAR_STATE_ALIVE_NS).contains(&(model_mono - mono)));
        let started = self.latest.device.is_some_and(|(d, mono)| {
            d.started && (0..5_000_000_000).contains(&(model_mono - mono))
        });
        let (Some((calibration, _, _)), Some((car, _)), true, true) =
            (calibrated, car, model.lane_lines.len() >= 3, started)
        else {
            return None;
        };
        let device = DEVICE_TYPES
            .get(self.latest.device.map_or(0, |(d, _)| d.device_type) as usize)
            .copied()
            .unwrap_or("unknown");
        let sensor = IMAGE_SENSORS
            .get(self.latest.sensor.unwrap_or(0) as usize)
            .copied()
            .unwrap_or("unknown");
        let camera = road_camera(device, sensor)?;
        let k = intrinsics(camera, width, height);
        let rpy = [
            calibration.rpy_calib[0] as f64,
            calibration.rpy_calib[1] as f64,
            calibration.rpy_calib[2] as f64,
        ];
        let m = crate::strip::projection(rpy, &k);
        let offset_s = (frame_eof - model.timestamp_eof as i64) as f64 / 1e9;
        let shift = 0f64.max(car.v_ego as f64) * offset_s;
        let dist = self.recogniser.dist();
        let mut bounds: Option<(usize, usize)> = None;
        for side_idx in [1usize, 2usize] {
            let line = line_of(&model.lane_lines[side_idx], shift);
            if let Some((top, bottom)) = crate::strip::row_bounds(&line, &m, height, dist) {
                bounds = Some(match bounds {
                    Some((lo, hi)) => (lo.min(top), hi.max(bottom)),
                    None => (top, bottom),
                });
            }
        }
        bounds
    }

    /// The main loop's body for one new modelV2 (`model_mono`: its logMonoTime, for the carState alive check).
    /// `picked`: FrameBuffer.select's result (frame id, EOF, NV12 view, 'exact'/'nearest', buffer id at read-back).
    /// `clock`: monotonic ns now (called for the drop checks and the publish time).
    pub fn step(
        &mut self,
        model: &ModelV2,
        model_mono: i64,
        picked: Option<(u32, u64, &Nv12, &'static str, i64)>,
        mut clock: impl FnMut() -> i64,
        mut drop_check: impl FnMut(i64) -> Option<&'static str>,
        display: openpilot_carrot_state::lane_marking::DisplayOptions,
        auto_lc_block: bool,
    ) -> Step {
        // Any dropped, stale, mismatched or failed step loses its display history.
        let mut history = std::mem::take(&mut self.white_dash);
        let Some((frame_id, frame_eof, image, kind, _recv)) = picked else {
            count(&mut self.counters, "frame_mismatch");
            return Step::Mismatch;
        };
        count(&mut self.counters, kind);
        let calibrated = self.latest.calibration.as_ref().filter(|(c, valid, mono)| {
            *valid
                && c.cal_status == 1
                && c.rpy_calib.len() == 3
                && c.rpy_calib.iter().all(|x| x.is_finite())
                && (0..2_500_000_000).contains(&(model_mono - mono))
        });
        let car = self
            .latest
            .car
            .filter(|(_, mono)| (0..CAR_STATE_ALIVE_NS).contains(&(model_mono - mono)));
        let started = self.latest.device.is_some_and(|(d, mono)| {
            d.started && (0..5_000_000_000).contains(&(model_mono - mono))
        });
        let (Some((calibration, _, _)), Some((car, _)), true, true) =
            (calibrated, car, model.lane_lines.len() >= 3, started)
        else {
            count(&mut self.counters, "stale_inputs");
            self.policy.reset();
            return Step::Stale;
        };
        let _ = frame_id;
        if let Some(d) = drop_check(clock()) {
            count(
                &mut self.counters,
                if d == "hold" {
                    "drop_hold_before"
                } else {
                    "drop_frame_id_before"
                },
            );
            return Step::Dropped(d);
        }
        let start = clock();
        let stamp = frame_eof as i64;
        let offset_s = (frame_eof as i64 - model.timestamp_eof as i64) as f64 / 1e9;
        let v_ego = car.v_ego as f64;
        if let Some(last) = self.last_stamp {
            if 0 < stamp - last && stamp - last < 2_000_000_000 {
                self.odometer += 0f64.max(v_ego) * (stamp - last) as f64 / 1e9;
            }
        }
        if self.last_stamp.is_none() {
            self.display_reset = [Some(stamp); 2];
        }
        self.last_stamp = Some(stamp);
        let device = DEVICE_TYPES
            .get(self.latest.device.map_or(0, |(d, _)| d.device_type) as usize)
            .copied()
            .unwrap_or("unknown");
        let sensor = IMAGE_SENSORS
            .get(self.latest.sensor.unwrap_or(0) as usize)
            .copied()
            .unwrap_or("unknown");
        let rpy = [
            calibration.rpy_calib[0] as f64,
            calibration.rpy_calib[1] as f64,
            calibration.rpy_calib[2] as f64,
        ];
        let result = (|| {
            let camera = road_camera(device, sensor)
                .ok_or_else(|| format!("camera_model: {device}/{sensor}"))?;
            let k = intrinsics(camera, image.width, image.height);
            let shift = 0f64.max(v_ego) * offset_s;
            let frame = Frame {
                lines: [
                    line_of(&model.lane_lines[1], shift),
                    line_of(&model.lane_lines[2], shift),
                ],
                probs: [
                    model
                        .lane_line_probs
                        .get(1)
                        .copied()
                        .ok_or("laneLineProbs")? as f64,
                    model
                        .lane_line_probs
                        .get(2)
                        .copied()
                        .ok_or("laneLineProbs")? as f64,
                ],
                rpy,
                k,
                stamp,
                odometer: self.odometer,
                blinker: car.left_blinker || car.right_blinker,
                lcs: model.lane_change_state,
                v_ego,
                lead_d_rel: lead_d_rel(self.latest.radar.as_ref(), stamp),
            };
            // Blue bus-lane recognition is disabled; ordinary white/yellow
            // lane recognition and safety gating stay active.
            self.recogniser.allow_blue = false;
            let raw = self.recogniser.process(image, &frame)?;
            Ok::<_, crate::Error>((frame, raw))
        })();
        let (frame, raw) = match result {
            Ok(v) => v,
            Err(e) => {
                count(&mut self.counters, "errors");
                let reason = e.to_string();
                if let Some(event) = self.errors.record(&reason, model.frame_id, clock()) {
                    eprintln!("{event}");
                }
                return Step::Error(reason);
            }
        };
        if let Some(d) = drop_check(clock()) {
            count(
                &mut self.counters,
                if d == "hold" {
                    "drop_hold_after"
                } else {
                    "drop_frame_id_after"
                },
            );
            self.recogniser.reset();
            return Step::Dropped(d);
        }
        let now = clock();
        // Geometry and scheduling skips produce unknown sides, not failed frames.
        for side in &raw {
            self.invalid_geometry_sides += u64::from(side.reason == "invalid_lane_geometry");
            self.deferred_sides += u64::from(side.reason == "aux_deferred");
        }
        let confirmed = self.policy.confirm(stamp, &raw, now);
        self.recogniser.observe_confirmation(&confirmed, &frame);
        count(&mut self.counters, "processed");
        let t = self.recogniser.timing;
        let timing = json!({
            "processingMs": (now - start) as f64 / 1e6, "cameraToPublishMs": (now - stamp) as f64 / 1e6,
            "frameOffsetMs": offset_s * 1e3, "frameMatch": kind, "extractMs": t.extract_ms, "inferMs": t.infer_ms,
            "engine": "rust", "inferSideMs": t.infer_side_ms,
        });
        let displayed = [0, 1].map(|side| {
            let mark = confirmed[side]
                .kind
                .zip(confirmed[side].color)
                .and_then(|(kind, color)| {
                    openpilot_carrot_state::lane_marking::Marking::from_labels(
                        kind.value,
                        color.value,
                    )
                });
            if mark.is_some_and(|mark| display.allows(side == 0, mark)) {
                confirmed[side]
            } else {
                Confirmed::default()
            }
        });
        let alc_block = if auto_lc_block {
            let mut obj = Map::new();
            let yellow = [0, 1].map(|side| confirmed[side].color.filter(|h| h.value == "yellow"));
            // Both boundaries confirmed yellow at once is not a road layout
            // the block is meant for: a yellow centre line sits on the left.
            // Keep the left block and drop the right one so a misread right
            // boundary cannot stop the driver's right lane change.
            let yellow = alc_yellow_heads(yellow);
            for (side, name) in ["left", "right"].iter().enumerate() {
                let color_head = yellow[side];
                obj.insert((*name).to_string(), json!(color_head.map(|h| h.value)));
                obj.insert(
                    format!("{name}AgeNs"),
                    color_head.map_or(Value::Null, |h| json!(0i64.max(now - h.stamp))),
                );
            }
            Some(Value::Object(obj))
        } else {
            None
        };
        let mut packet = self.packet(model.frame_id, stamp, &raw, &displayed, now, timing);
        if let Some(alc) = alc_block {
            packet
                .as_object_mut()
                .unwrap()
                .insert("alcBlock".into(), alc);
        }
        // Feedback, raw observations, and alcBlock are already final.
        let enabled = display.ordinary && !frame.blinker && frame.lcs == 0 && kind == "exact";
        let mut changed = [false; 2];
        for (side, key) in ["left", "right"].into_iter().enumerate() {
            let allow = enabled
                && crate::reacquire::compatible(car.oem_lines[side])
                && packet["alcBlock"][key] != "yellow";
            let view = history[side].display(allow, &raw[side], confirmed[side], stamp, now);
            if confirmed[side].kind.is_none() && confirmed[side].color.is_none() {
                if let (Some(line), Some(paint)) = (view.kind, view.color) {
                    let entry = &mut packet[key];
                    entry["type"] = json!(line.value);
                    entry["color"] = json!(paint.value);
                    entry["typeAgeNs"] = json!(now - line.stamp);
                    entry["colorAgeNs"] = json!(now - paint.stamp);
                    changed[side] = true;
                }
            }
        }
        // Both consumers reject payloads above 8192 bytes. Undo only our four fields.
        if changed.contains(&true) && !serde_json::to_vec(&packet).is_ok_and(|v| v.len() <= 8192) {
            for (side, key) in ["left", "right"].into_iter().enumerate() {
                if changed[side] {
                    let entry = &mut packet[key];
                    entry["type"] = json!("unknown");
                    entry["color"] = json!("unknown");
                    entry["typeAgeNs"] = Value::Null;
                    entry["colorAgeNs"] = Value::Null;
                }
            }
        } else {
            self.white_dash = history;
        }
        Step::Published { packet, raw, frame }
    }

    /// A new camera stream: forget everything and tell card to drop the
    /// recognised paint (displayResetNs). Not for stale inputs or dropped
    /// frames, where marking_daemon.py keeps the display.
    pub fn invalidate(&mut self, stamp: i64) {
        self.policy.reset();
        self.clear_dash_history();
        self.recogniser.reset();
        self.last_stamp = None;
        self.display_reset = [Some(stamp); 2];
    }

    pub(crate) fn clear_dash_history(&mut self) {
        self.white_dash = Default::default();
    }

    /// marking_daemon.packet (mode 2).
    pub fn packet(
        &self,
        frame_id: u32,
        camera_ns: i64,
        raw: &[SideResult; 2],
        confirmed: &[Confirmed; 2],
        now: i64,
        timing: Value,
    ) -> Value {
        let mut counters: Map<String, Value> = COUNTERS
            .iter()
            .zip(self.counters)
            .map(|(k, v)| (k.to_string(), json!(v)))
            .collect();
        for (key, value) in ERROR_REASONS.iter().zip(self.errors.counts) {
            counters.insert(format!("error_{key}"), json!(value));
        }
        counters.insert(
            "invalid_geometry_sides".into(),
            json!(self.invalid_geometry_sides),
        );
        counters.insert("aux_deferred_sides".into(), json!(self.deferred_sides));
        let mut data = json!({
            "type": PACKET_TYPE, "version": PACKET_VERSION, "mode": "stripnet", "frameId": frame_id, "cameraMonoTimeNanos": camera_ns,
            "publishMonoTimeNanos": now, "timing": timing, "counters": counters,
            "model": {"name": self.info.name, "version": self.info.version, "sha256": self.info.sha256, "v4": true},
        });
        for (side, name) in ["left", "right"].iter().enumerate() {
            let r = &raw[side];
            let mut rawj = json!({"type": r.kind, "color": r.color, "typeConfidence": r.type_confidence,
                                  "colorConfidence": r.color_confidence, "reason": r.reason});
            if let Some(x) = &r.extras {
                let m = rawj.as_object_mut().unwrap();
                m.insert("typeClass".into(), json!(x.type_class));
                m.insert("colorClass".into(), json!(x.color_class));
                m.insert("double".into(), json!(x.double));
                m.insert("blue".into(), json!(x.blue));
                m.insert("pUnknown".into(), json!(x.p_unknown));
                m.insert("modelTypeConfidence".into(), json!(x.model_type_confidence));
                m.insert("laneChangeInfer".into(), json!(x.lane_change_infer));
            }
            let mut entry = json!({"raw": rawj});
            for (head, h) in [
                ("type", confirmed[side].kind),
                ("color", confirmed[side].color),
            ] {
                let e = entry.as_object_mut().unwrap();
                e.insert(head.into(), json!(h.map_or("unknown", |h| h.value)));
                e.insert(
                    format!("{head}AgeNs"),
                    h.map_or(Value::Null, |h| json!(0i64.max(now - h.stamp))),
                );
            }
            if let Some(reset) = self.display_reset[side] {
                entry["displayResetNs"] = json!(reset);
            }
            data.as_object_mut()
                .unwrap()
                .insert(name.to_string(), entry);
        }
        data
    }
}
