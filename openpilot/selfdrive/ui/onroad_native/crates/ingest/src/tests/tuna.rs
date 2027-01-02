//! TUNA 표시 규칙. 기준은 `ui-application` 의 `onroad/hud/{common,jetson}.rs` 와 `vision_status` 다.

use model::{CarrotCruiseState as Cruise, ComputeState, NooState, VisionStatus};
use serde_json::{Value, json};

use super::{Bench, FRAME_NS};
use crate::Service;
use crate::car_capnp::car_state::GearShifter;
use crate::inputs::{JetsonLink, LinkFile, NooMap};
use crate::log_capnp::LongitudinalPersonality;
use crate::log_capnp::jetlink_frame_status::{Grid8Profile, Source};

/// 신호 보조가 없는 모델은 이벤트가 유효하지 않아도 차로를 보낸다.
#[test]
fn the_lane_needs_fresh_and_known_evidence() {
    let mut bench = Bench::driving();
    let mut lane = |valid, index, count, confidence| {
        bench.send(Service::NooAux, |mut e| {
            e.set_valid(false);
            let mut m = e.init_noo_aux();
            m.set_lane_valid(valid);
            m.set_lane_index(index);
            m.set_map_lane_count(count);
            m.set_lane_confidence(confidence);
        });
        bench.next().tuna.as_ref().and_then(|t| t.lane).map(|l| (l.index, l.count, l.confirmed))
    };
    assert_eq!(lane(true, 1, 4, 2), Some((1, 4, true)));
    assert_eq!(lane(true, 2, 4, 1), Some((2, 4, false)));
    for (valid, index, count, confidence) in
        [(false, 1, 4, 2), (true, 0, 4, 2), (true, 5, 4, 2), (true, 1, 4, 0), (true, 1, 4, 3)]
    {
        assert_eq!(lane(valid, index, count, confidence), None);
    }
    assert!(lane(true, 1, 4, 2).is_some());
    // First sample was displayed at 50 ms. The final eligible sample is at exactly 250 ms.
    assert!(bench.after(200_000_000).tuna.as_ref().unwrap().lane.is_some());
    assert!(bench.after(1_000).tuna.as_ref().unwrap().lane.is_none());
}

struct Jetson {
    frame: u32,
    connection: u64,
    section: u8,
    ms: f32,
}

const JETSON: Jetson = Jetson { frame: 10, connection: 7, section: 0, ms: 27.3 };

fn model(bench: &mut Bench, jetson: &Jetson) {
    model_input(bench, jetson, None);
}

fn model_input(bench: &mut Bench, jetson: &Jetson, valid: Option<bool>) {
    let until = bench.now_ns + 125_000_000;
    bench.send(Service::ModelV2, |e| {
        let mut m = e.init_model_v2();
        m.set_frame_id(jetson.frame);
        let mut action = m.reborrow().init_action();
        action.set_parallax_session(true);
        if let Some(key) = valid {
            action.set_noo_map_used(true);
            action.set_noo_guidance_key(u64::from(key));
            action.set_noo_expires_mono_time(until);
        }
        action.set_parallax_section(jetson.section);
        let mut link = m.init_jetlink();
        link.set_source(Source::Jetlink);
        link.set_phase("ACTIVE");
        link.set_generation("g");
        link.set_validated(true);
        link.set_frame_id(jetson.frame);
        link.set_execution_ms(jetson.ms);
        link.set_grid8_profile(Grid8Profile::SpringbockNooV8Px420);
        link.set_grid8_connection(jetson.connection);
    });
}

fn cruise(bench: &mut Bench, auto: u8, mode: u8, applied: bool, jetson: Option<Jetson>) -> Cruise {
    bench.car_state(|mut m| {
        m.set_parallax_auto_state(auto);
        m.set_parallax_connection(7);
        m.set_carrot_cruise(mode.into());
    });
    bench.send(Service::CarControl, |e| e.init_car_control().init_actuators().set_parallax_active(applied));
    if let Some(jetson) = jetson {
        model(bench, &jetson);
    }
    bench.next().car.carrot_cruise_state
}

#[test]
fn carrot_is_active_only_when_model_and_controller_use_the_same_section() {
    let mut bench = Bench::driving();
    let model = |section| Some(Jetson { section, ..JETSON });
    for (auto, mode, applied, jetson, shown) in [
        (0, 0, true, model(0), Cruise::None),
        (0, 1, false, None, Cruise::Cruise),
        (0, 2, false, None, Cruise::Cruise),
        (1, 0, true, model(1), Cruise::Active),
        (1, 0, true, model(3), Cruise::Waiting),
        (1, 0, false, model(1), Cruise::Waiting),
        (2, 1, true, model(2), Cruise::None),
        (3, 0, true, model(3), Cruise::Active),
        (5, 0, true, model(5), Cruise::Active),
        (6, 1, true, model(6), Cruise::Waiting),
        (7, 0, true, model(7), Cruise::None),
        (1, 0, true, Some(Jetson { section: 1, connection: 8, ..JETSON }), Cruise::None),
        (1, 0, true, Some(Jetson { section: 1, ms: 50.0, ..JETSON }), Cruise::None),
    ] {
        assert_eq!(cruise(&mut bench, auto, mode, applied, jetson), shown, "구간 {auto}, 모드 {mode}");
    }
}

/// 모델 소식이 0.15초만 끊겨도 작동이라고 하지 않는다. 메시지가 없어도 다시 셈해야 한다.
#[test]
fn a_late_model_takes_the_carrot_label_away() {
    let mut bench = Bench::driving();
    assert_eq!(cruise(&mut bench, 1, 0, true, Some(Jetson { section: 1, ..JETSON })), Cruise::Active);
    for shown in [Cruise::Active, Cruise::Active, Cruise::None] {
        assert_eq!(cruise(&mut bench, 1, 0, true, None), shown);
    }
}

fn link(warning: &str) -> LinkFile {
    LinkFile::Ready(JetsonLink {
        grid8: Some([None, Some("SB NOO r2")]),
        generation: "g".into(),
        temp_c: Some(52.0),
        warning: warning.into(),
        ..JetsonLink::default()
    })
}

#[test]
fn a_running_jetson_shows_its_model_and_only_new_delays() {
    let mut bench = Bench::driving();
    bench.builder.inputs_mut().files.jetson = link("");
    let mut frame = 10;
    let mut step = |bench: &mut Bench, moves: bool| {
        for _ in 0..5 {
            frame += u32::from(moves);
            model(bench, &Jetson { frame, ..JETSON });
            bench.next();
        }
        let tuna = bench.builder.last().tuna.clone().unwrap();
        (tuna.model, tuna.latency_ms, tuna.jetson_temp_c)
    };
    step(&mut bench, true);
    assert_eq!(step(&mut bench, true), ("SB NOO r2".into(), Some(27.3), Some(52.0)));
    step(&mut bench, false);
    assert_eq!(step(&mut bench, false).1, None, "멈춘 프레임의 지연은 지금 값이 아니다");
    bench.builder.inputs_mut().files.jetson = link("Link delay · 59.4 ms");
    step(&mut bench, true);
    assert_eq!(bench.builder.last().tuna.as_ref().unwrap().warning, "Link delay · 59.4 ms");
}

#[test]
fn an_unverified_jetson_waits() {
    let mut bench = Bench::driving();
    bench.builder.inputs_mut().files.jetson = link("");
    let shown = bench.next();
    assert_eq!(shown.tuna.as_ref().unwrap().model, "");
    let badge = shown.compute.as_ref().unwrap();
    assert_eq!((badge.label.as_str(), badge.state), ("jetSON READY", ComputeState::Ready));
}

#[test]
fn input_needs_the_same_live_session_key_and_unexpired_frame() {
    let mut bench = Bench::driving();
    let mut show = |connection, key| {
        let until = bench.now_ns + 125_000_000;
        bench.builder.inputs_mut().files.noo = Some(NooMap::Model { connection, until });
        bench.car_state(|mut car| car.set_parallax_connection(7));
        model_input(&mut bench, &JETSON, key);
        bench.next().tuna.as_ref().unwrap().noo
    };
    assert_eq!(show(7, Some(true)), Some(NooState::Active));
    assert_eq!(show(7, Some(false)), Some(NooState::Released));
    assert_eq!(show(8, Some(true)), Some(NooState::Released));
    assert_eq!(show(7, None), Some(NooState::Released));
    assert_eq!(show(7, Some(true)), Some(NooState::Active));
    assert_eq!(bench.after(75_000_000).tuna.as_ref().unwrap().noo, Some(NooState::Released));
    let until = bench.now_ns + 125_000_000;
    bench.builder.inputs_mut().files.noo = Some(NooMap::Stock { until });
    model_input(&mut bench, &JETSON, None);
    assert_eq!(bench.next().tuna.as_ref().unwrap().noo, Some(NooState::Stock));
}

#[test]
fn a_missing_map_is_a_fault_only_while_guided() {
    let mut bench = Bench::driving();
    let mut shown = |map, goal| {
        bench.builder.inputs_mut().files.noo = map;
        bench.send(Service::CarrotMan, |e| e.init_carrot_man().set_n_go_pos_dist(goal));
        bench.next().tuna.as_ref().unwrap().noo
    };
    assert_eq!(shown(None, 100), None);
    assert_eq!(shown(Some(NooMap::Live), 0), Some(NooState::Waiting));
    assert_eq!(shown(Some(NooMap::Unrouted), 0), Some(NooState::Waiting));
    assert_eq!(shown(Some(NooMap::Unrouted), 100), Some(NooState::NoMap));
    assert_eq!(shown(Some(NooMap::Missing), 0), Some(NooState::NoMap));
}

#[test]
fn a_stock_turn_is_marked_until_the_phone_guides() {
    let mut bench = Bench::driving();
    let mut shown = |external| {
        bench.send(Service::CarrotMan, |e| {
            let mut man = e.init_carrot_man();
            man.set_x_turn_info(1);
            man.set_x_dist_to_turn(30);
            man.set_stock_atc_turn(true);
            man.set_external_route_active(external);
        });
        bench.next().tuna.as_ref().unwrap().stock_turn
    };
    assert_eq!([shown(false), shown(true)], [true, false]);
}

fn vision(bench: &mut Bench, data: &Value) {
    bench.send(Service::VisionResult, |e| {
        let mut e = e;
        e.set_custom_reserved_raw_data0(data.to_string().as_bytes());
    });
}

#[test]
fn the_vision_card_expires_on_its_own() {
    let mut bench = Bench::driving();
    bench.builder.inputs_mut().files.settings.share_data = true;
    let card = |bench: &Bench| bench.builder.last().tuna.as_ref().unwrap().vision.unwrap();
    bench.next();
    assert_eq!((card(&bench).status, card(&bench).lanes), (VisionStatus::Waiting, [-1, -1]));
    let at = bench.now_ns;
    vision(&mut bench, &json!({"type": "xiaogeVision", "version": 1,
        "lane": {"valid": true, "leftLine": 1, "rightLine": 0, "receivedMonoTimeNanos": at, "latencyMs": 200},
        "blindspot": {"valid": true, "side": "left", "left": false, "right": false, "receivedMonoTimeNanos": at}}));
    bench.car_state(|_| {});
    bench.next();
    let shown = card(&bench);
    assert_eq!((shown.status, shown.lanes, shown.latency_s), (VisionStatus::Running, [1, 0], Some(0.2)));
    assert_eq!((shown.spots, shown.clear), ([false; 2], [true, false]));
    bench.car_state(|mut m| m.set_left_blindspot(true));
    bench.next();
    assert_eq!(card(&bench).spots, [true, false]);
    bench.after(5_000_000_000);
    let shown = card(&bench);
    assert_eq!((shown.status, shown.lanes, shown.clear), (VisionStatus::Stale, [-1, -1], [false; 2]));
}

/// 차선 색을 읽는 쪽을 켜면 0.5초 안의 정확히 짝지은 결과만 쓰고, 때를 넘긴 결과를 되살리지 않는다.
#[test]
fn camera_markings_fill_the_card_for_half_a_second() {
    let mut bench = Bench::driving();
    let files = &mut bench.builder.inputs_mut().files;
    (files.settings.share_data, files.marking_card) = (true, true);
    let sent = bench.now_ns;
    let side = |kind: &str| json!({"type": kind, "color": "white", "typeAgeNs": 0, "colorAgeNs": 0});
    let mut data = json!({"type": "ccncLaneMarking", "version": 1, "mode": "stripnet",
        "timing": {"frameMatch": "exact"}, "publishMonoTimeNanos": sent, "cameraMonoTimeNanos": sent,
        "left": side("dashed"), "right": side("solid")});
    let send = |bench: &mut Bench, data: &Value| {
        bench.send(Service::LaneMarking, |e| {
            let mut e = e;
            e.set_custom_reserved_raw_data2(data.to_string().as_bytes());
        });
    };
    let shown = |bench: &mut Bench, ns| {
        let card = bench.after(ns).tuna.as_ref().unwrap().vision.unwrap();
        (card.status, card.lanes)
    };
    send(&mut bench, &data);
    assert_eq!(shown(&mut bench, FRAME_NS), (VisionStatus::Running, [0, 1]));
    assert_eq!(shown(&mut bench, 450_000_000), (VisionStatus::Running, [0, 1]));
    assert_eq!(shown(&mut bench, FRAME_NS), (VisionStatus::Stale, [-1, -1]));
    data["publishMonoTimeNanos"] = json!(bench.now_ns);
    data["cameraMonoTimeNanos"] = json!(bench.now_ns);
    data["timing"]["frameMatch"] = json!("near");
    send(&mut bench, &data);
    assert_eq!(shown(&mut bench, FRAME_NS), (VisionStatus::Stale, [-1, -1]));
}

/// 앞차가 있으면 플래너 거리를 쓰고, 잠깐 놓치면 그대로 두고, 없으면 정지 거리와 차간 시간으로 정한다.
#[test]
fn the_following_line_uses_the_planner_only_behind_a_car() {
    let mut bench = Bench::driving();
    let mut step = |lead: bool, desired: f32, gear: GearShifter| {
        bench.car_state(|mut m| m.set_gear_shifter(gear));
        bench.send(Service::SelfdriveState, |e| {
            e.init_selfdrive_state().set_personality(LongitudinalPersonality::Relaxed);
        });
        bench.send(Service::RadarState, |e| e.init_radar_state().init_lead_one().set_status(lead));
        bench.send(Service::LongitudinalPlan, |e| e.init_longitudinal_plan().set_desired_distance(desired));
        bench.next().plan.follow_distance
    };
    // 5.5 m + 20 m/s x 1.4 s
    for (lead, desired, gear, shown) in [
        (true, 50.0, GearShifter::Drive, Some(50.0)),
        (true, 12.0, GearShifter::Drive, Some(49.2)),
        (false, 12.0, GearShifter::Drive, Some(49.2)),
        (true, 12.0, GearShifter::Park, None),
        (false, 12.0, GearShifter::Drive, Some(33.5)),
    ] {
        let found = step(lead, desired, gear);
        match (found, shown) {
            (Some(found), Some(shown)) => assert!((found - shown).abs() < 0.01, "{found} {shown}"),
            _ => assert_eq!(found, shown),
        }
    }
}

/// TUNA 웹은 주행 모델이 본 신호도 보여준다. 앱이 보낸 신호가 있으면 그쪽을 따르고, 오래된 계획은 쓰지 않는다.
#[test]
fn the_signal_seen_by_the_driving_model_fills_in_for_the_app() {
    use model::Signal;
    let mut bench = Bench::driving();
    for (app, plan, shown) in [
        (0, 0, Signal::None), (0, 1, Signal::Red), (0, 2, Signal::Green),
        (2, 1, Signal::Green), (1, 2, Signal::Red), (0, 1001, Signal::None),
    ] {
        bench.send(Service::CarrotMan, |e| e.init_carrot_man().set_traffic_state(app));
        bench.send(Service::LongitudinalPlan, |e| e.init_longitudinal_plan().set_traffic_state(plan));
        assert_eq!(bench.next().navigation.signal, shown, "{app} {plan}");
    }
    bench.send(Service::LongitudinalPlan, |e| e.init_longitudinal_plan().set_traffic_state(1));
    assert_eq!(bench.next().navigation.signal, Signal::Red);
    assert_eq!(bench.after(5_000_000_000).navigation.signal, Signal::None);
}
