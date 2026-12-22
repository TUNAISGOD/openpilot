use super::super::{icons, paint, resolve};
use super::*;
use crate::onroad::alert::{Input, Policy};
use capnp::message::Builder;
use openpilot_cereal::{
    car_capnp::{car_control, car_state},
    log_capnp::{
        event,
        jetlink_frame_status::{Grid8Profile, Source},
        model_data_v2, selfdrive_state,
    },
};

const NOW: f64 = 10.;
const NS: u64 = 10_000_000_000;
const MS: u64 = 1_000_000;
const TOPICS: [&str; 5] = [
    "carState",
    "carControl",
    "selfdriveState",
    "controlsState",
    "modelV2",
];

struct Tick<'a> {
    car: car_state::Builder<'a>,
    cc: car_control::Builder<'a>,
    ss: selfdrive_state::Builder<'a>,
    model: model_data_v2::Builder<'a>,
    stamps: [u64; 5],
    valid: [bool; 5],
    sent: [bool; 5],
    meta: bool,
}

/// Parallax steers at 20 m/s in mode 2 with the left signal on.
fn state(edit: impl FnOnce(&mut Tick<'_>)) -> State {
    let mut packets = TOPICS.map(|_| Builder::new_default());
    let [car, cc, ss, controls, model] =
        packets.each_mut().map(|b| b.init_root::<event::Builder>());
    controls.init_controls_state();
    let mut tick = Tick {
        car: car.init_car_state(),
        cc: cc.init_car_control(),
        ss: ss.init_selfdrive_state(),
        model: model.init_model_v2(),
        stamps: [NS; 5],
        valid: [true; 5],
        sent: [true; 5],
        meta: true,
    };
    tick.car.set_v_ego(20.);
    tick.car.set_left_blinker(true);
    tick.cc.set_lat_active(true);
    tick.cc
        .reborrow()
        .init_actuators()
        .set_parallax_active(true);
    tick.ss.set_enabled(true);
    tick.ss.set_active(true);
    tick.model.set_frame_id(12);
    tick.model.set_parallax_head("V4.2.0");
    let mut action = tick.model.reborrow().init_action();
    action.set_parallax_session(true);
    action.set_parallax_mode(2);
    let mut link = tick.model.reborrow().init_jetlink();
    link.set_frame_id(12);
    link.set_source(Source::Jetlink);
    link.set_phase("ACTIVE");
    link.set_generation("test");
    link.set_validated(true);
    link.set_execution_ms(25.);
    link.set_grid8_profile(Grid8Profile::Parallax420);
    link.set_grid8_connection(99);
    edit(&mut tick);
    if tick.meta {
        // Allocates an empty one, which is Off, unless the test set it.
        tick.model.reborrow().get_meta().unwrap();
    }
    let Tick {
        stamps,
        valid,
        sent,
        ..
    } = tick;
    let mut sm = State::new(&TOPICS, Default::default()).unwrap();
    let bytes = packets
        .iter_mut()
        .enumerate()
        .filter(|(i, _)| sent[*i])
        .map(|(i, packet)| {
            let mut ev = packet.get_root::<event::Builder>().unwrap();
            ev.set_log_mono_time(stamps[i]);
            ev.set_valid(valid[i]);
            capnp::serialize::write_message_to_words(packet)
        })
        .collect::<Vec<_>>();
    sm.update(NOW, &bytes).unwrap();
    sm
}

fn read(edit: impl FnOnce(&mut Tick<'_>)) -> Option<Alert> {
    acknowledgment(&state(edit), NOW)
}

fn mode(t: &mut Tick<'_>, mode: u8, section: u8) {
    let mut action = t.model.reborrow().get_action().unwrap();
    action.set_parallax_mode(mode);
    action.set_parallax_section(section);
}

fn seen(side: &str) -> Option<Alert> {
    Some(Alert {
        text1: "Blinker seen".into(),
        size: 1,
        status: 0,
        alert_type: format!("parallaxBlinker{side}/warning"),
        ..Alert::default()
    })
}

fn blocked() -> Option<Alert> {
    Some(Alert {
        text1: "Car in Blindspot".into(),
        size: 1,
        status: 1,
        alert_type: "laneChangeBlocked/warning".into(),
        ..Alert::default()
    })
}

#[test]
fn acknowledges_either_signal_in_every_steering_mode() {
    for (wire, section) in [(2, 0), (3, 1), (3, 3)] {
        for left in [true, false] {
            let edit = |t: &mut Tick<'_>| {
                mode(t, wire, section);
                t.car.set_left_blinker(left);
                t.car.set_right_blinker(!left);
                // A vehicle on the other side does not matter.
                t.car.set_left_blindspot(!left);
                t.car.set_right_blindspot(left);
            };
            assert_eq!(read(edit), seen(if left { "Left" } else { "Right" }));
        }
    }
}

#[test]
fn a_blind_spot_warns_only_on_the_signalled_side_from_lane_change_speed() {
    let limit = LANE_CHANGE_SPEED_MIN as f32;
    for left in [true, false] {
        let at = |speed: f32| {
            read(|t| {
                t.car.set_left_blinker(left);
                t.car.set_right_blinker(!left);
                t.car.set_left_blindspot(left);
                t.car.set_right_blindspot(!left);
                t.car.set_v_ego(speed);
            })
        };
        let side = if left { "Left" } else { "Right" };
        for speed in [0., limit - 0.01, f32::NAN] {
            assert_eq!(at(speed), seen(side), "{speed}");
        }
        for speed in [limit + 0.01, 20.] {
            assert_eq!(at(speed), blocked(), "{speed}");
        }
    }
}

#[test]
fn no_signal_or_hazard_lights_show_nothing() {
    for on in [true, false] {
        assert_eq!(
            read(|t| {
                t.car.set_left_blinker(on);
                t.car.set_right_blinker(on);
                t.car.set_left_blindspot(true);
                t.car.set_right_blindspot(true);
            }),
            None
        );
    }
}

#[test]
fn requires_parallax_to_be_steering_now() {
    let cases: &[fn(&mut Tick<'_>)] = &[
        |t| t.ss.set_active(false),
        |t| t.ss.set_enabled(false),
        |t| t.cc.set_lat_active(false),
        |t| {
            let mut actuators = t.cc.reborrow().get_actuators().unwrap();
            actuators.set_parallax_active(false);
        },
        |t| t.model.set_parallax_head(""),
        // Longitudinal only, slowing only, absent and malformed requests.
        |t| mode(t, 0, 0),
        |t| mode(t, 1, 0),
        |t| mode(t, 3, 4),
        |t| mode(t, 3, 5),
        |t| mode(t, 3, 0),
        |t| mode(t, 2, 1),
        |t| {
            let mut action = t.model.reborrow().get_action().unwrap();
            action.set_parallax_session(false);
        },
        |t| {
            t.model
                .reborrow()
                .get_jetlink()
                .unwrap()
                .set_validated(false)
        },
        |t| t.model.reborrow().get_jetlink().unwrap().set_phase("LOST"),
        |t| {
            t.model
                .reborrow()
                .get_jetlink()
                .unwrap()
                .set_loss_latched(true)
        },
        |t| {
            t.model
                .reborrow()
                .get_jetlink()
                .unwrap()
                .set_execution_ms(50.)
        },
        |t| t.model.reborrow().get_jetlink().unwrap().set_frame_id(11),
        |t| {
            let mut link = t.model.reborrow().get_jetlink().unwrap();
            link.set_grid8_profile(Grid8Profile::None);
        },
    ];
    for (i, edit) in cases.iter().enumerate() {
        assert_eq!(read(edit), None, "case {i}");
    }
}

#[test]
fn a_lane_change_keeps_its_own_prompts() {
    use LaneChangeState::*;
    for phase in [PreLaneChange, LaneChangeStarting, LaneChangeFinishing] {
        assert_eq!(
            read(|t| {
                let mut meta = t.model.reborrow().get_meta().unwrap();
                meta.set_lane_change_state(phase);
            }),
            None
        );
    }
    // No meta at all reads as Off and must not count as one.
    assert_eq!(read(|t| t.meta = false), None);
}

#[test]
fn never_covers_anything_selfdrived_asks_for() {
    let cases: &[fn(&mut Tick<'_>)] = &[
        |t| t.ss.set_alert_type("preLaneChangeLeft/warning"),
        |t| t.ss.set_alert_sound(AudibleAlert::Prompt),
        |t| t.ss.set_alert_hud_visual(VisualAlert::SteerRequired),
        |t| t.ss.set_alert_size(AlertSize::Small),
        |t| t.ss.set_alert_size(AlertSize::Full),
    ];
    for (i, edit) in cases.iter().enumerate() {
        assert_eq!(read(edit), None, "case {i}");
    }
}

#[test]
fn every_service_must_be_present_valid_and_within_150_ms() {
    for (i, service) in TOPICS.iter().enumerate() {
        assert_eq!(read(|t| t.sent[i] = false), None, "{service} never sent");
        assert_eq!(read(|t| t.valid[i] = false), None, "{service} invalid");
        for stamp in [0, NS - 151 * MS, NS + 10 * MS] {
            assert_eq!(read(|t| t.stamps[i] = stamp), None, "{service} {stamp}");
        }
        assert_eq!(read(|t| t.stamps[i] = NS - 149 * MS), seen("Left"));
    }
    // The receipt time expires as well, without a new packet.
    let sm = state(|_| {});
    assert_eq!(acknowledgment(&sm, NOW + 0.149), seen("Left"));
    assert_eq!(acknowledgment(&sm, NOW + 0.151), None);
    assert_eq!(acknowledgment(&sm, NOW - 0.01), None);
}

fn input(current: Alert) -> Input {
    Input {
        current,
        enabled: true,
        updated: true,
        receive_frame: 10,
        receive_time: 10.,
        started_frame: 1,
        started_time: 1.,
        now: 10.,
        tici: true,
    }
}

#[test]
fn it_is_only_a_fallback_for_an_empty_alert_and_is_not_kept() {
    let policy = Policy::new(true, str::to_owned);
    let existing = Alert {
        text1: "Existing message".into(),
        size: 2,
        alert_type: "steerSaturated/warning".into(),
        ..Alert::default()
    };
    // A real alert wins without even reading the signal.
    let mut previous = None;
    let real = policy.select(&input(existing.clone()));
    let shown = resolve(real, &mut previous, || panic!("read under an alert"));
    assert_eq!(shown.as_ref(), Some(&existing));
    assert_eq!(previous.as_ref(), Some(&existing));

    // So does the unresponsive takeover alert.
    let mut lost = input(Alert::default());
    lost.updated = false;
    lost.now = 16.;
    let shown = resolve(policy.select(&lost), &mut previous, || {
        panic!("read under a takeover alert")
    });
    assert_eq!(shown.unwrap().text1, "TAKE CONTROL IMMEDIATELY");

    // Without a signal the last real alert still fades out as before.
    let empty = || policy.select(&input(Alert::default()));
    assert_eq!(resolve(empty(), &mut previous, || None), None);
    assert_eq!(previous.as_ref(), Some(&existing));

    // The signal replaces that fade and leaves nothing to fade itself.
    assert_eq!(
        resolve(empty(), &mut previous, || seen("Left")),
        seen("Left")
    );
    assert_eq!(previous, None);
    assert_eq!(resolve(empty(), &mut previous, || None), None);
    assert_eq!(previous, None);
}

#[test]
fn layout_matches_the_existing_lane_change_prompts() {
    use icons::{turn_signal, Side};
    for name in ["preLaneChangeLeft", "parallaxBlinkerLeft"] {
        assert!(turn_signal(name) == Some(Side::Left), "{name}");
    }
    for name in ["preLaneChangeRight", "parallaxBlinkerRight"] {
        assert!(turn_signal(name) == Some(Side::Right), "{name}");
    }
    for name in ["laneChange", "laneChangeBlocked", "steerSaturated", ""] {
        assert!(turn_signal(name).is_none(), "{name}");
    }
    // The comma 4 screen is 240 px high.
    for (alert, height) in [
        (seen("Left"), 140.),
        (seen("Right"), 140.),
        (blocked(), 200.),
    ] {
        assert_eq!(paint::height(&alert.unwrap(), 240.), height);
    }
    for (name, height) in [
        ("preLaneChangeLeft/warning", 140.),
        ("preLaneChangeRight/warning", 140.),
        ("laneChange/warning", 140.),
        ("steerSaturated/warning", 240.),
    ] {
        let alert = Alert {
            alert_type: name.into(),
            ..Alert::default()
        };
        assert_eq!(paint::height(&alert, 240.), height, "{name}");
    }
}
