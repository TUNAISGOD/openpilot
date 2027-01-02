//! TUNA 의 감속 표시 규칙. `ui-application` 의 `hud/renderer/decel.rs` 와 같은 표를 쓴다.

use model::{Compute, ComputeState, LanePosition, NooState, SpeedOverrideKind as Kind, Tuna, UiSnapshot};

use super::jetson::Jetson;
use super::{Frame, TunaWatch};
use crate::decode::Gear;
use crate::inputs::NooMap;
use crate::service::Service as S;

pub(crate) fn update(out: &mut UiSnapshot, frame: &Frame, extra: &TunaWatch) {
    let hint = limit(frame);
    // 도로 정보와 에코는 원래 자리의 것을 쓰고, 나머지 이유는 TUNA 표만 쓴다.
    let base = frame.msg.man.desired_source.trim();
    let base = base.split(':').next().unwrap_or_default();
    let info = matches!(
        base,
        "cam"
            | "hda"
            | "section"
            | "hda_section"
            | "bump"
            | "hda_bump"
            | "road"
            | "school"
            | "police"
            | "waze"
    );
    let recent = (0.0..=1.0).contains(&frame.link.logged_age(S::CarrotMan));
    let cell = &mut out.navigation.speed_override;
    let eco = super::car::set_speed(frame).is_some_and(|set| frame.msg.plan.cruise_target > set + 0.5);
    if eco || (info && recent && frame.link.valid(S::CarrotMan)) {
        super::guide::speed_override(cell, frame, super::guide::external_navi(frame));
    } else if let Some((label, cap, kind)) = hint {
        let shown = cell.get_or_insert_default();
        super::alert::set_text(&mut shown.label, label);
        shown.speed_kph = Some(cap);
        shown.kind = kind;
    } else {
        *cell = None;
    }
    let man = &frame.msg.man;
    if let Some(name) = owner(frame) {
        out.navigation.source.clear();
        out.navigation.source.push_str(name);
    }
    // card 는 고속도로 힌트로 (분기, 방향 없음, 500 m)를 보낸다. 실제 분기가 아니다.
    let car = &frame.msg.car;
    let current = recent
        && frame.link.valid(S::CarrotMan)
        && !man.external_route_active
        && frame.link.valid(S::CarState)
        && (0.0..=0.1).contains(&frame.link.logged_age(S::CarState))
        && car.can_valid
        && !car.can_timeout;
    let junction_hint = (man.junction_kind, man.junction_side, man.junction_distance) == (1, 0, 500);
    if !current || junction_hint || man.junction_side > 2 || !(0..=600).contains(&man.junction_distance) {
        out.navigation.junction.clear();
    } else {
        super::raw_junction(&mut out.navigation.junction, frame);
    }
    let tuna = out.tuna.get_or_insert_with(Tuna::default);
    if let Some((label, cap, kind)) = hint.filter(|_| eco) {
        let second = tuna.second_reason.get_or_insert_default();
        super::alert::set_text(&mut second.label, label);
        second.speed_kph = Some(cap);
        second.kind = kind;
    } else {
        tuna.second_reason = None;
    }
    tuna.comma_cpu_pct = frame.msg.device.cpu_load.filter(|_| frame.link.healthy(S::DeviceState));
    tuna.stock_turn = man.stock_atc_turn && !man.external_route_active && man.turn > 0;
    // 지도를 쓰는 모델이 도는 동안만 있다. 안내 중인데 지도가 없으면 고장이다.
    let guided = man.goal_distance > 0;
    let now = frame.link.now_ns();
    let model = &frame.msg.model;
    let fresh = frame.fresh(S::ModelV2, 0.15);
    tuna.noo = frame.inputs.files.noo.map(|map| match map {
        NooMap::Model { connection, until }
            if fresh
                && now < until
                && model.noo_used
                && model.noo_until.checked_sub(now).is_some_and(|t| (1..=500_000_000).contains(&t))
                && model.session == Some((crate::decode::Profile::Noo, connection))
                && frame.msg.car.carrot_connection == connection
                && frame.fresh(S::CarState, 0.15) =>
        {
            NooState::Active
        }
        NooMap::Stock { until } if fresh && now < until && !model.noo_used => NooState::Stock,
        NooMap::Released | NooMap::Model { .. } => NooState::Released,
        NooMap::Stock { .. } | NooMap::Live => NooState::Waiting,
        NooMap::Unrouted if !guided => NooState::Waiting,
        NooMap::Unrouted | NooMap::Missing => NooState::NoMap,
    });
    tuna.vision = extra.card.shown;
    tuna.lane = lane(frame);
    tuna.live = extra.jetson.shown != Jetson::Unread;
    let (name, latency, temp, warning) = match &extra.jetson.shown {
        // 재생에는 상태 파일이 없어 프레임에 실린 지연만 보인다.
        Jetson::Unread => {
            let latency = frame.msg.model.jetson_ms.filter(|_| frame.link.healthy(S::ModelV2));
            (if latency.is_some() { "jetSON" } else { "" }, latency, None, "")
        }
        Jetson::Absent | Jetson::Standby => ("", None, None, ""),
        Jetson::Running { name, latency_ms, temp_c, warning } => {
            (name.as_str(), *latency_ms, *temp_c, warning.as_str())
        }
    };
    super::alert::set_text(&mut tuna.model, name);
    super::alert::set_text(&mut tuna.warning, warning);
    (tuna.latency_ms, tuna.jetson_temp_c) = (latency, temp);
    if extra.jetson.shown == Jetson::Standby {
        let ready = || Compute { label: String::new(), state: ComputeState::Ready };
        let badge = out.compute.get_or_insert_with(ready);
        super::alert::set_text(&mut badge.label, "jetSON READY");
        badge.state = ComputeState::Ready;
    }
}

/// `mici/onroad/hud/renderer/side.rs` `LaneBadge::read`. 신호 보조 머리가 없는 모델도 차로는 보내므로
/// 이벤트의 `valid`는 보지 않는다.
fn lane(frame: &Frame) -> Option<LanePosition> {
    let aux = &frame.msg.noo_aux;
    let fresh = frame.link.seen(S::NooAux) && (0.0..=0.25).contains(&frame.link.logged_age(S::NooAux));
    let known = aux.lane_valid && (1..=aux.lane_count).contains(&aux.lane) && matches!(aux.confidence, 1 | 2);
    (fresh && known).then_some(LanePosition {
        index: aux.lane,
        count: aux.lane_count,
        confirmed: aux.confidence == 2,
    })
}

/// `ui-core/src/presentation.rs` `Navigation::status`
fn owner(frame: &Frame) -> Option<&'static str> {
    let man = &frame.msg.man;
    let vehicle = if man.vehicle_navi_available { "vNAVI" } else { "" };
    if !man.lifecycle.is_empty() {
        return Some(match man.owner.as_str() {
            "" => vehicle,
            _ if man.lifecycle != "guiding" => vehicle,
            "naver_v1" => "NAVER",
            "tmap_legacy" => "TMAP",
            _ => "NAVI",
        });
    }
    let connected = frame.link.healthy(S::CarrotNavi) && frame.msg.navi.connected;
    Some(if connected || !man.remote.trim().is_empty() { "NAVI" } else { vehicle })
}

fn limit(frame: &Frame) -> Option<(&'static str, f32, Kind)> {
    let (car, man) = (&frame.msg.car, &frame.msg.man);
    let fresh =
        |service, age| frame.link.valid(service) && (0.0..=age).contains(&frame.link.logged_age(service));
    let drives = !matches!(car.gear, Gear::Unknown | Gear::Park | Gear::Neutral | Gear::Reverse);
    let ready = fresh(S::SelfdriveState, 0.1)
        && fresh(S::CarState, 0.1)
        && fresh(S::CarrotMan, 1.0)
        && frame.msg.selfdrive.enabled
        && car.can_valid
        && !car.can_timeout
        && !car.sensors_invalid
        && drives
        && !car.parking_brake;
    if !ready {
        return None;
    }
    let source = man.desired_source.trim();
    let (label, kind) = match source {
        "stock_ramp" | "hda_ramp" | "ramp:v" => ("ramp", Kind::VehicleNavi),
        "stock_turn" | "turn:v" => ("turn", Kind::VehicleNavi),
        "hda_curve" | "curve:v" => ("curve", Kind::VehicleNavi),
        "hda_atc" => ("atc", Kind::VehicleNavi),
        "ramp" | "ramp:n" => ("ramp", Kind::ExternalNavi),
        "turn" | "turn:n" => ("turn", Kind::ExternalNavi),
        "curve" | "curve:n" => ("curve", Kind::ExternalNavi),
        "vturn" | "vturn:c" => ("vturn", Kind::Slowdown),
        "atc" | "atc:n" => {
            let kind = man.atc.strip_suffix(" prepare").unwrap_or(&man.atc);
            let turns = matches!(kind, "turn left" | "turn right" | "atc left" | "atc right" | "uturn");
            (if turns { "turn" } else { "atc" }, Kind::ExternalNavi)
        }
        "atc2" | "atc2:n" | "route" | "route:n" => ("NAVI", Kind::ExternalNavi),
        _ => return None,
    };
    if man.external_route_active && kind == Kind::VehicleNavi {
        return None;
    }
    let cap = if man.junction_target == 0.0 {
        man.desired_speed as f32
    } else if matches!(source, "stock_ramp" | "stock_turn") {
        man.junction_target
    } else {
        return None;
    };
    let below = [car.v_cruise_cluster, car.v_cruise].into_iter().all(|set| cap < set && set < 255.0);
    (cap > 0.0 && cap < 145.0 && below).then_some((label, cap, kind))
}
