//! Set CCNC_REPLAY_LOG_DIR to a directory of seg-N.rlog.zst files (N=4..17).
//! Run: cargo test -p openpilot-card ccnc_route_replay -- --ignored --nocapture

use super::{Input, SLOT_FIELDS};
use crate::{
    brands::hyundai::{
        bus::CanBus,
        canfd_cluster::{self, ClusterInput, ClusterMessages, ClusterState},
        cluster_extras::ExtrasInput,
        cluster_hud::HudInput,
        controller_model::Model,
        flags,
        wire::{CanWriter, Values},
    },
    core::ApplyInput,
};
use ccnc_map::input::framing;
use openpilot_can::dbc::Message;
use openpilot_carrot_state::lane_marking::{self, Paint};
use openpilot_cereal::{car_capnp::car_state::GearShifter, log_capnp::event};
use openpilot_messaging::state::{Options, State};
use std::{collections::BTreeMap, error::Error, fs::File, path::PathBuf};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const TOPICS: [&str; 7] = [
    "carState",
    "carControl",
    "radarState",
    "modelV2",
    "livePose",
    "liveTracks",
    lane_marking::SERVICE,
];
const ADDRESS: u32 = 0x162;

fn signals(dbc: &Message, bytes: &[u8]) -> Result<Values> {
    dbc.signals
        .iter()
        .map(|signal| {
            Ok((
                signal.name.as_str().into(),
                signal.physical(&signal.raw(bytes)?)?,
            ))
        })
        .collect()
}

fn slots(values: &Values) -> [u8; 5] {
    SLOT_FIELDS.map(|[_, _, code]| values[code] as u8)
}

fn event_at<'a>(state: &'a State, name: &str, now: u64) -> Option<event::Reader<'a>> {
    let topic = state.topic(name).ok()?;
    (topic.seen && now >= topic.log_mono_time).then(|| topic.event().ok())?
}

fn replay_next(
    state: &State,
    cluster: &mut ClusterState,
    writer: &mut CanWriter,
    template: &Values,
    now: u64,
    frame: u32,
    fresh: &mut [u64; 3],
) -> Result<Option<Values>> {
    let Some(event::Which::CarState(car)) =
        event_at(state, "carState", now).and_then(|e| e.which().ok())
    else {
        return Ok(None);
    };
    let Some(event::Which::CarControl(control)) =
        event_at(state, "carControl", now).and_then(|e| e.which().ok())
    else {
        return Ok(None);
    };
    let car = car?;
    let control = control?;
    let model = match event_at(state, "modelV2", now).and_then(|e| e.which().ok()) {
        Some(event::Which::ModelV2(model)) => Some(model?),
        _ => None,
    };
    let radar = match event_at(state, "radarState", now).and_then(|e| e.which().ok()) {
        Some(event::Which::RadarState(radar)) => Some(radar?),
        _ => None,
    };
    let display = ApplyInput {
        control,
        now_ns: now,
        subscribers: Some(state),
        initialized: true,
        lateral_ready: true,
        impact_reboot: false,
        vision: None,
        monotonic_ns: now,
        model,
        radar,
    };
    let model = Model::read(model, radar)?;
    let gear = car.get_gear_shifter()?;
    let markings = if gear == GearShifter::Drive {
        event_at(state, lane_marking::SERVICE, now)
            .map_or([None; 2], |event| lane_marking::read(event, now))
    } else {
        [None; 2]
    };
    let map = Input::from_card(&display, car, gear, model.leads.first());
    fresh[0] += u64::from(map.radar.tracks.is_some());
    fresh[1] += u64::from(map.model.is_some());
    fresh[2] += u64::from(map.radar.motion.yaw.is_some());
    let input = ClusterInput {
        bus: CanBus::with_offset(0, false, 1),
        flags: flags::CAMERA_SCC,
        hud: HudInput {
            frame,
            dm_alert: 0,
            enabled: control.get_enabled(),
            active: control.get_lat_active(),
            main_enabled: false,
            lat_enabled: false,
            nav_active: false,
            navi_available: false,
            hdp_use: 0,
            set_speed: 0.,
            gap: 0.,
            lead_visible: false,
            lead_distance: 0.,
            paddle: false,
            paddle_mode: 0,
            hda_mode: 0.,
            steering_angle: 0.,
            soft_hold: 0,
            trailer: false,
            lane_check: 0,
            lane_lines: [0; 2],
            lane_visible: [false; 2],
            lane_depart: [false; 2],
            change_available: [false; 2],
            blindspot: [false; 2],
            blinker: [false; 2],
            desire: 0,
            standstill: car.get_standstill(),
            ccnc: Default::default(),
        },
        main_mode: false,
        acc_mode: 0.,
        speed: f64::from(car.get_v_ego()),
        stopping: false,
        interlock: false,
        button_name: "",
        lane_changing: 0,
        lane_markings: markings,
        corner_radar: 0,
        debug: 0,
        leads: &model.leads,
        path: (&model.x, &model.y),
        hud_lateral: None,
        lane_warnings: [false; 2],
        scc_main_ready: false,
        set_kph: 0.,
        v_ego_cluster: 0.,
        metric: true,
        front_radar_side: 1,
        side_leads: model.sides,
        ccnc_map: Some(map),
        extras: &ExtrasInput {
            display: false,
            probe: None,
            nav: None,
            v_ego_kph: 0.,
            set_kph: 0.,
            cruise: false,
            fcw: false,
            lane_y: None,
            lane_probs: None,
            lane_change: false,
            second_lead: None,
        },
    };
    let source = ClusterMessages {
        ccnc162: Some(template),
        ..Default::default()
    };
    let frames = canfd_cluster::messages(writer, cluster, &input, &source)?;
    let values = signals(writer.packer.dbc.message("CCNC_0x162")?, &frames[0].data)?;
    if markings[0].is_some_and(|mark| mark.paint == Paint::Yellow) {
        assert_eq!(values["LF_DETECT"], 0.);
        assert_eq!(values["LR_DETECT"], 0.);
    }
    Ok(Some(values))
}

#[derive(Default)]
struct Stats {
    frames: u64,
    side_frames: [u64; 4],
    slots: [u64; 5],
    codes: BTreeMap<u8, u64>,
}

impl Stats {
    fn add(&mut self, codes: [u8; 5]) {
        self.frames += 1;
        for (count, code) in self.slots.iter_mut().zip(codes) {
            *count += u64::from(code != 0);
            if code != 0 {
                *self.codes.entry(code).or_default() += 1;
            }
        }
        let sides = codes[1..].iter().filter(|&&code| code != 0).count();
        self.side_frames[sides.min(3)] += 1;
    }

    fn print(&self, label: &str) {
        println!(
            "{label} frames={} sides={:?} slots={:?} codes={:?}",
            self.frames, self.side_frames, self.slots, self.codes
        );
    }
}

enum Record {
    Input(Vec<u8>),
    Stock(Vec<u8>),
    Sent(Vec<u8>),
}

fn timeline(seg: u8, dir: &std::path::Path, size: usize) -> Result<Vec<(u64, Record)>> {
    let file = File::open(dir.join(format!("seg-{seg}.rlog.zst")))?;
    let mut input = std::io::BufReader::new(zstd::stream::read::Decoder::new(file)?);
    let mut records = Vec::new();
    let mut bytes = Vec::new();
    while framing::next(&mut input, &mut bytes)? {
        let msg = capnp::serialize::read_message_from_flat_slice(
            &mut bytes.as_slice(),
            Default::default(),
        )?;
        let event = msg.get_root::<event::Reader<'_>>()?;
        let now = event.get_log_mono_time();
        let Ok(which) = event.which() else { continue };
        let sent = matches!(which, event::Which::Sendcan(_));
        match which {
            event::Which::Can(frames) | event::Which::Sendcan(frames) => {
                for can in frames? {
                    if can.get_address() != ADDRESS || can.get_src() != if sent { 0 } else { 2 } {
                        continue;
                    }
                    let data = can.get_dat()?;
                    if data.len() == size {
                        let record = if sent {
                            Record::Sent(data.to_vec())
                        } else {
                            Record::Stock(data.to_vec())
                        };
                        records.push((now, record));
                    }
                }
            }
            event::Which::CarState(_)
            | event::Which::CarControl(_)
            | event::Which::RadarState(_)
            | event::Which::ModelV2(_)
            | event::Which::LivePose(_)
            | event::Which::LiveTracks(_)
            | event::Which::CustomReservedRawData2(_) => {
                records.push((now, Record::Input(bytes.clone())))
            }
            _ => {}
        }
    }
    // Logging interleaves queues. The latest dequeued message may be newer
    // than the recorded sendcan timestamp, so replay in monotonic-time order.
    records.sort_by_key(|(stamp, record)| (*stamp, matches!(record, Record::Sent(_))));
    Ok(records)
}

#[test]
#[ignore = "requires the local 00000487--ba09711cc7 rlog files"]
fn ccnc_route_replay() -> Result<()> {
    let dir =
        PathBuf::from(std::env::var_os("CCNC_REPLAY_LOG_DIR").ok_or("set CCNC_REPLAY_LOG_DIR")?);
    let dbc = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../opendbc_repo/opendbc/dbc/hyundai_canfd_generated.dbc");
    let mut writer = CanWriter::new(&dbc)?;
    let dbc = writer.packer.dbc.clone();
    let message = dbc.message("CCNC_0x162")?;
    let mut state = State::new(&TOPICS, Options::default())?;
    let mut cluster = ClusterState::default();
    let mut template = None;
    let mut total_before = Stats::default();
    let mut total_after = Stats::default();
    let mut frame = 0;
    for seg in 4..=17 {
        let (mut before, mut after) = (Stats::default(), Stats::default());
        let mut cases = 0;
        let mut last_case = 0;
        let mut start = None;
        let mut missed = 0;
        let mut fresh = [0; 3];
        for (now, record) in timeline(seg, &dir, message.size)? {
            let start = *start.get_or_insert(now);
            let data = match record {
                Record::Input(input) => {
                    state.update(now as f64 * 1e-9, &[input])?;
                    continue;
                }
                Record::Stock(stock) => {
                    template = Some(signals(message, &stock)?);
                    continue;
                }
                Record::Sent(data) => data,
            };
            state.update(now as f64 * 1e-9, &[])?;
            let old = slots(&signals(message, &data)?);
            before.add(old);
            total_before.add(old);
            let Some(values) = template
                .as_ref()
                .map(|stock| {
                    replay_next(
                        &state,
                        &mut cluster,
                        &mut writer,
                        stock,
                        now,
                        frame,
                        &mut fresh,
                    )
                })
                .transpose()?
                .flatten()
            else {
                missed += 1;
                continue;
            };
            frame += 5;
            let new = slots(&values);
            assert!(new.iter().all(|code| matches!(code, 0 | 3 | 4)));
            after.add(new);
            total_after.add(new);
            let sides = |codes: [u8; 5]| codes[1..].iter().filter(|&&code| code != 0).count();
            if matches!(seg, 6 | 11 | 12 | 14)
                && cases < 3
                && sides(new) >= 2
                && sides(new) > sides(old)
                && now.saturating_sub(last_case) >= 1_000_000_000
            {
                let positions =
                    SLOT_FIELDS.map(|[x, y, detect]| (values[detect] as u8, values[x], values[y]));
                println!(
                    "case seg={seg} t={:.2}s before={old:?} after={positions:?}",
                    now.saturating_sub(start) as f64 * 1e-9
                );
                cases += 1;
                last_case = now;
            }
        }
        assert!(
            fresh[0] > after.frames * 95 / 100,
            "seg {seg} has no reliable radar replay input"
        );
        before.print(&format!("seg {seg} before"));
        after.print(&format!(
            "seg {seg} after (missing input: {missed}, fresh tracks/model/pose: {fresh:?})"
        ));
        assert!(
            before.frames > 0 && after.frames > 0,
            "seg {seg} must include both streams"
        );
    }
    assert_eq!(
        total_before.side_frames[1], 8_176,
        "wrong baseline route window"
    );
    assert_eq!(
        total_before.side_frames[2], 228,
        "wrong baseline route window"
    );
    assert!(
        total_after.side_frames[2] + total_after.side_frames[3] > total_before.side_frames[2],
        "mode0 must restore additional multi-vehicle frames"
    );
    total_before.print("total before");
    total_after.print("total after");
    Ok(())
}
