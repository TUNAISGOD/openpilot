use super::*;
use crate::onroad::hud::slots::Slots;
use capnp::message::Builder;
use openpilot_cereal::{
    car_capnp::{
        car_control::{self, actuators::LongControlState},
        car_state::{self, GearShifter},
    },
    log_capnp::{
        controls_state, event,
        longitudinal_plan::{self, LongitudinalPlanSource},
        selfdrive_state,
    },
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
    Tracker.read(&state(edit), NOW)
}

fn vturn(edit: impl FnOnce(&mut Tick<'_>)) -> Option<Hint> {
    read(|t| {
        t.nav.set_desired_source("vturn");
        edit(t);
    })
}

#[test]
fn the_selected_limit_names_the_cap() {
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
        ("vturn:c", "", "Vturn", ColorMode::Apply),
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
            }
        })
        .unwrap();
        assert_eq!(hint.label, label, "{raw}");
        assert_eq!(hint.mode, expected_mode, "{raw}");
        assert_eq!(hint.target, if stock { 60.875 } else { 60. });
    }
}

#[test]
fn the_cap_stays_visible_however_the_car_is_controlled() {
    // Each of these hid Vturn on the comma 4 while Carrot Vision kept showing it.
    let cases: &[fn(&mut Tick<'_>)] = &[
        |_| {},
        |t| {
            t.cc.reborrow()
                .get_actuators()
                .unwrap()
                .set_parallax_active(true)
        },
        |t| t.sd.set_experimental_mode(true),
        |t| t.cc.reborrow().get_actuators().unwrap().set_accel(0.),
        |t| t.cc.reborrow().get_actuators().unwrap().set_accel(0.4),
        // Holding at or below the cap, including carrot-man's in-curve hold.
        |t| {
            t.cc.reborrow().get_actuators().unwrap().set_accel(0.);
            t.car.set_v_ego(16.);
        },
        |t| t.car.set_v_ego(6.),
        // The lead, the model or a stop decides the acceleration.
        |t| t.plan.set_a_target_base(0.1),
        |t| {
            t.plan.set_has_lead(true);
            t.plan
                .set_longitudinal_plan_source(LongitudinalPlanSource::Lead0);
        },
        |t| {
            t.plan
                .set_longitudinal_plan_source(LongitudinalPlanSource::E2e)
        },
        |t| t.plan.set_x_state(3),
        |t| t.plan.set_should_stop(true),
        |t| t.controls.set_force_decel(true),
        |t| {
            t.cc.reborrow()
                .get_actuators()
                .unwrap()
                .set_long_control_state(LongControlState::Off)
        },
        |t| t.cc.set_long_active(false),
        // Selfdrive stays enabled during a gas override and a standstill.
        |t| t.sd.set_active(false),
        |t| t.car.set_gas_pressed(true),
        |t| {
            t.car.set_standstill(true);
            t.car.set_v_ego(0.);
        },
        // The messages need not belong to one control step.
        |t| t.controls.set_longitudinal_plan_mono_time(PLAN - 50 * MS),
        |t| t.plan.set_cruise_target(58.),
        |t| t.cc.reborrow().get_actuators().unwrap().set_a_target(-0.3),
        |t| t.stamps[3] = NS - 60 * MS,
        |t| t.stamps[5] = NS - 400 * MS,
        |t| t.invalid = Some(1),
        |t| t.invalid = Some(3),
        |t| t.invalid = Some(4),
    ];
    for (i, edit) in cases.iter().enumerate() {
        let hint = vturn(edit).unwrap_or_else(|| panic!("case {i}"));
        assert_eq!(hint.label, "Vturn", "case {i}");
        assert_eq!(hint.mode, ColorMode::Apply, "case {i}");
        assert_eq!(hint.target, 60., "case {i}");
    }
}

#[test]
fn disengaged_or_invalid_vehicle_state_shows_nothing() {
    let cases: &[fn(&mut Tick<'_>)] = &[
        |t| t.sd.set_enabled(false),
        |t| t.car.set_can_valid(false),
        |t| t.car.set_can_timeout(true),
        |t| t.car.set_vehicle_sensors_invalid(true),
        |t| t.car.set_gear_shifter(GearShifter::Park),
        |t| t.car.set_gear_shifter(GearShifter::Neutral),
        |t| t.car.set_gear_shifter(GearShifter::Reverse),
        |t| t.car.set_parking_brake(true),
        |t| t.car.set_v_ego(f32::NAN),
    ];
    for (i, edit) in cases.iter().enumerate() {
        assert_eq!(vturn(edit), None, "case {i}");
        assert_eq!(read(edit), None, "vehicle navigation case {i}");
    }
}

#[test]
fn the_cap_must_be_below_the_set_speed_on_the_panel() {
    let at = |set: f32, cluster: f32, cap: i32| {
        vturn(|t| {
            t.car.set_v_cruise(set);
            t.car.set_v_cruise_cluster(cluster);
            t.nav.set_desired_speed(cap);
        })
        .map(|hint| hint.target)
    };
    assert_eq!(at(61., 61., 60), Some(60.));
    assert_eq!(at(60., 60., 60), None);
    assert_eq!(at(50., 50., 60), None);
    // The two set speeds can differ on cars with their own cruise display.
    assert_eq!(at(60., 63., 60), None);
    assert_eq!(at(63., 60., 60), None);
    // The panel shows "--", or the paddle deceleration cleared the set speed.
    for unset in [0., -1., 255., f32::NAN] {
        assert_eq!(at(unset, unset, 60), None, "{unset}");
        assert_eq!(at(100., unset, 60), None, "{unset}");
        assert_eq!(at(unset, 100., 60), None, "{unset}");
    }
    for cap in [0, -1, 145, 250] {
        assert_eq!(at(160., 160., cap), None, "{cap}");
    }
}

#[test]
fn only_known_sources_and_the_current_route_owner_name_a_cap() {
    // Never a generic "apply" or "auto" label for an unnamed or other source.
    for raw in ["", "none", "gas", "model", "apply", "gap", "cam", "road"] {
        assert_eq!(read(|t| t.nav.set_desired_source(raw)), None, "{raw}");
    }
    for raw in ["stock_turn", "stock_ramp", "hda_curve", "hda_ramp"] {
        let limit = |external: bool, can_timeout: bool| {
            read(|t| {
                t.nav.set_desired_source(raw);
                t.nav.set_external_route_active(external);
                t.car.set_can_timeout(can_timeout);
            })
            .map(|hint| hint.mode)
        };
        assert_eq!(limit(false, false), Some(ColorMode::Vehicle), "{raw}");
        assert_eq!(limit(true, false), None, "{raw}");
        assert_eq!(limit(false, true), None, "{raw}");
    }
    // External guidance does not own the vision limit.
    assert!(vturn(|t| t.nav.set_external_route_active(true)).is_some());
    // carrot-man sends the floating cap only with its two junction sources.
    assert_eq!(vturn(|t| t.nav.set_stock_junction_target_speed(60.)), None);
}

#[test]
fn stale_or_invalid_inputs_expire_without_a_hold() {
    for (i, topic) in TOPICS.iter().enumerate() {
        let used = matches!(*topic, "carState" | "selfdriveState" | "carrotMan");
        assert_eq!(vturn(|t| t.invalid = Some(i)).is_none(), used, "{topic}");
    }
    // Slots::from_messages drops an unrefreshed carrotMan at the same time.
    let mut sm = state(|t| t.nav.set_desired_source("vturn"));
    assert!(Tracker.read(&sm, NOW + 0.099).is_some());
    assert_eq!(Tracker.read(&sm, NOW + 0.101), None);
    assert_eq!(Tracker.read(&sm, NOW - 0.001), None);
    let mut later = |at: f64| {
        let mut packets = [Builder::new_default(), Builder::new_default()];
        for (i, packet) in packets.iter_mut().enumerate() {
            let mut ev = packet.init_root::<event::Builder>();
            ev.set_valid(true);
            if i == 0 {
                ev.init_selfdrive_state().set_enabled(true);
            } else {
                let mut car = ev.init_car_state();
                car.set_can_valid(true);
                car.set_gear_shifter(GearShifter::Drive);
                car.set_v_cruise(100.);
                car.set_v_cruise_cluster(100.);
            }
        }
        sm.update(
            at,
            &packets.map(|p| capnp::serialize::write_message_to_words(&p)),
        )
        .unwrap();
        Tracker.read(&sm, at)
    };
    assert!(later(NOW + 0.99).is_some());
    assert_eq!(later(NOW + 1.01), None);
    let mut lost = state(|t| t.nav.set_desired_source("vturn"));
    lost.mirror_lost();
    assert_eq!(Tracker.read(&lost, NOW), None);
}

#[test]
fn a_reason_and_a_speed_limit_keep_their_own_cells() {
    let hint = vturn(|_| {});
    for (raw, label) in [("cam", "cam"), ("hda_section", "HDA section")] {
        let limit = || {
            Some(Slot {
                label: label.into(),
                value: "80".into(),
                color_mode: ColorMode::External.code(),
            })
        };
        let [left, right] = cells(limit(), raw, hint, 1., false).map(Option::unwrap);
        assert_eq!((left.label.as_str(), left.value.as_str()), (label, "80"));
        assert_eq!(
            (right.label.as_str(), right.value.as_str()),
            ("Vturn", "60")
        );
        assert_eq!(right.color_mode, ColorMode::Apply.code());
        // One cell keeps the speed limit.
        let [left, right] = cells(limit(), raw, hint, 1., true);
        assert!(left.is_none());
        assert_eq!(right.unwrap().label, label);
    }
}

#[test]
fn vehicle_and_external_cameras_share_one_label() {
    let limit = |raw: &str, provider: &str, single: bool| {
        let sm = state(|t| {
            t.nav.set_desired_source(raw);
            t.nav.set_decel_provider(provider);
        });
        let man = messages::carrot_man(&sm).unwrap();
        let slots = Slots::from_messages(&sm, man, 101., 1., NOW, false).unwrap();
        let [first, second] = cells(slots.reason, raw, Tracker.read(&sm, NOW), 1., single);
        assert_ne!(first.is_some(), second.is_some(), "{raw}");
        assert_eq!(second.is_some(), single, "{raw}");
        let slot = first.or(second).unwrap();
        (slot.label, slot.value, slot.color_mode)
    };
    let slot = |label: &str, mode: ColorMode| (label.to_owned(), "60".to_owned(), mode.code());
    for single in [false, true] {
        for (raw, provider, label, mode) in [
            ("hda", "hda", "cam", ColorMode::Vehicle),
            ("cam", "carrot_navi_v2", "cam", ColorMode::External),
            // Every other label keeps its provider.
            ("hda_section", "hda", "HDA section", ColorMode::Vehicle),
            ("hda_bump", "hda", "HDA bump", ColorMode::Vehicle),
            ("school", "hda", "HDA school", ColorMode::Vehicle),
            ("cam", "naver_v1", "N cam", ColorMode::External),
            ("cam", "tmap_legacy", "T cam", ColorMode::External),
        ] {
            assert_eq!(limit(raw, provider, single), slot(label, mode), "{raw}");
        }
    }
}

#[test]
fn previews_and_unnamed_limits_do_not_fill_cells() {
    for (raw, label) in [
        ("stock_ramp", "Ramp"),
        ("stock_turn", "Turn"),
        ("hda_ramp", "Ramp"),
        ("vturn", "Vturn"),
        ("atc", "ATC"),
        ("atc2", "NAVI"),
        ("route", "NAVI"),
        // The curve preview (43) is present in every case but names no limit.
        ("none", ""),
        ("", ""),
        ("model", ""),
        ("gas", ""),
        ("cam", ""),
        ("hda_section", ""),
        ("school", ""),
    ] {
        let sm = state(|t| t.nav.set_desired_source(raw));
        let man = messages::carrot_man(&sm).unwrap();
        let slots = Slots::from_messages(&sm, man, 101., 1., NOW, false).unwrap();
        let hint = Tracker.read(&sm, NOW);
        let [beside, second] = cells(slots.reason, raw, hint, 1., false);
        assert!(second.is_none(), "{raw}");
        let warning = matches!(raw, "cam" | "hda_section" | "school");
        assert_eq!(beside.is_some(), warning || !label.is_empty(), "{raw}");
        if !label.is_empty() {
            let slot = beside.unwrap();
            assert_eq!((slot.label.as_str(), slot.value.as_str()), (label, "60"));
        } else if let Some(warning) = beside {
            let [left, right] = cells(Some(warning), raw, None, 1., true);
            assert!(left.is_none());
            assert_eq!(right.unwrap().value, "60");
        }
    }
    let hint = read(|_| {});
    let [beside, second] = cells(None, "hda_ramp", hint, 0.621371, false);
    assert!(second.is_none());
    let slot = beside.unwrap();
    assert_eq!(slot.label, "Ramp");
    assert_eq!(slot.value, "37");
    assert_eq!(slot.color_mode, ColorMode::Vehicle.code());
    let [single_left, single_right] = cells(None, "hda_ramp", hint, 1., true);
    assert!(single_left.is_none());
    let single_slot = single_right.unwrap();
    assert_eq!(single_slot.label, "Ramp");
    assert_eq!(single_slot.value, "60");
}
