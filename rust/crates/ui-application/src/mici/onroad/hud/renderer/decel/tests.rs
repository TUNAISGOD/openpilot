use super::*;
use crate::onroad::hud::slots::Slots;
use capnp::message::Builder;
use openpilot_cereal::{
    car_capnp::{
        car_control,
        car_state::{self, GearShifter},
    },
    log_capnp::{controls_state, event, longitudinal_plan, selfdrive_state},
};

const NOW: f64 = 10.;
const NS: u64 = 10_000_000_000;
const MS: u64 = 1_000_000;
const PLAN: u64 = NS - 10 * MS;
const TOPICS: [&str; 6] = [
    "carState",
    "carControl",
    "selfdriveState",
    "controlsState",
    "longitudinalPlan",
    "carrotMan",
];

struct Tick<'a> {
    car: car_state::Builder<'a>,
    cc: car_control::Builder<'a>,
    sd: selfdrive_state::Builder<'a>,
    controls: controls_state::Builder<'a>,
    plan: longitudinal_plan::Builder<'a>,
    nav: carrot_man::Builder<'a>,
    stamps: [u64; 6],
    invalid: Option<usize>,
}

fn state(edit: impl FnOnce(&mut Tick<'_>)) -> State {
    let mut packets = TOPICS.map(|_| Builder::new_default());
    let [car, cc, sd, controls, plan, nav] =
        packets.each_mut().map(|b| b.init_root::<event::Builder>());
    let mut tick = Tick {
        car: car.init_car_state(),
        cc: cc.init_car_control(),
        sd: sd.init_selfdrive_state(),
        controls: controls.init_controls_state(),
        plan: plan.init_longitudinal_plan(),
        nav: nav.init_carrot_man(),
        stamps: [NS, NS, NS, NS - 1000, PLAN, NS - 30 * MS],
        invalid: None,
    };
    tick.car.set_can_valid(true);
    tick.car.set_gear_shifter(GearShifter::Drive);
    tick.car.set_v_cruise(100.);
    tick.car.set_v_cruise_cluster(101.);
    tick.car.set_v_ego(22.);
    tick.car.set_v_clu_ratio(0.96);
    tick.sd.set_enabled(true);
    tick.sd.set_active(true);
    tick.cc.set_enabled(true);
    tick.cc.set_long_active(true);
    let mut actuators = tick.cc.reborrow().init_actuators();
    actuators.set_long_control_state(LongControlState::Pid);
    actuators.set_accel(-0.45);
    actuators.set_a_target(-0.4);
    tick.controls.set_longitudinal_plan_mono_time(PLAN);
    tick.controls.set_long_control_state(LongControlState::Pid);
    tick.plan
        .set_longitudinal_plan_source(LongitudinalPlanSource::Cruise);
    tick.plan.set_x_state(2);
    tick.plan.set_cruise_target(60.);
    tick.plan.set_a_target(-0.4);
    tick.plan.set_a_target_base(-0.4);
    tick.plan.set_planner_execution_time(0.002);
    tick.nav.set_desired_source("hda_ramp");
    tick.nav.set_desired_speed(60);
    tick.nav.set_vehicle_navi_curve_current_speed(43.);
    tick.nav.set_vehicle_navi_curve_is_ramp(true);
    edit(&mut tick);
    let Tick {
        stamps, invalid, ..
    } = tick;
    let mut sm = State::new(&TOPICS, Default::default()).unwrap();
    let bytes = packets
        .iter_mut()
        .enumerate()
        .map(|(i, packet)| {
            let mut ev = packet.get_root::<event::Builder>().unwrap();
            ev.set_log_mono_time(stamps[i]);
            ev.set_valid(invalid != Some(i));
            capnp::serialize::write_message_to_words(packet)
        })
        .collect::<Vec<_>>();
    sm.update(NOW, &bytes).unwrap();
    sm
}

fn read(edit: impl FnOnce(&mut Tick<'_>)) -> Option<Hint> {
    Tracker::default().read(&state(edit), NOW)
}

#[test]
fn only_the_selected_limit_can_name_the_request() {
    for (raw, kind, label, expected_mode) in [
        ("hda_ramp", "", "Ramp", ColorMode::Vehicle),
        ("ramp:v", "", "Ramp", ColorMode::Vehicle),
        ("ramp", "", "Ramp", ColorMode::External),
        ("stock_ramp", "", "Ramp", ColorMode::Vehicle),
        ("stock_turn", "", "Turn", ColorMode::Vehicle),
        ("turn:v", "", "Turn", ColorMode::Vehicle),
        ("hda_curve", "", "Curve", ColorMode::Vehicle),
        ("curve:v", "", "Curve", ColorMode::Vehicle),
        ("vturn", "", "Vturn", ColorMode::Apply),
        ("atc", "atc left", "Turn", ColorMode::External),
        ("atc", "turn right prepare", "Turn", ColorMode::External),
        ("atc", "fork left", "ATC", ColorMode::External),
        ("atc", "straight", "ATC", ColorMode::External),
        ("atc2", "turn left", "NAVI", ColorMode::External),
        ("route", "", "NAVI", ColorMode::External),
    ] {
        let stock = raw.starts_with("stock_");
        let hint = read(|t| {
            t.nav.set_desired_source(raw);
            t.nav.set_atc_type(kind);
            if stock {
                t.nav.set_stock_junction_target_speed(60.875);
                t.plan.set_cruise_target(60.875);
            }
        })
        .unwrap();
        assert_eq!(hint.label, label, "{raw}");
        assert_eq!(hint.mode, expected_mode, "{raw}");
        assert_eq!(hint.target, if stock { 60.875 } else { 60. });
    }
    assert_eq!(
        read(|t| {
            t.nav.set_desired_source("stock_ramp");
            t.nav.set_stock_junction_target_speed(60.875);
        }),
        None
    );
}

#[test]
fn inactive_manual_or_invalid_motion_never_displays_deceleration() {
    let cases: &[fn(&mut Tick<'_>)] = &[
        |t| t.car.set_gas_pressed(true),
        |t| t.car.set_brake_pressed(true),
        |t| t.car.set_brake_hold_active(true),
        |t| t.car.set_soft_hold_active(2),
        |t| t.car.set_parking_brake(true),
        |t| t.car.set_standstill(true),
        |t| t.car.set_gear_shifter(GearShifter::Park),
        |t| t.car.set_gear_shifter(GearShifter::Reverse),
        |t| t.car.set_can_valid(false),
        |t| t.car.set_can_timeout(true),
        |t| t.car.set_acc_faulted(true),
        |t| t.car.set_vehicle_sensors_invalid(true),
        |t| t.car.set_v_ego(f32::NAN),
        |t| t.car.set_v_ego(0.),
        |t| t.cc.set_long_active(false),
        |t| t.cc.set_enabled(false),
        |t| t.sd.set_enabled(false),
        |t| t.sd.set_active(false),
        |t| {
            t.cc.reborrow()
                .get_actuators()
                .unwrap()
                .set_long_control_state(LongControlState::Off)
        },
    ];
    for (i, edit) in cases.iter().enumerate() {
        assert_eq!(read(edit), None, "case {i}");
    }
    for accel in [0.2, 0., -0.001, -0.05, f32::NAN, f32::NEG_INFINITY] {
        assert_eq!(
            read(|t| {
                t.car.set_a_ego(-2.);
                t.cc.reborrow().get_actuators().unwrap().set_accel(accel);
            }),
            None
        );
    }
}

#[test]
fn independent_overrides_and_unmatched_caps_show_nothing() {
    let cases: &[fn(&mut Tick<'_>)] = &[
        |t| t.nav.set_external_route_active(true),
        |t| t.nav.set_desired_source("none"),
        |t| t.nav.set_desired_source("gas"),
        |t| t.nav.set_desired_source("model"),
        |t| t.nav.set_desired_speed(59),
        |t| t.nav.set_stock_junction_target_speed(60.),
        |t| t.plan.set_cruise_target(60.01),
        |t| t.plan.set_cruise_target(f32::NAN),
        |t| t.car.set_v_cruise(60.),
        |t| t.car.set_v_cruise(255.),
        |t| {
            t.car.set_v_cruise(120.);
            t.nav.set_desired_speed(143);
            t.plan.set_cruise_target(120.);
        },
        |t| t.car.set_v_ego(14.),
        |t| t.plan.set_should_stop(true),
        |t| t.plan.set_x_state(3),
        |t| t.plan.set_fcw(true),
        |t| t.plan.set_signal_assist_action(2),
        |t| t.plan.set_a_target_base(0.1),
        |t| t.controls.set_force_decel(true),
        |t| t.controls.set_longitudinal_plan_mono_time(PLAN - 1),
        |t| t.sd.set_experimental_mode(true),
        |t| {
            t.cc.reborrow()
                .get_actuators()
                .unwrap()
                .set_parallax_active(true)
        },
        |t| t.cc.reborrow().get_actuators().unwrap().set_a_target(-0.3),
        |t| t.stamps[3] = NS - 6 * MS,
        |t| t.stamps[5] = PLAN - MS,
    ];
    for (i, edit) in cases.iter().enumerate() {
        assert_eq!(read(edit), None, "case {i}");
    }
    for source in [
        LongitudinalPlanSource::Lead0,
        LongitudinalPlanSource::Lead1,
        LongitudinalPlanSource::E2e,
    ] {
        assert_eq!(
            read(|t| {
                t.nav.set_desired_source("vturn");
                t.plan.set_longitudinal_plan_source(source);
            }),
            None
        );
    }
    // NX4 left-turn approach: the lead slows the car well below the 30 km/h ATC cap.
    assert_eq!(
        read(|t| {
            t.nav.set_desired_source("atc");
            t.nav.set_atc_type("atc left");
            t.nav.set_desired_speed(30);
            t.plan.set_cruise_target(30.);
            t.plan.set_has_lead(true);
            t.plan.set_x_state(0);
            t.car.set_v_ego(6.);
        }),
        None
    );
    // A front car alone does not make it the solver's limiting source.
    let hint = read(|t| {
        t.plan.set_has_lead(true);
        t.plan.set_x_state(0);
        t.car.set_v_ego(16.5); // 59.4 km/h physical, 61.9 cluster
        t.nav.set_desired_source("vturn");
    })
    .unwrap();
    assert_eq!(hint.label, "Vturn");
    assert_eq!(hint.mode, ColorMode::Apply);
}

#[test]
fn stale_delayed_future_invalid_and_dropped_packets_expire() {
    for (i, topic) in TOPICS.iter().enumerate() {
        assert_eq!(read(|t| t.invalid = Some(i)), None, "invalid {topic}");
        for stamp in [0, NS + 1, NS - 201 * MS] {
            assert_eq!(read(|t| t.stamps[i] = stamp), None, "{topic} {stamp}");
        }
    }
    let mut tracker = Tracker::default();
    let mut sm = state(|_| {});
    assert_eq!(tracker.read(&sm, NOW).unwrap().label, "Ramp");
    assert_eq!(tracker.read(&sm, NOW + 0.101), None);
    sm.mirror_lost();
    assert_eq!(tracker.read(&sm, NOW), None);
}

#[test]
fn new_navigation_or_plan_cannot_reassign_an_earlier_command() {
    let mut tracker = Tracker::default();
    let first = state(|_| {});
    assert_eq!(tracker.read(&first, NOW).unwrap().target, 60.);
    let next = state(|t| {
        t.stamps[5] = PLAN + MS;
        t.nav.set_desired_speed(58);
        t.stamps[4] = PLAN + 6 * MS;
        t.plan.set_cruise_target(58.);
    });
    // Same source, newer cap not consumed yet. Keep the exact consumed plan.
    assert_eq!(tracker.read(&next, NOW).unwrap().target, 60.);
    assert_eq!(Tracker::default().read(&next, NOW), None);
    let changed = state(|t| {
        t.stamps[5] = PLAN + 2 * MS;
        t.nav.set_desired_source("vturn");
    });
    assert_eq!(tracker.read(&changed, NOW), None);
    let mut tracker = Tracker::default();
    tracker.read(&first, NOW);
    let lead = state(|t| {
        t.stamps[4] = PLAN + 6 * MS;
        t.plan
            .set_longitudinal_plan_source(LongitudinalPlanSource::Lead0);
    });
    assert_eq!(tracker.read(&lead, NOW), None);
}

#[test]
fn phase_skew_preserves_the_consumed_plan_and_its_navigation_input() {
    let mut tracker = Tracker::default();
    let mismatch = state(|t| {
        // The first command references an older plan the UI has never seen.
        t.controls.set_longitudinal_plan_mono_time(PLAN - 50 * MS);
    });
    assert_eq!(tracker.read(&mismatch, NOW), None);
    let follow = state(|t| {
        // A tick later, both input streams have advanced, but controls used
        // the previous plan and its 60 km/h cap, not the new 58 km/h cap.
        for stamp in &mut t.stamps {
            *stamp += 50 * MS;
        }
        t.nav.set_desired_speed(58);
        t.plan.set_cruise_target(58.);
    });
    assert_eq!(Tracker::default().read(&follow, NOW + 0.05), None);
    assert_eq!(tracker.read(&follow, NOW + 0.05).unwrap().target, 60.);
}

#[test]
fn no_retention_across_source_changes_or_driver_interventions() {
    let first = state(|_| {});
    for source in ["vturn", "stock_ramp", "ramp:v"] {
        let mut tracker = Tracker::default();
        tracker.read(&first, NOW);
        let changed = state(|t| {
            t.stamps[5] = PLAN + MS;
            t.nav.set_desired_source(source);
        });
        assert_eq!(tracker.read(&changed, NOW), None, "{source}");
    }
    let next = state(|t| {
        t.stamps[5] = PLAN + MS;
        t.nav.set_desired_speed(58);
    });
    for interrupted in [
        state(|t| t.car.set_gas_pressed(true)),
        state(|t| t.invalid = Some(1)),
        state(|t| t.cc.reborrow().get_actuators().unwrap().set_accel(0.)),
    ] {
        let mut tracker = Tracker::default();
        tracker.read(&first, NOW);
        assert_eq!(tracker.read(&interrupted, NOW), None);
        assert_eq!(tracker.read(&next, NOW), None);
    }
}

#[test]
fn previews_do_not_fill_cells_and_normal_speed_warnings_survive() {
    for raw in [
        "stock_ramp",
        "stock_turn",
        "hda_ramp",
        "vturn",
        "atc",
        "atc2",
        "route",
        "none",
        "cam",
        "hda_section",
        "school",
    ] {
        let sm = state(|t| {
            t.nav.set_desired_source(raw);
            t.cc.reborrow().get_actuators().unwrap().set_accel(0.);
        });
        let man = messages::carrot_man(&sm).unwrap();
        let slots = Slots::from_messages(&sm, man, 101., 1., NOW, false).unwrap();
        let hint = Tracker::default().read(&sm, NOW);
        let [info, status] = cells(slots.reason, raw, hint, 1., false);
        assert!(status.is_none());
        assert_eq!(
            info.is_some(),
            matches!(raw, "cam" | "hda_section" | "school"),
            "{raw}"
        );
        if let Some(warning) = info {
            let [left, right] = cells(Some(warning), raw, None, 1., true);
            assert!(left.is_none());
            assert_eq!(right.unwrap().value, "60");
        }
    }
    let hint = read(|_| {});
    let [left, status] = cells(None, "hda_ramp", hint, 0.621371, false);
    assert!(left.is_none());
    let slot = status.unwrap();
    assert_eq!(slot.label, "Ramp");
    assert_eq!(slot.value, "37");
    assert_eq!(slot.color_mode, ColorMode::Vehicle.code());
    let [single_left, single_right] = cells(None, "hda_ramp", hint, 1., true);
    assert!(single_left.is_none());
    let single_slot = single_right.unwrap();
    assert_eq!(single_slot.label, "Ramp");
    assert_eq!(single_slot.value, "60");
}
