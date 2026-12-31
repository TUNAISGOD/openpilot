use super::*;
use crate::onroad::nav_map::{NavMap, Style};
use capnp::{message::Builder, serialize::write_message_to_words};
use openpilot_cereal::{car_capnp::car_state, log_capnp::event};

fn inputs(
    now: f64,
    rate: f32,
    configure_car: impl FnOnce(car_state::Builder<'_>),
    configure_pose: impl FnOnce(event::Builder<'_>),
) -> State {
    let stamp = (now * 1e9).round() as u64;
    let mut car = Builder::new_default();
    let mut root = car.init_root::<event::Builder>();
    root.set_valid(true);
    root.set_log_mono_time(stamp);
    let mut cs = root.init_car_state();
    cs.set_can_valid(true);
    cs.set_gear_shifter(GearShifter::Drive);
    cs.set_v_ego(10.);
    let mut nav = cs.reborrow().init_vehicle_navi_display_route();
    nav.set_display_start_mono_time(1);
    nav.set_display_status(2);
    let mut gps = cs.reborrow().init_vehicle_gps();
    gps.set_available(true);
    gps.set_valid(true);
    gps.set_heading_valid(true);
    gps.set_heading_deg(90.);
    gps.set_latitude(37.);
    gps.set_longitude(127.);
    gps.set_sample_mono_time(stamp);
    configure_car(cs);

    let mut pose = Builder::new_default();
    let mut root = pose.init_root::<event::Builder>();
    root.set_valid(true);
    root.set_log_mono_time(stamp);
    let mut p = root.reborrow().init_live_pose();
    p.set_inputs_o_k(true);
    p.set_sensors_o_k(true);
    p.set_timestamp(stamp - 10_000_000);
    let mut a = p.init_angular_velocity_device();
    a.set_valid(true);
    a.set_z(rate.to_radians());
    configure_pose(root);
    let mut state = State::new(&["carState", "livePose", "carrotMan"], Default::default()).unwrap();
    state
        .update(
            now,
            &[write_message_to_words(&car), write_message_to_words(&pose)],
        )
        .unwrap();
    state
}

fn frame(now: f64, bearing: f64) -> RouteFrame {
    RouteFrame {
        camera: Some([127., 37., bearing]),
        epoch: 1,
        revision: 1,
        observed_at: now,
        valid_until: now + 2.,
        view_meters: 400.,
        status: "active".into(),
        turn: None,
        points: vec![],
    }
}

fn turning() -> (NavMap, f64) {
    let mut map = NavMap::new();
    map.set_style(Some(Style::Map));
    let mut shown = 0.;
    for i in 0..=80 {
        let now = 6. + i as f64 / 20.;
        let state = inputs(now, if i <= 50 { 0. } else { 20. }, |_| {}, |_| {});
        map.frame = Some(frame(now, 90.));
        shown = map.pose(&state, now).unwrap().bearing;
    }
    assert!((shown - 119.5).abs() < 0.001);
    (map, shown)
}

#[test]
fn invalid_live_pose_and_republished_old_measurements_are_rejected() {
    let mut camera = Camera::default();
    assert!(camera.yaw(&inputs(10., 1., |_| {}, |_| {}), 10.).is_some());
    for i in 0..8 {
        let state = inputs(
            10.05,
            20.,
            |_| {},
            |mut event| match i {
                0 => event.set_valid(false),
                6 => event.set_log_mono_time(11_000_000_000),
                7 => event.set_log_mono_time(9_000_000_000),
                _ => {
                    let event::LivePose(Ok(mut pose)) = event.which().unwrap() else {
                        unreachable!()
                    };
                    match i {
                        1 => pose.set_inputs_o_k(false),
                        2 => pose.set_sensors_o_k(false),
                        3 => pose.get_angular_velocity_device().unwrap().set_valid(false),
                        4 => pose.set_timestamp(9_990_000_000),
                        _ => pose.set_timestamp(9_000_000_000),
                    }
                }
            },
        );
        assert_eq!(camera.yaw(&state, 10.05), None, "input {i}");
    }
}

#[test]
fn only_a_current_matching_vehicle_course_can_anchor() {
    let mut camera = Camera::default();
    for i in 0..7 {
        let state = inputs(
            10.,
            0.,
            |car| {
                let mut gps = car.get_vehicle_gps().unwrap();
                match i {
                    0 => gps.set_heading_valid(false),
                    1 => gps.set_available(false),
                    2 => gps.set_valid(false),
                    3 => gps.set_sample_mono_time(8_000_000_000),
                    4 => gps.set_heading_deg(0.),
                    5 => gps.set_repeated_while_moving(true),
                    _ => gps.set_heading_deg(f32::NAN),
                }
            },
            |_| {},
        );
        let car = messages::car_state(&state).unwrap();
        assert_eq!(camera.course(car, 90., 10.), None, "input {i}");
    }
}

#[test]
fn a_repeated_vehicle_fix_keeps_yaw_without_straight_course_correction() {
    let mut camera = Camera::default();
    for i in 0..=100 {
        let t = 10. + i as f64 / 20.;
        let repeated = i > 80;
        let state = inputs(
            t,
            if repeated { 1. } else { 0. },
            |car| {
                let mut gps = car.get_vehicle_gps().unwrap();
                gps.set_repeated_while_moving(repeated);
                if repeated {
                    gps.set_sample_mono_time(14_050_000_000);
                }
            },
            |_| {},
        );
        let shown = camera.pose(&frame(t, 90.), &state, t).unwrap().bearing;
        if i == 100 {
            assert!((shown - 90.975).abs() < 0.001);
            assert_eq!(camera.fix_time, 14_000_000_000);
        }
    }
    let live = inputs(15.05, 0., |_| {}, |_| {});
    assert_eq!(
        camera.course(messages::car_state(&live).unwrap(), 90., 15.05),
        Some(90.)
    );
}

#[test]
fn last_fix_freezes_the_display_and_return_preserves_position_interpolation() {
    let (mut map, shown) = turning();
    let mut held = frame(10.05, 90.);
    held.status = "last_fix".into();
    map.frame = Some(held);
    for i in 1..=12 {
        let t = 10. + i as f64 / 20.;
        let pose = map.pose(&inputs(t, 30., |_| {}, |_| {}), t).unwrap();
        assert_eq!(pose.bearing, shown);
    }
    let state = inputs(10.65, 30., |_| {}, |_| {});
    map.frame = Some(frame(10.65, 180.));
    assert_eq!(map.pose(&state, 10.65).unwrap().bearing, shown);
    map.frame.as_mut().unwrap().camera = Some([127.0002, 37., 180.]);
    assert_eq!(map.pose(&state, 10.70).unwrap().longitude, 127.);
    let middle = map
        .pose(&inputs(10.825, 30., |_| {}, |_| {}), 10.825)
        .unwrap();
    assert!((middle.longitude - 127.0001).abs() < 1e-9);
    assert!((middle.bearing - shown).abs() <= 4.5);
}

fn slow_return(map: &mut NavMap, t: f64, rate: f32) -> f64 {
    let state = inputs(
        t,
        rate,
        |mut car| {
            car.set_v_ego(4.);
            car.get_vehicle_gps().unwrap().set_heading_deg(171.);
        },
        |_| {},
    );
    map.frame = Some(frame(t, 171.));
    map.pose(&state, t).unwrap().bearing
}

#[test]
fn moving_last_fix_expires_the_anchor_and_reacquires_below_correction_speed() {
    // At 15 ticks the outage crosses 0.75 s on the first live draw.
    for ticks in [15, 20, 49] {
        let (mut map, shown) = turning();
        for i in 1..=ticks {
            let t = 10. + i as f64 / 20.;
            let mut held = frame(t, 90.);
            held.status = "last_fix".into();
            if i == 10 {
                held.valid_until = t;
            }
            map.frame = Some(held);
            let state = inputs(
                t,
                30.,
                |mut car| {
                    car.set_v_ego(4.);
                    car.get_vehicle_gps().unwrap().set_valid(false);
                },
                |_| {},
            );
            let bearing = map.pose(&state, t).map(|p| p.bearing);
            assert_eq!(bearing, (i != 10).then_some(shown));
        }
        // 51.5 degrees of the turn were missed. No 5 m/s straight follows.
        let mut previous = shown;
        for i in 1..=60 {
            let t = 10. + (ticks + i) as f64 / 20.;
            let bearing = slow_return(&mut map, t, 0.);
            let step = heading::difference(bearing, previous);
            assert!((0. ..=1.201).contains(&step), "step {step} at {t}");
            previous = bearing;
        }
        assert!((171. - previous).abs() < 4., "still at {previous}");
        let turned = slow_return(&mut map, 10. + (ticks + 61) as f64 / 20., 20.);
        assert!((turned - previous - 0.5).abs() < 1e-5);
    }
}

#[test]
fn last_fix_without_verified_forward_motion_preserves_the_anchor() {
    for case in 0..5 {
        let (mut map, shown) = turning();
        let mut held = frame(10.05, 90.);
        held.status = "last_fix".into();
        map.frame = Some(held);
        for i in 1..=25 {
            let t = 10. + i as f64 / 20.;
            let state = inputs(
                t,
                30.,
                |mut car| match case {
                    0 => car.set_standstill(true),
                    1 => car.set_gear_shifter(GearShifter::Park),
                    2 => car.set_gear_shifter(GearShifter::Reverse),
                    3 => car.set_v_ego(0.1),
                    _ => car.set_can_valid(false),
                },
                |_| {},
            );
            assert_eq!(map.pose(&state, t).unwrap().bearing, shown);
        }
        assert_eq!(slow_return(&mut map, 11.30, 0.), shown);
        assert!((slow_return(&mut map, 11.35, 20.) - shown - 0.5).abs() < 1e-5);
    }
}

#[test]
fn a_short_poll_gap_hides_the_dot_without_seeding_or_integrating_on_return() {
    let (mut map, shown) = turning();
    let mut old = frame(9.05, 90.);
    old.status = "location".into();
    old.valid_until = 10.05;
    map.frame = Some(old);
    let state = inputs(10.05, 30., |_| {}, |_| {});
    assert!(map.pose(&state, 10.05).is_none());
    let mut new = frame(10.10, 90.);
    new.status = "location".into();
    map.frame = Some(new);
    let resumed = map
        .pose(&inputs(10.10, 30., |_| {}, |_| {}), 10.10)
        .unwrap();
    assert_eq!(resumed.bearing, shown);
    // An extended Hold may have an old observation but a live camera.
    map.frame.as_mut().unwrap().observed_at = 7.;
    let moved = map
        .pose(&inputs(10.15, 30., |_| {}, |_| {}), 10.15)
        .unwrap();
    assert!((moved.bearing - shown - 1.5).abs() < 1e-5);
}

#[test]
fn only_an_initial_unheaded_dot_can_seed_the_first_checked_course_directly() {
    for status in ["location", "route_wait", "last_fix", "active"] {
        let mut map = NavMap::new();
        let mut first = frame(9., 0.);
        first.status = status.into();
        map.frame = Some(first);
        let unheaded = inputs(
            9.,
            0.,
            |c| c.get_vehicle_gps().unwrap().set_heading_valid(false),
            |_| {},
        );
        assert_eq!(map.pose(&unheaded, 9.).unwrap().bearing, 0.);
        let next = inputs(
            9.05,
            0.,
            |c| c.get_vehicle_gps().unwrap().set_heading_deg(180.),
            |_| {},
        );
        let mut south = frame(9.05, 180.);
        south.status = "location".into();
        map.frame = Some(south);
        let shown = map.pose(&next, 9.05).unwrap().bearing;
        if matches!(status, "location" | "route_wait") {
            assert_eq!(shown, 180.);
            let mut dot = frame(9.10, 0.);
            dot.status = "location".into();
            map.frame = Some(dot);
            assert_eq!(map.pose(&unheaded, 9.10).unwrap().bearing, 180.);
        } else {
            assert!(heading::difference(shown, 0.).abs() <= 1.201);
        }
    }
}

#[test]
fn stopped_reverse_invalid_car_and_obsolete_route_never_advance_rotation() {
    let (mut map, shown) = turning();
    for i in 1..=8 {
        let t = 10. + i as f64 / 20.;
        let state = inputs(
            t,
            25.,
            |mut car| match i {
                1 => car.set_standstill(true),
                2 => car.set_gear_shifter(GearShifter::Reverse),
                3 => car.set_gear_shifter(GearShifter::Park),
                4 => car.set_can_valid(false),
                5 => car.set_can_timeout(true),
                6 => car.set_v_ego(0.1),
                7 => car
                    .get_vehicle_navi_display_route()
                    .set_display_start_mono_time(2),
                _ => car.get_vehicle_navi_display_route().set_display_status(0),
            },
            |_| {},
        );
        assert_eq!(map.pose(&state, t).unwrap().bearing, shown);
    }
    let stale = inputs(10., 30., |_| {}, |_| {});
    assert_eq!(map.pose(&stale, 10.5).unwrap().bearing, shown);
}

#[test]
fn style_source_epoch_jump_and_hidden_frame_each_start_a_new_camera() {
    for i in 0..6 {
        let (mut map, _) = turning();
        let mut state = inputs(10.05, 25., |_| {}, |_| {});
        let mut next = frame(10.10, 250.);
        match i {
            0 => map.set_style(Some(Style::Satellite)),
            1 => {
                map.frame = None;
                let mut man = Builder::new_default();
                let mut carrot = man.init_root::<event::Builder>().init_carrot_man();
                carrot.set_x_pos_lat(37.);
                carrot.set_x_pos_lon(127.);
                carrot.set_x_pos_angle(30.);
                carrot.set_x_pos_speed(36.);
                state
                    .update(10.05, &[write_message_to_words(&man)])
                    .unwrap();
                let raw = map.pose(&state, 10.05).unwrap();
                assert_eq!(raw.bearing, 30.);
                assert_eq!(map.pose(&state, 10.075), Some(raw.ahead(10.075 - 10.05)));
            }
            2 => next.epoch = 2,
            3 => next.camera = Some([127.01, 37., 250.]),
            _ => {
                let old = map.frame.as_mut().unwrap();
                if i == 4 {
                    old.camera = None;
                } else {
                    old.valid_until = 10.05;
                }
                assert!(map.pose(&state, 10.05).is_none());
            }
        }
        map.frame = Some(next);
        let now = if i == 5 { 10.85 } else { 10.10 };
        assert_eq!(map.pose(&state, now).unwrap().bearing, 250., "boundary {i}");
    }
}
