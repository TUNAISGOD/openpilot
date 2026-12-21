use super::*;
use capnp::{message::Builder, serialize};

const STEP: u64 = 50_000_000;

fn nav(kind: i32, distance: f64) -> Frame {
    Frame {
        speed: 6.,
        yaw: Some(0.),
        nav: Some(Guidance {
            session: 1,
            kind,
            distance,
            eligible: true,
        }),
        ..Frame::default()
    }
}

fn enter(frame: Frame) -> Section {
    let mut state = Section::default();
    for i in 0..=4 {
        state.update(frame, i * STEP);
        assert_eq!(state.active, i == 4);
    }
    state
}

#[test]
fn approach_is_bounded_and_survives_braking_but_not_stale_or_canceled_guidance() {
    for kind in 1..=4 {
        for (speed, limit) in [(1., 35.), (15., 90.), (30., 120.)] {
            let mut state = Section::default();
            for i in 0..8 {
                state.update(
                    Frame {
                        speed,
                        ..nav(kind, limit + 1.)
                    },
                    i * STEP,
                );
                assert!(!state.active);
            }
            let mut state = enter(Frame {
                speed,
                ..nav(kind, limit)
            });
            state.update(nav(kind, limit - 10.), 5 * STEP);
            assert!(state.active);
            state.update(
                Frame {
                    speed: 1.,
                    ..nav(kind, limit + 1.)
                },
                6 * STEP,
            );
            assert!(!state.active);
        }
        let mut state = enter(nav(kind, 30.));
        state.update(nav(kind, 29.), 7 * STEP);
        assert!(!state.active);
        let mut state = enter(nav(kind, 30.));
        state.update(Frame::default(), 5 * STEP);
        assert!(!state.active);
        let mut state = enter(nav(kind, 16.));
        state.update(nav(kind, 0.), 5 * STEP);
        assert!(!state.active);
    }
}

#[test]
fn each_new_prompt_requires_confirmation_and_its_own_near_turn_evidence() {
    let red = Frame {
        red_stop: true,
        ..Frame::default()
    };
    let mut changed = nav(1, 8.);
    changed.nav.as_mut().unwrap().session = 2;
    for (first, second) in [
        (red, nav(1, 20.)),
        (nav(1, 8.), red),
        (nav(1, 8.), nav(2, 20.)),
        (nav(1, 8.), nav(1, 30.)),
        (nav(1, 8.), changed),
    ] {
        let mut state = enter(first);
        for i in 5..=9 {
            state.update(second, i * STEP);
            assert_eq!(state.active, i == 9);
        }
        state.update(nav(1, 0.), 10 * STEP);
        assert!(!state.active);
    }
    let mut state = enter(nav(1, 8.));
    state.update(nav(1, 0.), 5 * STEP);
    assert!(state.active);
    changed.nav.as_mut().unwrap().distance = 0.;
    state.update(changed, 6 * STEP);
    assert!(!state.active);
}

#[test]
fn both_turns_survive_instruction_changes_until_wheel_and_yaw_settle() {
    for (kind, sign) in [(1, 1.), (2, -1.)] {
        let mut state = enter(nav(kind, 8.));
        state.update(nav(kind, 0.), 5 * STEP);
        assert!(state.active);
        let mut next = nav(3 - kind, 300.);
        next.nav.as_mut().unwrap().eligible = false; // prepare only
        for i in 6..=45 {
            state.update(
                Frame {
                    angle: sign * 80.,
                    yaw: Some(sign * 25.),
                    ..next
                },
                i * STEP,
            );
            assert!(state.active);
        }
        for i in 46..=55 {
            state.update(next, i * STEP);
            assert!(state.active);
        }
        state.update(
            Frame {
                angle: sign * 25.,
                ..next
            },
            56 * STEP,
        );
        for i in 57..=67 {
            state.update(next, i * STEP);
            assert_eq!(state.active, i < 67);
        }
    }
}

#[test]
fn zero_jitter_cannot_restart_exit_and_both_time_and_distance_are_bounded() {
    for (speed, turning, steps) in [
        (6., false, 30),
        (15., false, 16),
        (4., true, 160),
        (13., true, 100),
    ] {
        let mut state = enter(nav(1, 8.));
        for i in 0..=steps + 1 {
            state.update(
                Frame {
                    angle: if turning { 60. } else { 0. },
                    yaw: Some(if turning { 15. } else { 0. }),
                    speed,
                    ..nav(1, (i % 2) as f64)
                },
                (5 + i) * STEP,
            );
            if i < steps {
                assert!(state.active);
            }
            if i > steps {
                assert!(!state.active);
            }
        }
    }
}

#[test]
fn first_turn_evidence_must_precede_both_grace_limits() {
    for (speed, limit) in [(4., 30), (15., 16)] {
        for first in [limit - 1, limit] {
            let mut state = enter(nav(1, 8.));
            for i in 0..=limit {
                state.update(
                    Frame {
                        speed,
                        angle: if i >= first { 20. } else { 0. },
                        yaw: Some(if i >= first { 6. } else { 0. }),
                        ..nav(1, 0.)
                    },
                    (5 + i) * STEP,
                );
                assert_eq!(state.active, i < limit || first < limit);
            }
        }
    }
}

#[test]
fn extension_requires_motion_and_current_directional_evidence() {
    let turn = nav(1, 0.);
    for frame in [
        Frame { yaw: None, ..turn },
        Frame {
            yaw: Some(f64::NAN),
            ..turn
        },
        Frame {
            yaw: Some(-6.),
            ..turn
        },
        Frame {
            angle: -21.,
            ..turn
        },
        Frame {
            stopped: true,
            ..turn
        },
        Frame {
            speed: 0.29,
            ..turn
        },
        Frame { nav: None, ..turn },
    ] {
        let mut state = enter(nav(1, 8.));
        state.update(frame, 5 * STEP);
        assert!(!state.active);
    }
    for kind in [3, 4] {
        for changing in [Some(3), Some(4), None] {
            let mut state = enter(nav(kind, 8.));
            state.update(
                Frame {
                    changing,
                    ..nav(kind, 0.)
                },
                5 * STEP,
            );
            assert_eq!(state.active, changing == Some(kind));
            state.update(nav(kind, -2.), 6 * STEP);
            assert!(!state.active);
        }
    }
}

fn packet(now: f64, fill: impl FnOnce(event::Builder<'_>)) -> Vec<u8> {
    let mut msg = Builder::new_default();
    let mut e = msg.init_root::<event::Builder>();
    e.set_valid(true);
    e.set_log_mono_time((now * 1e9).round() as u64);
    fill(e);
    serialize::write_message_to_words(&msg)
}

fn scene(now: f64, red: i32, x: i32, session: bool) -> State {
    let mut sm = State::new(
        &[
            "longitudinalPlan",
            "carControl",
            "modelV2",
            "carrotMan",
            "livePose",
            "radarState",
        ],
        Default::default(),
    )
    .unwrap();
    let packets = [
        packet(now, |e| {
            let mut plan = e.init_longitudinal_plan();
            plan.set_traffic_state(red);
            plan.set_x_state(x);
        }),
        packet(now, |e| {
            let mut cc = e.init_car_control();
            cc.set_enabled(true);
            cc.set_long_active(true);
        }),
        packet(now, |e| {
            let mut m = e.init_model_v2();
            m.reborrow().init_action().set_parallax_session(session);
            let frame = (now * 100.) as u32;
            m.set_frame_id(frame);
            live_link(m.reborrow().init_jetlink(), frame, 7);
            m.reborrow()
                .init_meta()
                .set_lane_change_state(LaneChangeState::Off);
            let mut v = m.init_velocity();
            v.set_t(&[0., 3., 5.][..]).unwrap();
            v.set_x(&[0., 0., 0.][..]).unwrap();
        }),
        packet(now, |e| {
            e.init_radar_state().init_lead_one().set_status(false)
        }),
    ];
    sm.update(now, &packets).unwrap();
    sm
}

fn live_link(
    mut link: openpilot_cereal::log_capnp::jetlink_frame_status::Builder<'_>,
    frame: u32,
    connection: u64,
) {
    use openpilot_cereal::log_capnp::jetlink_frame_status::{Grid8Profile, Source};
    link.set_source(Source::Jetlink);
    link.set_phase("ACTIVE");
    link.set_generation("test");
    link.set_validated(true);
    link.set_execution_ms(31.);
    link.set_frame_id(frame);
    if connection != 0 {
        link.set_grid8_profile(Grid8Profile::Parallax420);
        link.set_grid8_connection(connection);
    }
}

#[test]
fn px420_requires_a_current_matching_receipt_and_never_inherits_a_selection() {
    use openpilot_cereal::log_capnp::jetlink_frame_status::{Grid8Profile, Source};
    let frame = |now, id, connection, fault| {
        let mut sm = scene(now - 0.01, 0, 1, true);
        sm.update(
            now,
            &[packet(now, |e| {
                let mut m = e.init_model_v2();
                m.set_frame_id(id);
                m.reborrow().init_action().set_parallax_session(fault != 1);
                let mut link = m.init_jetlink();
                live_link(link.reborrow(), id, connection);
                match fault {
                    2 => link.set_source(Source::Native),
                    3 => link.set_generation(""),
                    4 => link.set_frame_id(id + 1),
                    5 => link.set_validated(false),
                    6 => link.set_loss_latched(true),
                    7 => link.set_native_standby(true),
                    8 => link.set_grid8_connection(0),
                    9 => link.set_grid8_profile(Grid8Profile::None),
                    10 => link.set_phase("READY"),
                    11 => link.set_execution_ms(50.),
                    12 => link.set_execution_ms(f32::NAN),
                    13 => link.set_grid8_profile(Grid8Profile::SpringbockNooV8Px420),
                    14 => link.set_execution_ms(0.),
                    15 => link.set_execution_ms(-1.),
                    16 => {
                        link.set_grid8_connection(0);
                        link.set_grid8_profile(Grid8Profile::None);
                    }
                    17 => link.set_grid8_profile(Grid8Profile::Parallax407),
                    18 => link.set_grid8_profile(Grid8Profile::SpringbockNooV8),
                    _ => {}
                }
            })],
        )
        .unwrap();
        sm
    };
    for mode in 1..=3 {
        let mut s = Selection::default();
        assert!(!s.configure(0, &frame(9., 1, 3, 13), 9., 1));
        assert_eq!((s.mode, s.connection(), s.state()), (0, 3, 0));
        assert!(!s.manual() && !s.automatic());
        let mut s = Selection::default();
        for fault in (1..=12).chain(14..=18) {
            s.configure(mode, &frame(10., 7, 1, fault), 10., 1);
            assert_eq!((s.mode, s.connection()), (0, 0));
        }
        let sm = frame(10., 7, 1, 0);
        assert!(s.configure(mode, &sm, 10., 1));
        assert_eq!(
            (s.manual(), s.state(), s.connection()),
            (mode != 3, if mode == 3 { 2 } else { 0 }, 1)
        );
        assert!(!s.configure(mode, &sm, 10.01, 1));
        let old = frame(10.05, 6, 1, 0);
        assert!(s.configure(mode, &old, 10.05, 1));
        assert_eq!(s.mode, 0);
        assert!(!s.configure(mode, &old, 10.06, 1));
        assert!(!s.configure(mode, &sm, 10.07, 1));
        assert_eq!((s.connection(), s.profile()), (0, 0));
        assert!(s.configure(mode, &frame(10.08, 8, 1, 0), 10.08, 1));
        assert_eq!(s.profile(), Grid8Profile::Parallax420 as u8);
        let conflict = frame(10.09, 9, 1, 13);
        assert!(s.configure(mode, &conflict, 10.09, 1));
        assert!(!s.configure(mode, &conflict, 10.10, 1));
        assert!(!s.configure(mode, &frame(10.11, 10, 1, 0), 10.11, 1));
        assert_eq!(s.mode, 0);
        assert!(s.configure(mode, &frame(10.12, 1, 2, 13), 10.12, 1));
        assert_eq!(s.profile(), Grid8Profile::SpringbockNooV8Px420 as u8);
        assert_eq!(s.connection(), 2);
        assert!(s.configure(mode, &frame(10.14, 11, 1, 0), 10.14, 1));
        assert!(!s.configure(mode, &frame(10.15, 12, 1, 0), 10.15, 1));
        assert!(!s.configure(mode, &sm, 10.16, 1));
        assert_eq!(s.mode, 0);
        assert!(s.configure(mode, &scene(11., 0, 1, true), 11., 1));
        assert_eq!(
            (s.state(), s.connection()),
            (if mode == 3 { 2 } else { 0 }, 7)
        );
    }
}

#[test]
fn px420_uses_live_curve_and_section_inputs_and_drops_on_can_loss_or_reconnect() {
    let mut msg = Builder::new_default();
    let mut car = msg.init_root::<car_state::Builder>();
    car.set_can_valid(true);
    car.set_gear_shifter(GearShifter::Drive);
    car.set_v_ego(15.);
    let mut cruise = CruiseState::new(0, 0, false, false);
    cruise._lfa_button_mode = 2;
    let mut s = Selection::default();
    for i in 0..=18 {
        let now = 10. + f64::from(i) * 0.05;
        let mut sm = scene(now - 0.01, i32::from(i >= 11), 3, true);
        sm.update(
            now,
            &[
                packet(now, |e| {
                    let mut m = e.init_model_v2();
                    m.set_frame_id(i);
                    live_link(m.reborrow().init_jetlink(), i, if i >= 17 { 8 } else { 7 });
                    m.reborrow().init_action().set_parallax_session(true);
                    m.reborrow()
                        .init_meta()
                        .set_lane_change_state(LaneChangeState::Off);
                    let mut v = m.init_velocity();
                    let mut t = v.reborrow().init_t(4);
                    for j in 0..4 {
                        t.set(j, 2. * j as f32);
                    }
                    let mut x = v.init_x(4);
                    for (j, value) in [15., 14., 13., 11.].into_iter().enumerate() {
                        x.set(j as u32, value);
                    }
                }),
                packet(now, |e| {
                    e.init_radar_state().init_lead_one().set_status(false);
                }),
                packet(now, |e| e.init_carrot_man().set_v_turn_speed(-50)),
            ],
        )
        .unwrap();
        s.configure(3, &sm, now, 1);
        if i == 0 {
            s.toggle_pause();
        }
        car.set_can_timeout(i == 16);
        s.update(&cruise, car.reborrow_as_reader(), &sm, now);
        assert_eq!(
            s.state(),
            match i {
                10 => 4,
                15 => 1,
                17.. => 2,
                _ => 6,
            },
            "tick {i}"
        );
    }
}

fn press(c: &mut super::super::CruiseCarrot, kind: Type, enabled: bool) -> f64 {
    button_edges(c, kind, enabled, &[true, false])
}

fn button_edges(
    c: &mut super::super::CruiseCarrot,
    kind: Type,
    enabled: bool,
    pressed: &[bool],
) -> f64 {
    use super::super::{Number, SpeedInputs};
    let mut msg = Builder::new_default();
    let mut cs = msg.init_root::<car_state::Builder>();
    cs.set_can_valid(true);
    cs.set_gear_shifter(GearShifter::Drive);
    cs.reborrow().init_cruise_state().set_available(true);
    let mut edges = cs.reborrow().init_button_events(pressed.len() as u32);
    for (i, &down) in pressed.iter().enumerate() {
        let mut b = edges.reborrow().get(i as u32);
        b.set_type(kind);
        b.set_pressed(down);
    }
    c.update_buttons(
        cs.into_reader(),
        enabled,
        Number::int(80.),
        1.,
        SpeedInputs::default(),
        None,
    )
    .unwrap()
    .0
    .value
}

#[test]
fn manual_fallback_requires_current_positive_control_and_plan_without_stop_or_fcw() {
    use super::super::pedals::tests::cruise;
    use crate::core::{CarrotDecel::*, StateTail};
    use openpilot_cereal::car_capnp::car_control::h_u_d_control::VisualAlert;

    for (target, pid, stop, fcw, hud_fcw, expected) in [
        (0.4, 0.3, false, false, false, PositiveOnly),
        (-3., 0.3, false, false, false, PreserveBraking),
        (0.4, -3., false, false, false, PreserveBraking),
        (0.4, 0.3, true, false, false, PreserveBraking),
        (0.4, 0.3, false, true, false, PreserveBraking),
        (0.4, 0.3, false, false, true, PreserveBraking),
        (f32::NAN, 0.3, false, false, false, PreserveBraking),
    ] {
        let mut sm = scene(10., 0, 1, true);
        let now = 10.05;
        sm.update(
            now,
            &[
                packet(now, |e| {
                    let mut plan = e.init_longitudinal_plan();
                    plan.set_a_target(target);
                    plan.set_should_stop(stop);
                    plan.set_fcw(fcw);
                }),
                packet(now, |e| {
                    let mut cc = e.init_car_control();
                    cc.set_enabled(true);
                    cc.set_long_active(true);
                    if hud_fcw {
                        cc.reborrow()
                            .init_hud_control()
                            .set_visual_alert(VisualAlert::Fcw);
                    }
                    let mut a = cc.init_actuators();
                    a.set_a_target(0.4);
                    a.set_accel(pid);
                }),
            ],
        )
        .unwrap();
        let mut c = cruise();
        c.s.carrot_cruise_active = true;
        for mode in [0, 1, 2, 3] {
            c.parallax.configure(mode, &sm, now, 1);
            let manual = matches!(mode, 1 | 2);
            assert_eq!(
                c.carrot_decel(&sm, now),
                if manual { expected } else { Standard }
            );
            assert_eq!(
                c.carrot_decel(&sm, now + 0.2),
                if manual { PreserveBraking } else { Standard }
            );
        }
        c.parallax.configure(2, &scene(11., 0, 1, false), 11., 1);
        assert_eq!(c.carrot_decel(&sm, now), Standard);
    }
}

#[test]
fn manual_parallax_toggles_without_engaging_and_keeps_speed_adjustments() {
    use super::super::{pedals::tests::cruise, Number};
    for mode in [1, 2] {
        let mut c = cruise();
        c.s._lfa_button_mode = 2;
        c.s.v_ego_kph_set = 85.;
        assert!(c.parallax.configure(mode, &scene(10., 1, 3, true), 10., 1));
        assert_eq!(press(&mut c, Type::LfaButton, false), 80.);
        assert!(c.s.carrot_cruise_active);
        assert!(!c.s._lat_enabled);
        assert_eq!(c.s._activate_cruise, 0);
        assert_eq!(press(&mut c, Type::AccelCruise, false), 80.);
        assert!(!c.s.carrot_cruise_active);
        assert_eq!(c.s._activate_cruise, 0);
        press(&mut c, Type::LfaButton, true);
        for (button, speed) in [
            (Type::AccelCruise, 90.),
            (Type::DecelCruise, 70.),
            (Type::SetCruise, 85.),
            (Type::ResumeCruise, 95.),
        ] {
            c.s._v_cruise_kph_at_brake = Number::int(95.);
            assert_eq!(press(&mut c, button, true), speed);
            assert!(c.s.carrot_cruise_active);
            assert_eq!(c.parallax.state(), 0);
            assert_eq!(c.s._activate_cruise, 0);
        }
        press(&mut c, Type::LfaButton, true);
        assert!(!c.s.carrot_cruise_active);
        assert!(c.parallax.configure(mode, &scene(11., 0, 1, false), 11., 1));
        for _ in 0..2 {
            press(&mut c, Type::LfaButton, true);
            assert!(c.s.carrot_cruise_active);
        }
    }
}

#[test]
fn lfa_release_cannot_cross_session_loss_mode_change_or_reconnect() {
    use super::super::pedals::tests::cruise;
    for (before, after, valid) in [(3, 3, false), (3, 1, true), (1, 3, true), (3, 3, true)] {
        let mut c = cruise();
        c.s._lfa_button_mode = 2;
        c.configure_parallax(before, &scene(10., 0, 1, true), 10., 1);
        button_edges(&mut c, Type::LfaButton, true, &[true]);
        assert!(c.s.button_cnt > 0);
        let mut next = scene(10.04, 0, 1, valid);
        if before == after && valid {
            next.update(
                10.05,
                &[packet(10.05, |e| {
                    let mut m = e.init_model_v2();
                    m.set_frame_id(1);
                    live_link(m.reborrow().init_jetlink(), 1, 8);
                    m.init_action().set_parallax_session(true);
                })],
            )
            .unwrap();
        }
        c.configure_parallax(after, &next, 10.05, 1);
        assert_eq!(c.s.button_cnt, 0);
        button_edges(&mut c, Type::LfaButton, true, &[false]);
        assert!(!c.s.carrot_cruise_active);
        assert!(c.parallax.px.as_ref().is_none_or(|px| !px.short_lfa));
    }
}

#[test]
fn verified_short_lfa_can_toggle_ready_with_cruise_off_and_no_observation() {
    use super::super::pedals::tests::cruise;
    let mut c = cruise();
    c.s._lfa_button_mode = 2;
    let mut message = Builder::new_default();
    let mut car = message.init_root::<car_state::Builder>();
    car.set_can_valid(true);
    car.set_gear_shifter(GearShifter::Drive);
    for (now, expected) in [(10., 6), (10.05, 2)] {
        let mut sm = scene(now - 0.01, 0, 1, true);
        sm.update(
            now,
            &[packet(now, |e| {
                e.init_car_control();
            })],
        )
        .unwrap();
        c.configure_parallax(3, &sm, now, 1);
        press(&mut c, Type::LfaButton, false);
        c.parallax.update(&c.s, car.reborrow_as_reader(), &sm, now);
        assert_eq!(c.parallax.state(), expected);
        assert!(!c.s.carrot_cruise_active);
        assert_eq!(c.s._activate_cruise, 0);
    }
}

#[test]
fn lfa_only_pauses_the_verified_session_and_minus_keeps_its_speed_step() {
    use super::super::pedals::tests::cruise;
    let mut c = cruise();
    c.s._lfa_button_mode = 2;
    c.s.v_ego_kph_set = 85.;
    c.parallax.configure(3, &scene(10., 0, 1, false), 10., 1);
    press(&mut c, Type::LfaButton, true);
    assert!(c.s.carrot_cruise_active);
    assert_eq!(c.parallax.state(), 0);
    c.parallax.configure(3, &scene(10., 0, 1, true), 10., 1);
    let mut message = Builder::new_default();
    let mut car = message.init_root::<car_state::Builder>();
    car.set_can_valid(true);
    car.set_gear_shifter(GearShifter::Drive);
    for (now, expected) in [(10., 6), (10.05, 2)] {
        let sm = scene(now, 0, 1, true);
        c.parallax.configure(3, &sm, now, 1);
        press(&mut c, Type::LfaButton, true);
        c.parallax.update(&c.s, car.reborrow_as_reader(), &sm, now);
        assert_eq!(c.parallax.state(), expected);
        assert!(!c.s.carrot_cruise_active);
        assert_eq!(c.s._activate_cruise, 0);
    }
    assert_eq!(press(&mut c, Type::DecelCruise, true), 70.);
    assert!(!c.s.carrot_cruise_active);
}

#[test]
fn red_stop_needs_matching_plan_live_cruise_and_verified_session() {
    let mut msg = Builder::new_default();
    let mut cs = msg.init_root::<car_state::Builder>();
    cs.set_can_valid(true);
    cs.set_gear_shifter(GearShifter::Drive);
    let mut cruise = CruiseState::new(0, 0, false, false);
    cruise._lfa_button_mode = 2;
    let mut auto = Selection::default();
    let tick = |auto: &mut Selection,
                configured,
                session,
                red,
                x,
                car: &car_state::Builder<'_>,
                cruise: &CruiseState| {
        *auto = Selection::default();
        for i in 0..=5 {
            let now = 10. + i as f64 * 0.05;
            let sm = scene(now, red, x, session);
            auto.configure(if configured { 3 } else { 0 }, &sm, now, 1);
            if i == 0 && auto.automatic() {
                auto.toggle_pause();
            }
            auto.update(cruise, car.reborrow_as_reader(), &sm, now);
        }
        auto.state()
    };
    for (configured, session, red, x, expected) in [
        (false, true, 1, 3, 0),
        (true, false, 1, 3, 0),
        (true, true, 2, 3, 6),
        (true, true, 1, 1, 6),
        (true, true, 0, 5, 6),
        (true, true, 1, 3, 1),
        (true, true, 1, 5, 1),
    ] {
        assert_eq!(
            tick(&mut auto, configured, session, red, x, &cs, &cruise),
            expected
        );
    }
    let sm = scene(10.3, 2, 5, true);
    auto.configure(3, &sm, 10.3, 1);
    auto.update(&cruise, cs.reborrow_as_reader(), &sm, 10.3);
    assert_eq!(auto.state(), 6);
    auto.toggle_pause();
    auto.update(&cruise, cs.reborrow_as_reader(), &sm, 10.3);
    assert_eq!(auto.state(), 2);
    assert_eq!(tick(&mut auto, false, true, 1, 3, &cs, &cruise), 0);
    assert_eq!(tick(&mut auto, true, true, 1, 3, &cs, &cruise), 1);
    let stale = scene(10.15, 1, 3, true);
    auto.configure(3, &stale, 10.3, 1);
    auto.update(&cruise, cs.reborrow_as_reader(), &stale, 10.3);
    assert_eq!(auto.state(), 0);
    for veto in 0..10 {
        assert_eq!(tick(&mut auto, true, true, 1, 3, &cs, &cruise), 1);
        let mut tmp = Builder::new_default();
        tmp.set_root(cs.reborrow_as_reader()).unwrap();
        let mut car = tmp.get_root::<car_state::Builder>().unwrap();
        match veto {
            0 => car.set_gas_pressed(true),
            1 => car.set_brake_pressed(true),
            2 => car.set_steering_pressed(true),
            3 => car.set_parking_brake(true),
            4 => car.set_brake_hold_active(true),
            5 => car.set_can_valid(false),
            6 => car.set_gear_shifter(GearShifter::Park),
            7 => car.init_button_events(1).get(0).set_type(Type::Cancel),
            8 => cruise._soft_hold_active = 1,
            _ => cruise._cruise_cancel_state = true,
        }
        let sm = scene(10.3, 1, 3, true);
        auto.configure(3, &sm, 10.3, 1);
        auto.update(&cruise, tmp.get_root_as_reader().unwrap(), &sm, 10.3);
        assert_eq!(auto.state(), 6);
        cruise._soft_hold_active = 0;
        cruise._cruise_cancel_state = false;
    }
}

#[test]
fn speed_only_off_route_prepare_and_canceled_prompts_are_never_turn_entries() {
    let mut sm = scene(10., 0, 1, true);
    for (active, atc, rejection, expected) in [
        (true, "turn left", "", true),
        (true, "none", "", true),
        (false, "turn left", "", false),
        (true, "turn left prepare", "", false),
        (true, "turn left canceled", "", false),
        (true, "turn right", "", false),
        (true, "fork left", "", false),
        (true, "turn left", "off_route", false),
    ] {
        sm.update(
            10.,
            &[packet(10., |e| {
                let mut nav = e.init_carrot_man();
                nav.set_vehicle_navi_active(true);
                nav.set_external_route_active(active);
                nav.set_navi_control_allowed(true);
                nav.set_navi_owner("naver_v1");
                nav.set_navi_session_id("route");
                nav.set_navi_lifecycle("guiding");
                nav.set_atc_type(atc);
                nav.set_x_turn_info(1);
                nav.set_x_dist_to_turn(8);
                nav.set_navi_safety_rejection(rejection);
            })],
        )
        .unwrap();
        assert_eq!(guidance(&sm, 10.).is_some_and(|nav| nav.eligible), expected);
        assert!(guidance(&sm, 10.3).is_none());
    }
}

#[test]
fn route_identity_follows_the_guiding_owner_and_session_only() {
    let mut sm = scene(10., 0, 1, true);
    let mut route = |owner: &str, session: &str, lifecycle: &str, sequence| {
        sm.update(
            10.,
            &[packet(10., |e| {
                let mut nav = e.init_carrot_man();
                nav.set_external_route_active(true);
                nav.set_navi_control_allowed(true);
                nav.set_navi_owner(owner);
                nav.set_navi_session_id(session);
                nav.set_navi_lifecycle(lifecycle);
                nav.set_navi_sequence(sequence);
                nav.set_atc_type("turn left");
                nav.set_x_turn_info(1);
                nav.set_x_dist_to_turn(8);
            })],
        )
        .unwrap();
        guidance(&sm, 10.).map(|nav| nav.session)
    };
    let original = route("naver_v1", "a", "guiding", 1);
    assert!(original.is_some());
    assert_eq!(original, route("naver_v1", "a", "guiding", 2));
    assert_ne!(original, route("naver_v1", "b", "guiding", 2));
    assert_ne!(original, route("tmap", "a", "guiding", 2));
    assert_eq!(None, route("", "a", "guiding", 2));
    assert_eq!(None, route("tmap", "", "guiding", 2));
    assert_eq!(None, route("naver_v1", "a", "idle", 2));
}
