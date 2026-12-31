use super::*;
use crate::brands::hyundai::wire::values;

// TUCSON_CURVE_RLOGS is a colon-separated list of ordered rlog.zst paths
// (December 16, segments 15-17). Use the recorded stock outputs as baseline.
#[test]
#[ignore = "requires local NX4 rlogs"]
fn replay_tucson_curve_2023() -> Result<(), Box<dyn std::error::Error>> {
    use openpilot_cereal::log_capnp::event;
    use std::{env, fs::File, io::BufReader, path::Path};
    let dbc = Dbc::load(
        &Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../opendbc_repo/opendbc/dbc/hyundai_canfd_generated.dbc"),
    )?;
    let mut tracker = Tracker::default();
    let mut packets = Vec::new();
    let mut bytes = Vec::new();
    let mut hits = Vec::new();
    for path in env::split_paths(&env::var_os("TUCSON_CURVE_RLOGS").expect("supply ordered rlogs"))
    {
        let mut input = BufReader::new(zstd::stream::read::Decoder::new(File::open(path)?)?);
        while ccnc_map::input::framing::next(&mut input, &mut bytes)? {
            let message = capnp::serialize::read_message_from_flat_slice(
                &mut bytes.as_slice(),
                Default::default(),
            )?;
            let e = message.get_root::<event::Reader<'_>>()?;
            let now = e.get_log_mono_time();
            match e.which() {
                Ok(event::Can(Ok(can))) if e.get_valid() => {
                    let mut frames = Vec::new();
                    for f in can {
                        if f.get_src() == 0
                            && matches!(
                                f.get_address(),
                                0x4A3 | 0x4B4 | 0x4B9 | 0x4BA | 0x4B7 | 0x4BF | 0x4DC | 0x4B0
                            )
                        {
                            frames.push(openpilot_can::Frame {
                                address: f.get_address(),
                                bus: 0,
                                data: f.get_dat()?.into(),
                            });
                        }
                    }
                    if !frames.is_empty() {
                        packets.push(Packet {
                            mono_time: now,
                            frames,
                        });
                    }
                }
                Ok(event::CarState(Ok(c))) => {
                    let mut copy = capnp::message::Builder::new_default();
                    copy.set_root(c)?;
                    let mut car = copy.get_root::<car_state::Builder>()?;
                    // A CAN event can be logged before a carState that used
                    // an earlier packet. Keep future samples for their tick.
                    let radar = c.get_radar_input()?;
                    let at = radar.get_receive_mono_time();
                    let count =
                        packets.partition_point(|p| p.mono_time <= radar.get_last_can_mono_time());
                    tracker.update(
                        &packets[..count],
                        0,
                        &dbc,
                        at,
                        CurveConfig {
                            speed_factor: 0.9,
                            lower_limit: 40.,
                            decel_rate: 1.7,
                            ..CurveConfig::default()
                        },
                        car.reborrow(),
                    );
                    packets.drain(..count);
                    let result = car.reborrow_as_reader();
                    if result.get_vehicle_navi_curve_route_active()
                        && !c.get_vehicle_navi_curve_route_active()
                    {
                        assert_eq!(c.get_vehicle_navi_curve_route_state(), 3);
                        assert!(!result.get_vehicle_navi_curve_is_ramp());
                        let distance = result.get_vehicle_navi_curve_distance();
                        let curvature = result.get_vehicle_navi_curve_curvature();
                        hits.push((now, distance, curvature));
                    }
                }
                _ => {}
            }
        }
    }
    eprintln!(
        "added={} first={:?} last={:?}",
        hits.len(),
        hits.first(),
        hits.last()
    );
    assert!(hits
        .iter()
        .any(|&(ns, d, k)| (1049 * SECOND..1054 * SECOND).contains(&ns)
            && d > 40.
            && (k - 1. / 92.4).abs() < 1e-6));
    assert!(hits
        .iter()
        .all(|&(ns, _, k)| (1049 * SECOND..1057 * SECOND).contains(&ns) && k > 0.));
    Ok(())
}

fn segment(path: u8, route: u8) -> Values {
    values(&[
        ("BYTE_1", 10.),
        ("BYTE_2", f64::from(path << 5)),
        ("BYTE_3", f64::from((route << 6) | (path >> 3))),
    ])
}

fn curve(offset: f64, code: f64) -> Values {
    values(&[
        ("PROSHORT_PROFILE_TYPE", 1.),
        ("PROSHORT_PATH_INDEX", 8.),
        ("PROSHORT_OFFSET", offset),
        ("PROSHORT_DISTANCE", 85.),
        ("PROSHORT_VALUE_0", code),
    ])
}

fn approach() -> Tracker {
    let mut t = Tracker::default();
    t.consume(0x4B9, &segment(8, 1), SECOND);
    // December 16: 4BA repeats 52 and 81 ms later, after the
    // ordinary route has already expired. Selection returns on approach.
    for dt in [0, 52_000_000, 81_000_000] {
        t.consume(0x4BA, &curve(1824., 532.), 5 * SECOND + dt);
    }
    t.distance = 22.;
    let mut next = curve(1972., 552.);
    next.insert("PROSHORT_DISTANCE".into(), 10.);
    for dt in [0, 78_000_000] {
        t.consume(0x4BA, &next, 6 * SECOND + dt);
    }
    t.consume(0x4B9, &segment(8, 1), 47 * SECOND);
    t.distance = 1600.;
    t.consume(0x4B9, &segment(8, 1), 95 * SECOND);
    t.distance = 1730.;
    t
}

#[test]
fn requires_new_same_path_profile_and_matching_motion() {
    let mut t = approach();
    assert!(t.candidate(104 * SECOND, 5.).is_none());
    let mut wrong = curve(1978., 502.);
    wrong.insert("PROSHORT_PATH_INDEX".into(), 9.);
    t.consume(0x4BA, &wrong, 103 * SECOND);
    t.consume(0x4B7, &curve(1978., 502.), 103 * SECOND);
    assert!(t.candidate(104 * SECOND, 5.).is_none());
    assert!(t.points.iter().all(|p| p.profile.is_none()));
    let mut t = approach();
    t.consume(0x4BA, &curve(1978., 502.), 104 * SECOND);
    assert!(t.candidate(104 * SECOND, -12.).is_none());
    assert!(t.candidate(104 * SECOND, 0.).is_none());
    let (meters, curvature, _) = t.candidate(104 * SECOND, 5.).unwrap();
    assert_eq!(meters, 94.);
    assert!((curvature - 1. / 92.4).abs() < 1e-9);
    assert!(t.candidate(111 * SECOND, 5.).is_none());
    t.distance = 1825.;
    assert!(t.candidate(109 * SECOND, 5.).is_none());
}

#[test]
fn reset_or_change_cannot_resurrect_a_point_on_reselection() {
    for (path, route) in [(9, 1), (8, 0), (8, 2), (8, 3), (0, 1), (63, 1)] {
        let mut t = approach();
        t.consume(0x4B9, &segment(path, route), 99 * SECOND);
        t.consume(0x4B9, &segment(8, 1), 100 * SECOND);
        t.consume(0x4BA, &curve(1978., 502.), 104 * SECOND);
        assert!(t.candidate(104 * SECOND, 5.).is_none());
    }
}

#[test]
fn rejects_singleton_opposite_ambiguous_and_exit_points() {
    for case in 0..8 {
        let mut t = approach();
        match case {
            0 => t.points[0].repeated = false,
            1 => {
                t.consume(0x4BA, &curve(110., 490.), 103 * SECOND);
            }
            2 => {
                t.consume(0x4BA, &curve(94., 546.), 103 * SECOND);
            }
            3 => {
                t.consume(0x4DC, &curve(125., 532.), 103 * SECOND);
            }
            4 => {
                t.points.pop();
            }
            5 => {
                t.points[1].target += 30.;
            }
            6 => {
                t.consume(0x4BA, &curve(210., 490.), 103 * SECOND);
            }
            _ => {
                t.consume(
                    0x4BF,
                    &values(&[("STUB_OFFSET", 50.), ("STUB_BRANCH_TYPE", 73.)]),
                    103 * SECOND,
                );
            }
        }
        t.consume(0x4BA, &curve(1978., 502.), 104 * SECOND);
        assert!(t.candidate(104 * SECOND, 5.).is_none(), "case {case}");
    }
}

#[test]
fn only_fresh_unobstructed_approaches_can_start() {
    let dbc = Dbc::parse("empty", "").unwrap();
    let now = 104 * SECOND;
    for case in 0..13 {
        let mut t = approach();
        t.tick = now;
        t.position = now;
        t.road = now;
        t.consume(0x4BA, &curve(1978., 502.), now);
        let mut msg = capnp::message::Builder::new_default();
        let mut car = msg.init_root::<car_state::Builder>();
        car.set_gear_shifter(GearShifter::Drive);
        car.set_can_valid(true);
        car.set_vehicle_navi_curve_route_state(3);
        car.set_vehicle_navi_curve_road_allowed(true);
        car.set_v_ego(15.);
        car.set_steering_angle_deg(5.);
        match case {
            0 => {}
            1 => car.set_right_blinker(true),
            2 => car.set_left_blinker(true),
            3 => car.set_vehicle_navi_frw_info(2),
            4 => car.set_vehicle_navi_junction_type(1),
            5 => car.set_vehicle_navi_curve_is_ramp(true),
            6 => car.set_gear_shifter(GearShifter::Reverse),
            7 => car.set_can_valid(false),
            8 => t.position -= SECOND + 1,
            9 => t.road -= SECOND + 1,
            10 => t.distance = 1790.,
            11 => car.set_v_ego(30.),
            _ => t.tick += 1,
        }
        t.update(&[], 0, &dbc, now, CurveConfig::default(), car.reborrow());
        let result = car.reborrow_as_reader();
        assert_eq!(
            result.get_vehicle_navi_curve_route_active(),
            case == 0,
            "case {case}"
        );
        assert_eq!(result.get_vehicle_navi_curve_speed() > 0., case == 0);
        assert_eq!(result.get_vehicle_navi_curve_is_ramp(), case == 5);
        assert_eq!(result.get_vehicle_navi_junction_type(), u8::from(case == 4));
    }
}

#[test]
fn selection_gap_and_unanchored_bursts_cannot_seed_a_new_trip() {
    let mut t = approach();
    t.consume(0x4B9, &segment(8, 1), 156 * SECOND);
    assert!(t.points.is_empty());
    t.consume(0x4B9, &segment(8, 2), 157 * SECOND);
    t.consume(0x4BA, &curve(1824., 532.), 158 * SECOND);
    t.consume(0x4BA, &curve(1824., 532.), 158 * SECOND + 81_000_000);
    assert!(!t.points[0].repeated);
    t.consume(0x4B9, &segment(8, 1), 159 * SECOND);
    assert!(t.points.is_empty());
}

fn highway_exit() -> (RampLink, CurveState) {
    let mut state = CurveState::default();
    state.apply_segment(
        &Segment {
            route: 1,
            path: MAIN,
            road: 1,
        },
        SECOND,
    );
    let mut data = curve(315., 487.);
    data.insert("PROSHORT_DISTANCE".into(), 225.);
    state.consume_proshort(&data, SECOND + 1, 0, 0., false);
    state.exit_road = Some(ExitRoad::Approach(state.curves[0]));
    let mut link = RampLink::default();
    assert!(link.select(SECOND, &state, 22., true).is_none());
    assert!(link
        .select(SECOND + SECOND / 2, &state, 22., false)
        .is_none());
    (link, state)
}

fn enter() -> (RampLink, CurveState) {
    let (mut link, mut state) = highway_exit();
    state.exit_road = Some(ExitRoad::Connector {
        limit: 50,
        distance: 0.,
    });
    let (point, remaining) = link.select(2 * SECOND, &state, 22., false).unwrap();
    assert_eq!(remaining, 315.);
    assert!((point.speed - 50.993).abs() < 0.001);
    link.tick = 2 * SECOND;
    (link, state)
}

#[test]
fn connector_needs_a_continuous_approach_and_expires_at_the_first_point() {
    let (_, mut state) = enter();
    let mut cold = RampLink::default();
    assert!(cold.select(2 * SECOND, &state, 22., true).is_none());
    let (mut short, _) = highway_exit();
    assert!(short.select(2 * SECOND - 1, &state, 22., false).is_none());
    assert!(short.select(3 * SECOND, &state, 22., true).is_none());
    let (mut gap, _) = highway_exit();
    state.exit_road = None;
    assert!(gap.select(2 * SECOND, &state, 22., false).is_none());
    state.exit_road = Some(ExitRoad::Connector {
        limit: 50,
        distance: 10.,
    });
    assert!(gap.select(3 * SECOND, &state, 22., false).is_none());
    let (mut link, _) = enter();
    assert_eq!(link.select(3 * SECOND, &state, 22., false).unwrap().1, 305.);
    state.exit_road = Some(ExitRoad::Connector {
        limit: 50,
        distance: 315.,
    });
    assert!(link.select(16 * SECOND, &state, 14., false).is_none());
    state.exit_road = Some(ExitRoad::Connector {
        limit: 50,
        distance: 314.,
    });
    assert!(link.select(16 * SECOND + 1, &state, 14., false).is_none());
    let (mut timeout, _) = enter();
    assert!(timeout
        .select(22 * SECOND + 1, &state, 14., false)
        .is_none());
    let (mut limit, _) = enter();
    state.exit_road = Some(ExitRoad::Connector {
        limit: 60,
        distance: 15.,
    });
    assert!(limit.select(3 * SECOND, &state, 20., false).is_none());
}

fn route_tick(link: &mut RampLink, state: &mut CurveState, at: u64, route: u8, path: u8) {
    state.apply_segment(
        &Segment {
            route,
            path,
            road: 1,
        },
        at,
    );
    state.exit_road = Some(ExitRoad::Connector {
        limit: 50,
        distance: 20.,
    });
    assert!(link.select(at, state, 22., false).is_none());
}

fn recalc() -> (RampLink, CurveState) {
    let (mut link, mut state) = enter();
    route_tick(&mut link, &mut state, 3 * SECOND, 2, 0);
    assert!(state.curves.is_empty() && !state.route_active);
    route_tick(&mut link, &mut state, 3 * SECOND + SECOND / 2, 1, MAIN);
    assert!(state.curves.is_empty() && state.route_active);
    (link, state)
}

#[test]
fn short_recalculation_needs_fresh_matching_geometry_and_cannot_extend_the_deadline() {
    let (mut link, mut state) = recalc();
    let mut data = curve(100., 487.);
    data.insert("PROSHORT_DISTANCE".into(), 220.);
    state.exit_road = Some(ExitRoad::Connector {
        limit: 50,
        distance: 191.,
    });
    state.consume_proshort(&data, 2 * SECOND, state.route_reset_timestamp, 191., false);
    assert!(link.select(10 * SECOND, &state, 17., false).is_none());
    state.consume_proshort(&data, 11 * SECOND, state.route_reset_timestamp, 191., false);
    let (p, d) = link.select(11 * SECOND, &state, 17., false).unwrap();
    assert_eq!((p.span, d), (440., 100.));
    assert!(link.select(22 * SECOND + 1, &state, 17., false).is_none());
}

#[test]
fn wrong_path_slow_recalculation_or_new_geometry_cannot_reuse_an_exit() {
    for (route, path, delay) in [(3, MAIN, 1), (0, MAIN, 1), (1, 9, 1), (1, MAIN, SECOND + 1)] {
        let (mut link, mut state) = enter();
        route_tick(&mut link, &mut state, 3 * SECOND, 2, 0);
        route_tick(&mut link, &mut state, 3 * SECOND + delay, route, path);
        assert!(link.active.is_none());
    }
    let (mut link, mut state) = recalc();
    route_tick(&mut link, &mut state, 4 * SECOND, 2, 0);
    assert!(link.active.is_none());
    for (offset, code, span, speed) in [
        (100., 535., 440., 17.),
        (100., 488., 440., 17.),
        (100., 487., 300., 17.),
        (130., 487., 440., 17.),
        (100., 487., 440., 30.),
    ] {
        let (mut link, mut state) = recalc();
        let mut data = curve(offset, code);
        data.insert("PROSHORT_DISTANCE".into(), span / 2.);
        state.consume_proshort(&data, 10 * SECOND, state.route_reset_timestamp, 191., false);
        state.exit_road = Some(ExitRoad::Connector {
            limit: 50,
            distance: 191.,
        });
        assert!(link.select(10 * SECOND, &state, speed, false).is_none());
        assert!(link.active.is_none());
    }
}

#[test]
fn driver_override_invalid_data_or_disengagement_retires_the_connector() {
    for fault in 0..=15 {
        let (mut link, state) = enter();
        let mut msg = capnp::message::Builder::new_default();
        let mut car = msg.init_root::<car_state::Builder>();
        car.set_can_valid(true);
        car.set_v_ego(22.);
        car.set_gear_shifter(GearShifter::Drive);
        match fault {
            0 => car.set_gas_pressed(true),
            1 => car.set_brake_pressed(true),
            2 => car.set_steering_pressed(true),
            3 => car
                .reborrow()
                .init_button_events(1)
                .get(0)
                .set_type(car_state::button_event::Type::DecelCruise),
            4 => car.set_cruise_cancel_state(true),
            5 => car.set_standstill(true),
            6 => car.set_v_ego(2.99),
            7 => car.set_v_ego(f32::NAN),
            8 => car.set_gear_shifter(GearShifter::Park),
            9 => car.set_can_valid(false),
            10 => car.set_can_timeout(true),
            11 => car.set_left_blinker(true),
            12 => car.set_steer_fault_temporary(true),
            13 => car.set_steer_fault_permanent(true),
            _ => (),
        }
        let now = 2 * SECOND + if fault == 15 { SECOND } else { 10_000_000 };
        link.update(&[], 0, now, &state, fault != 14, car.reborrow());
        assert!(!car.reborrow_as_reader().get_vehicle_navi_connector_curve());
        assert!(
            link.select(now + 1, &state, 22., true).is_none(),
            "fault {fault}"
        );
    }
}

#[test]
fn connector_publication_cannot_feed_the_independent_main_road_recheck() {
    let (mut link, state) = enter();
    let mut msg = capnp::message::Builder::new_default();
    let mut car = msg.init_root::<car_state::Builder>();
    car.set_can_valid(true);
    car.set_v_ego(22.);
    car.set_gear_shifter(GearShifter::Drive);
    link.update(&[], 0, 2 * SECOND + 1, &state, true, car.reborrow());
    let out = car.reborrow_as_reader();
    assert!(!out.get_vehicle_navi_curve_road_allowed());
    assert!(out.get_vehicle_navi_connector_curve());
    assert_eq!(out.get_vehicle_navi_curve_distance(), 315.);
    assert_eq!(out.get_vehicle_navi_frw_info(), 0);
    assert_eq!(out.get_vehicle_navi_junction_type(), 0);
    assert!(!out.get_vehicle_navi_curve_is_ramp());
    assert_eq!(out.get_vehicle_navi_ramp_target_speed(), 0.);
    let mut recheck = Tracker::default();
    assert!(!recheck.consume(0x4A3, &values(&[("LinkClass", 3.)]), 3 * SECOND));
}

#[test]
fn connector_rejects_shifted_approaches_and_ambiguous_reselection() {
    let (mut link, mut state) = highway_exit();
    let mut moved = state.curves[0];
    moved.target += 0.3;
    state.exit_road = Some(ExitRoad::Approach(moved));
    assert!(link.select(2 * SECOND, &state, 22., false).is_none());
    assert!(link.approach.is_none());

    let (mut link, mut state) = recalc();
    for offset in [100., 120.] {
        let mut data = curve(offset, 487.);
        data.insert("PROSHORT_DISTANCE".into(), 220.);
        state.consume_proshort(
            &data,
            9 * SECOND + offset as u64,
            state.route_reset_timestamp,
            191.,
            false,
        );
    }
    state.exit_road = Some(ExitRoad::Connector {
        limit: 50,
        distance: 191.,
    });
    assert_eq!(state.curves.len(), 2);
    assert!(link.select(10 * SECOND, &state, 15., false).is_none());
    assert!(link.active.is_none());
}

#[test]
fn reacquisition_checks_both_speeds_and_does_not_retry() {
    for (ego, cluster, accept) in [
        (15., 16., true),
        (15., 24., false),
        (24., 15., false),
        (15., f32::NAN, false),
    ] {
        let (mut link, mut state) = recalc();
        let mut data = curve(100., 487.);
        data.insert("PROSHORT_DISTANCE".into(), 220.);
        let now = 10 * SECOND;
        state.consume_proshort(&data, now, state.route_reset_timestamp, 191., false);
        state.exit_road = Some(ExitRoad::Connector {
            limit: 50,
            distance: 191.,
        });
        link.tick = now - SECOND / 4;
        let mut msg = capnp::message::Builder::new_default();
        let mut car = msg.init_root::<car_state::Builder>();
        car.set_can_valid(true);
        car.set_gear_shifter(GearShifter::Drive);
        car.set_v_ego(ego);
        car.set_v_ego_cluster(cluster);
        link.update(&[], 0, now, &state, true, car.reborrow());
        assert_eq!(
            car.reborrow_as_reader().get_vehicle_navi_connector_curve(),
            accept
        );
        assert!(!car
            .reborrow_as_reader()
            .get_vehicle_navi_curve_road_allowed());
        assert_eq!(link.select(now + 1, &state, 15., true).is_some(), accept);
    }
}

#[test]
fn coalesced_road_or_segment_updates_are_ambiguous() {
    for address in [0x4A3, 0x4B9] {
        let packet = Packet {
            mono_time: SECOND,
            frames: (0..2)
                .map(|_| openpilot_can::Frame {
                    address,
                    bus: 0,
                    data: vec![0; 8],
                })
                .collect(),
        };
        assert!(!unambiguous(&[packet], 0, SECOND));
    }
}
