use super::subscriptions;
use crate::{
    controller::Options,
    daemon::{Radar, SERVICES},
};
use capnp::{
    message::{Builder, ReaderOptions},
    serialize,
};
use openpilot_cereal::{car_capnp::car_params, log_capnp::event};
use openpilot_messaging::state::{Poll, State};

const NX4: &str = "HYUNDAI_TUCSON_4TH_GEN";
// Tucson NX4 HEV PE CarParams.extFlags: Group 1 radar, no Bosch bit.
const NX4_EXT: u32 = 0x0041_0484;
const BOSCH: u32 = 1 << 17;
const MS: u64 = 1_000_000;
const START: u64 = 1_000 * MS;

fn car_params(brand: &str, car: &str, ext_flags: u32) -> Vec<u8> {
    let mut message = Builder::new_default();
    let mut cp = message.init_root::<car_params::Builder>();
    cp.set_brand(brand);
    cp.set_car_fingerprint(car);
    cp.set_ext_flags(ext_flags);
    serialize::write_message_to_words(&message)
}

fn state(ext_flags: u32) -> State {
    let bytes = car_params("hyundai", NX4, ext_flags);
    State::new(&SERVICES, subscriptions(&bytes, 3).unwrap()).unwrap()
}

/// Dropping the Group 1 bit selects the previous model-only subscription.
fn model_only() -> State {
    let state = state(NX4_EXT & !(1 << 7));
    assert!(!state.topic("liveTracks").unwrap().polled);
    state
}

fn both() -> State {
    let state = state(NX4_EXT);
    assert!(state.topic("liveTracks").unwrap().polled);
    state
}

#[derive(Clone)]
struct Packet {
    topic: usize,
    at: u64,
    bytes: Vec<u8>,
}

fn packet(topic: usize, at: u64, valid: bool) -> Packet {
    let mut message = Builder::new_default();
    let mut root = message.init_root::<event::Builder>();
    root.set_valid(valid);
    root.set_log_mono_time(at);
    match SERVICES[topic] {
        "modelV2" => {
            let mut model = root.init_model_v2();
            model.set_timestamp_eof(at - 40 * MS);
            let x: Vec<f32> = (0..100_u8).map(|i| f32::from(i) * 2.).collect();
            let mut path = model.reborrow().init_position();
            path.set_x(&x[..]).unwrap();
            path.set_y(&[0.; 100][..]).unwrap();
            let mut velocity = model.reborrow().init_velocity();
            velocity.set_x(&[20.][..]).unwrap();
            let mut lead = model.init_leads_v3(1).get(0);
            lead.set_prob(0.98);
            lead.set_x(&[41.52][..]).unwrap();
            lead.set_y(&[0.][..]).unwrap();
            lead.set_v(&[20.][..]).unwrap();
            lead.set_a(&[0.][..]).unwrap();
            lead.set_x_std(&[2.][..]).unwrap();
            lead.set_y_std(&[0.5][..]).unwrap();
            lead.set_v_std(&[1.5][..]).unwrap();
        }
        "carState" => root.init_car_state().set_v_ego(20.),
        "liveTracks" => {
            let mut point = root.init_live_tracks().init_points(1).get(0);
            point.set_track_id(32);
            point.set_d_rel(40.);
            point.set_v_lead(20.);
            point.set_measured(true);
        }
        _ => {
            root.init_live_pose();
        }
    }
    Packet {
        topic,
        at,
        bytes: serialize::write_message_to_words(&message),
    }
}

/// `seconds` of 20Hz models with 100Hz carState and 20Hz livePose. `tracks`
/// gives the arrival of the radar sample belonging to each model tick.
fn drive(seconds: u64, tracks: impl Fn(u64) -> Option<(i64, bool)>) -> Vec<Packet> {
    let mut packets = Vec::new();
    for tick in 0..seconds * 20 {
        let model = START + tick * 50 * MS;
        packets.push(packet(0, model, true));
        packets.push(packet(3, model + 20 * MS, true));
        packets.extend((0..5).map(|i| packet(1, model + 4 * MS + i * 10 * MS, true)));
        if let Some((offset, valid)) = tracks(tick) {
            packets.push(packet(2, model.checked_add_signed(offset).unwrap(), valid));
        }
    }
    packets.sort_by_key(|packet| packet.at);
    packets
}

fn alternating(tick: u64) -> Option<(i64, bool)> {
    let ms = MS as i64;
    Some((if tick.is_multiple_of(2) { -ms } else { 3 * ms }, true))
}

struct Publication {
    model: u64,
    valid: bool,
    lead: bool,
    radar: Vec<u8>,
}

struct Run {
    state: State,
    wakes: usize,
    publications: Vec<Publication>,
}

impl Run {
    fn invalid_after(&self, seconds: u64) -> usize {
        self.publications
            .iter()
            .filter(|p| !p.valid && p.model >= START + seconds * 1_000 * MS)
            .count()
    }
}

/// SubMaster semantics: only a polled topic wakes the process, then the newest
/// unread packet of every subscription is taken.
fn run(mut state: State, packets: &[Packet]) -> Run {
    let mut radar = Radar::new(Options::default());
    let mut unread: [Option<&Packet>; 4] = [None; 4];
    let mut wakes = 0;
    let mut publications = Vec::new();
    for (index, packet) in packets.iter().enumerate() {
        unread[packet.topic] = Some(packet);
        let together = packets.get(index + 1).is_some_and(|p| p.at == packet.at);
        let woken = SERVICES
            .iter()
            .zip(&unread)
            .any(|(name, packet)| packet.is_some() && state.topic(name).unwrap().polled);
        if together || !woken {
            continue;
        }
        let batch: Vec<_> = unread
            .iter_mut()
            .filter_map(Option::take)
            .map(|packet| packet.bytes.clone())
            .collect();
        wakes += 1;
        state.update(packet.at as f64 * 1e-9, &batch).unwrap();
        let model = state.topic("modelV2").unwrap();
        let (updated, model) = (model.updated, model.log_mono_time);
        let output = radar.process(&state, packet.at).unwrap();
        assert_eq!(output.is_some(), updated, "only modelV2 may publish");
        if let Some(bytes) = output {
            let message = serialize::read_message(&bytes[..], ReaderOptions::new()).unwrap();
            let root = message.get_root::<event::Reader>().unwrap();
            let Ok(event::RadarState(value)) = root.which() else {
                panic!("radarState expected");
            };
            let value = value.unwrap();
            let mut copy = Builder::new_default();
            copy.set_root(value).unwrap();
            publications.push(Publication {
                model,
                valid: root.get_valid(),
                lead: value.get_lead_one().unwrap().get_status(),
                radar: serialize::write_message_to_words(&copy),
            });
        }
    }
    Run {
        state,
        wakes,
        publications,
    }
}

fn rate(state: &State, topic: &str) -> f64 {
    1. / state.topic(topic).unwrap().tracker.average.average()
}

#[test]
fn only_confirmed_20hz_hyundai_radars_poll_live_tracks() {
    for (brand, car, ext, mode, both) in [
        ("hyundai", NX4, NX4_EXT, 3, true),
        ("hyundai", NX4, NX4_EXT, 1, true),
        ("hyundai", NX4, NX4_EXT, 2, true),
        ("hyundai", NX4, NX4_EXT, 0, false),
        ("hyundai", NX4, NX4_EXT, -1, false),
        ("hyundai", NX4, NX4_EXT & !(1 << 7), 3, false),
        ("hyundai", "KIA_EV4", NX4_EXT, 3, false),
        ("hyundai", "KIA_EV4", BOSCH, 1, true),
        ("hyundai", NX4, NX4_EXT | BOSCH, 3, true),
        ("hyundai", "KIA_EV4", BOSCH, 0, false),
        ("toyota", "TOYOTA_COROLLA_TSS2", NX4_EXT | BOSCH, 3, false),
        ("toyota", NX4, NX4_EXT, 3, false),
        ("", "", 0, 3, false),
    ] {
        let options = subscriptions(&car_params(brand, car, ext), mode).unwrap();
        let case = format!("{brand} {car} {ext:#x} mode {mode}");
        match options.poll {
            Poll::Many(names) => assert!(both && names == ["modelV2", "liveTracks"], "{case}"),
            Poll::One(name) => assert!(!both && name == "modelV2", "{case}"),
            Poll::All => panic!("{case}"),
        }
        // Everything else keeps the model-only policy.
        assert_eq!(options.ignore_alive, ["livePose"], "{case}");
        assert_eq!(options.ignore_valid, ["livePose"], "{case}");
        assert!(options.ignore_frequency.is_empty(), "{case}");
        assert!(options.frequency.is_none(), "{case}");
    }
}

#[test]
fn polling_both_keeps_every_lower_limit() {
    let limits = |state: &State, topic: &str| {
        let tracker = &state.topic(topic).unwrap().tracker;
        [tracker.min_frequency, tracker.max_frequency].map(|hz| (hz * 10.).round() / 10.)
    };
    let (old, new) = (model_only(), both());
    for (topic, before, after) in [
        ("modelV2", [16., 24.], [16., 24.]),
        // Twice as many wakes may collect carState up to 40 times a second.
        ("carState", [16., 24.], [16., 48.]),
        // The service's own 14-25Hz range is no longer cut to the wake rate.
        ("liveTracks", [11.2, 24.], [11.2, 30.]),
    ] {
        assert_eq!(limits(&old, topic), before, "{topic}");
        assert_eq!(limits(&new, topic), after, "{topic}");
        assert!(new.topic(topic).unwrap().checks_frequency());
    }
    assert!(!new.topic("livePose").unwrap().checks_frequency());
}

#[test]
fn alternating_radar_arrivals_no_longer_invalidate_a_healthy_radar() {
    let packets = drive(30, alternating);
    let old = run(model_only(), &packets);
    let new = run(both(), &packets);

    // The defect: a 20Hz radar is seen at 10Hz and radarState turns invalid.
    assert!((rate(&old.state, "liveTracks") - 10.).abs() < 0.1);
    assert_eq!(old.wakes, 600);
    assert!(old.invalid_after(15) > 290);

    assert!((rate(&new.state, "liveTracks") - 20.).abs() < 0.1);
    assert!((rate(&new.state, "modelV2") - 20.).abs() < 0.1);
    let car = rate(&new.state, "carState");
    assert!((16. ..=48.).contains(&car), "carState {car}");
    // Two radar samples are needed to measure an interval; the third model has them.
    assert!(!new.publications[1].valid);
    assert!(new.publications[2..].iter().all(|p| p.valid));
    assert_eq!(new.wakes, 1_200);

    // Same model ticks and identical radarState payloads apart from validity.
    assert_eq!(new.publications.len(), 600);
    assert_eq!(old.publications.len(), 600);
    assert!(new.publications.iter().filter(|p| p.lead).count() > 580);
    for (a, b) in old.publications.iter().zip(&new.publications) {
        assert_eq!(a.model, b.model);
        assert_eq!(a.radar, b.radar);
    }
}

#[test]
fn every_fixed_phase_is_valid_when_polling_both() {
    for offset in [-25, -3, -1, 0, 1, 3, 10, 25] {
        let packets = drive(15, |_| Some((offset * MS as i64, true)));
        let result = run(both(), &packets);
        assert_eq!(result.publications.len(), 300, "{offset} ms");
        assert_eq!(result.invalid_after(1), 0, "{offset} ms");
        // Simultaneous arrivals share one wake; carState then stays at 20Hz.
        let wakes = if offset == 0 { 300 } else { 600 };
        assert_eq!(result.wakes, wakes, "{offset} ms");
    }
}

#[test]
fn real_radar_faults_still_invalidate_radar_state() {
    let late = 20 * MS as i64;
    // Genuinely 10Hz: below 11.2Hz however it is polled.
    let slow = drive(30, |tick| tick.is_multiple_of(2).then_some((late, true)));
    let result = run(both(), &slow);
    assert!((rate(&result.state, "liveTracks") - 10.).abs() < 0.1);
    assert_eq!(result.invalid_after(1), 29 * 20);

    // Stopped after ten seconds: not alive half a second later.
    let stopped = drive(12, |tick| (tick < 200).then_some((late, true)));
    let result = run(both(), &stopped);
    let invalid = |from: u64, to: u64| {
        let publications = result.publications.iter();
        let ticks = publications.map(|p| (p.valid, (p.model - START) / (50 * MS)));
        let mut inside = ticks.filter(|(_, tick)| (from..to).contains(tick));
        inside.all(|(valid, _)| !valid)
    };
    assert!(invalid(210, 240));
    assert!(!invalid(190, 200));

    // The publisher's own invalid flag passes through unchanged.
    let flagged = drive(5, |tick| Some((late, tick != 60)));
    let result = run(both(), &flagged);
    assert_eq!(result.invalid_after(1), 1);
    let bad = result.publications.iter().rfind(|p| !p.valid).unwrap();
    assert_eq!(bad.model, START + 61 * 50 * MS);
}

#[test]
fn radar_alone_never_publishes_when_the_model_stops() {
    let mut packets = drive(6, |_| Some((20 * MS as i64, true)));
    packets.retain(|p| p.topic != 0 || p.at < START + 3_000 * MS);
    let result = run(both(), &packets);
    assert_eq!(result.publications.len(), 60);
    assert_eq!(result.wakes, 180);
    assert!(!result.state.topic("modelV2").unwrap().alive);
    assert!(!result.state.all_checks(&SERVICES).unwrap());
}
