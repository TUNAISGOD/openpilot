use components::state::SpeedLimit;
use model::{ActiveCarrot, AssistAction, AssistColor, Signal};

use super::Bench;
use crate::Service;
use crate::custom_capnp::carrot_navi_state;

fn navi(bench: &mut Bench, count: i16, turns: &[i16]) {
    bench.send(Service::CarrotNavi, |e| {
        let mut m: carrot_navi_state::Builder = e.init_carrot_navi();
        m.set_connected(true);
        let mut lane = m.init_lane_current();
        lane.reborrow().init_meta().set_present(true);
        lane.set_visible(true);
        lane.set_count(count);
        lane.set_turn_info(turns).unwrap();
        lane.set_available(&[0, 1][..]).unwrap();
    });
}

#[test]
fn lane_guide_expires_and_rejects_bad_counts() {
    let mut bench = Bench::driving();
    navi(&mut bench, 2, &[2, 8]);
    let lanes = bench.next().navigation.lanes.clone().unwrap();
    assert_eq!((lanes.count, lanes.turns.as_slice(), lanes.open.as_slice()), (2, &[2, 8][..], &[0, 1][..]));
    assert!(bench.after(4_900_000_000).navigation.lanes.is_some());
    assert!(bench.after(200_000_000).navigation.lanes.is_none());
    navi(&mut bench, 2, &[2, 8, 8]);
    assert!(bench.next().navigation.lanes.is_none());
}

#[test]
fn navi_source_prefers_the_phone() {
    let mut bench = Bench::driving();
    bench.send(Service::CarrotMan, |e| e.init_carrot_man().set_vehicle_navi_available(true));
    assert_eq!(bench.next().navigation.source, "vNAVI");
    navi(&mut bench, 1, &[]);
    assert_eq!(bench.next().navigation.source, "NAVI");
    // 두 번 더 올 시간이 넘게 끊기면 연결이 끝난 것으로 본다.
    assert_eq!(bench.after(6_000_000_000).navigation.source, "vNAVI");
}

fn sign(bench: &mut Bench) -> Option<SpeedLimit> {
    SpeedLimit::of(&bench.next().navigation.speed_limits)
}

#[test]
fn stock_dashes_replace_carrot_mans_default_or_last_road() {
    let mut bench = Bench::driving();
    let dashes = Some(SpeedLimit { kph: None, camera: false });
    bench.send(Service::CarrotMan, |e| e.init_carrot_man().set_n_road_limit_speed(30));
    assert_eq!(sign(&mut bench), dashes);
    bench.car_state(|mut car| car.set_speed_limit(60.0));
    assert_eq!(sign(&mut bench), Some(SpeedLimit { kph: Some(60), camera: false }));
    bench.send(Service::CarrotMan, |e| e.init_carrot_man().set_n_road_limit_speed(60));
    for speed in [0.0, 255.0, 256.0, -1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        bench.car_state(|mut car| car.set_speed_limit(speed));
        let limits = &bench.next().navigation.speed_limits;
        assert_eq!(limits.road_kph, -1.0);
        assert_eq!(SpeedLimit::of(limits), dashes);
    }
    bench.car_state(|mut car| car.set_speed_limit(60.0));
    assert_eq!(sign(&mut bench), Some(SpeedLimit { kph: Some(60), camera: false }));
}

#[test]
fn stock_sign_requires_a_healthy_car_state_from_this_drive() {
    let mut bench = Bench::new();
    assert_eq!(sign(&mut bench), None);
    bench.car_state(|mut car| car.set_speed_limit(60.0));
    bench.after(1_000_000);
    bench.start();
    assert_eq!(sign(&mut bench), None); // Still fresh, but from before this drive.
    bench.send_marked(Service::CarState, false, |e| e.init_car_state().set_speed_limit(60.0));
    assert_eq!(sign(&mut bench), None);
    for speed in [60.0, 0.0] {
        bench.car_state(|mut car| car.set_speed_limit(speed));
        assert!(sign(&mut bench).is_some());
        assert_eq!(sign(&mut bench), None); // CarState timed out.
    }
}

#[test]
fn external_road_limit_works_with_a_phone_a_route_or_speed_only_waze() {
    let mut bench = Bench::driving();
    let road = Some(SpeedLimit { kph: Some(80), camera: false });
    let dashes = Some(SpeedLimit { kph: None, camera: false });
    bench.send(Service::CarrotMan, |e| e.init_carrot_man().set_n_road_limit_speed(80));
    navi(&mut bench, 1, &[]);
    assert_eq!(sign(&mut bench), road);
    bench.send(Service::CarrotNavi, |e| e.init_carrot_navi().set_connected(false));
    for (remote, route, active) in [("phone", false, 0), ("", true, 0), ("", false, 2)] {
        bench.send(Service::CarrotMan, |e| {
            let mut man = e.init_carrot_man();
            man.set_n_road_limit_speed(80);
            man.set_remote(remote);
            man.set_external_route_active(route);
            man.set_active_carrot(active);
        });
        assert_eq!(sign(&mut bench), road);
    }
    bench.after(1_000_000_000);
    bench.car_state(|mut car| car.set_speed_limit(0.0));
    assert_eq!(sign(&mut bench), dashes);
    for active in [0, 4, 5, 6] {
        bench.car_state(|mut car| car.set_speed_limit(0.0));
        bench.send(Service::CarrotMan, |e| {
            let mut man = e.init_carrot_man();
            man.set_n_road_limit_speed(80);
            man.set_active_carrot(active);
        });
        assert_eq!(sign(&mut bench), dashes);
    }
}

#[test]
fn cameras_still_take_priority_but_speed_bumps_are_not_limits() {
    let mut bench = Bench::driving();
    for (remote, kind, expected) in [
        ("", 1, Some(SpeedLimit { kph: Some(50), camera: true })),
        ("phone", 1, Some(SpeedLimit { kph: Some(50), camera: true })),
        ("phone", 22, Some(SpeedLimit { kph: Some(80), camera: false })),
        ("", 22, Some(SpeedLimit { kph: None, camera: false })),
    ] {
        bench.car_state(|mut car| car.set_speed_limit(0.0));
        bench.send(Service::CarrotMan, |e| {
            let mut man = e.init_carrot_man();
            man.set_remote(remote);
            man.set_n_road_limit_speed(80);
            man.set_x_spd_type(kind);
            man.set_x_spd_limit(50);
        });
        assert_eq!(sign(&mut bench), expected);
    }
}

#[test]
fn developer_text_after_the_road_name_is_not_shown() {
    let mut bench = Bench::driving();
    for (sent, shown) in [
        ("강남대로 route=54.3", "강남대로"),
        ("Main St 60,turn,slight left route=54.3", "Main St"),
        ("60,turn,left", ""),
        ("3.1만세로 1,2길", "3.1만세로 1,2길"),
    ] {
        bench.send(Service::CarrotMan, |e| e.init_carrot_man().set_sz_pos_road_name(sent));
        assert_eq!(bench.next().navigation.road_name, shown);
    }
}

#[test]
fn turn_guide_needs_a_turn_or_a_goal() {
    let mut bench = Bench::driving();
    bench.send(Service::CarrotMan, |e| {
        let mut m = e.init_carrot_man();
        m.set_sz_pos_road_name("시험로");
        m.set_n_go_pos_dist(1200);
        m.set_active_carrot(3);
        m.set_vehicle_navi_curve_current_speed(42.0);
        m.set_vehicle_navi_curve_is_ramp(true);
    });
    let guide = &bench.next().navigation;
    assert_eq!((guide.turn.as_ref(), guide.road_name.as_str()), (None, "시험로"));
    assert_eq!(guide.active_carrot, ActiveCarrot::Apn);
    assert_eq!((guide.curve_speed_kph, guide.curve_is_ramp), (Some(42.0), true));
    bench.send(Service::CarrotMan, |e| {
        let mut m = e.init_carrot_man();
        m.set_x_turn_info(2);
        m.set_x_dist_to_turn(180);
        m.set_atc_type("turn right");
    });
    let turn = bench.next().navigation.turn.clone().unwrap();
    assert_eq!((turn.turn, turn.turn_distance, turn.atc.as_str()), (2, 180.0, "turn right"));
}

#[test]
fn junction_shows_the_direction_and_suppresses_the_freeway_hint() {
    let mut bench = Bench::driving();
    for (kind, side, distance, text) in [
        (1, 1, 350, "← 분기 350m"),
        (1, 2, 300, "분기 300m →"),
        (1, 2, 0, "분기 진입 →"),
        (1, 1, 0, "← 분기 진입"),
        (2, 1, 200, "← 합류 200m"),
        (2, 2, 200, "합류 200m →"),
        (2, 1, 0, "← 합류 진입"),
        (2, 2, 0, "합류 진입 →"),
        (2, 0, 90, "합류 90m"),
        (1, 0, 500, ""),
        (0, 1, 90, ""),
    ] {
        // Supply a fresh frame for each independent case.
        bench.car_state(|_| {});
        bench.send(Service::CarrotMan, |e| {
            let mut m = e.init_carrot_man();
            m.set_vehicle_navi_junction_type(kind);
            m.set_vehicle_navi_junction_side(side);
            m.set_vehicle_navi_junction_distance(distance);
        });
        assert_eq!(bench.next().navigation.junction, text);
    }
}

#[test]
fn signal_assist_stops_with_the_planner() {
    let mut bench = Bench::driving();
    let light = &mut bench.builder.inputs_mut().files.signal_light;
    (light.wanted, light.color, light.held) = (true, AssistColor::Red, true);
    bench.send(Service::CarrotMan, |e| e.init_carrot_man().set_traffic_state(1));
    bench.send(Service::LongitudinalPlan, |e| e.init_longitudinal_plan().set_signal_assist_action(2));
    let guide = &bench.next().navigation;
    let assist = guide.signal_assist.unwrap();
    assert_eq!(guide.signal, Signal::Red);
    assert_eq!((assist.color, assist.action, assist.stale), (AssistColor::Red, AssistAction::Caution, true));

    bench.send(Service::LongitudinalPlan, |e| {
        let mut m = e.init_longitudinal_plan();
        m.set_signal_assist_action(2);
        m.set_signal_detection_suspended(true);
    });
    let guide = &bench.next().navigation;
    assert!(guide.signal_paused);
    assert_eq!(guide.signal_assist.unwrap().action, AssistAction::None);
    // 계획이 끊기면 멈춤 표시도 믿지 않는다.
    assert!(!bench.after(600_000_000).navigation.signal_paused);
    bench.builder.inputs_mut().files.signal_light.wanted = false;
    assert_eq!(bench.next().navigation.signal_assist, None);
}

#[test]
fn a_junction_expires_without_fresh_car() {
    let mut bench = Bench::driving();
    bench.send(Service::CarrotMan, |e| {
        let mut m = e.init_carrot_man();
        m.set_vehicle_navi_junction_type(1);
        m.set_vehicle_navi_junction_side(1);
        m.set_vehicle_navi_junction_distance(350);
    });
    assert!(!bench.after(100_000_000).navigation.junction.is_empty());
    assert!(bench.after(1).navigation.junction.is_empty());
    bench.car_state(|mut car| car.set_can_valid(false));
    assert!(bench.next().navigation.junction.is_empty());
    bench.car_state(|_| {});
    assert!(!bench.next().navigation.junction.is_empty());
}
