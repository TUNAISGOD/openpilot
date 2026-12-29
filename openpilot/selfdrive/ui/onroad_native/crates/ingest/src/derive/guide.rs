use core::fmt::Write;

use model::{ActiveCarrot, AssistAction, LaneGuide, Navigation, Signal, SignalAssist, SpeedLimits};
use model::{SpeedOverride, SpeedOverrideKind, TurnGuide};

use super::alert::set_text;
use super::{Frame, car, speed_source};
use crate::decode::CarrotMan;
use crate::service::Service as S;

/// 차로 안내는 이보다 오래 소식이 없으면 지운다(초).
const LANE_MAX_AGE: f64 = 5.0;
/// 이 속도부터는 곡선 때문에 줄인 것이 아니다.
const CURVE_NA: f32 = 250.0;

pub(crate) fn update(out: &mut Navigation, frame: &Frame) {
    let man = &frame.msg.man;
    let external = external_navi(frame);
    out.source.clear();
    out.source.push_str(source_name(external, man.vehicle_navi_available));
    out.vehicle_navi = man.vehicle_navi_available;
    out.route_active = man.external_route_active;
    out.active_carrot = match man.active_carrot {
        2.. => ActiveCarrot::Apn,
        1 => ActiveCarrot::Apm,
        _ => ActiveCarrot::Off,
    };
    out.speed_limits = SpeedLimits {
        camera_kph: man.camera_kph as f32,
        camera_kind: man.camera_kind,
        road_kph: road_limit(frame, external),
    };
    out.curve_speed_kph = (man.curve_kph > 0.0 && man.curve_kph < CURVE_NA).then_some(man.curve_kph);
    out.curve_is_ramp = man.curve_is_ramp;
    set_text(&mut out.road_name, road_name(man));
    junction(&mut out.junction, man);
    turn(&mut out.turn, man);
}

fn road_limit(frame: &Frame, external: bool) -> f32 {
    let man = &frame.msg.man;
    // KISA/Waze can send speed without a route or a paired phone. Stock section,
    // bump and curve alerts also set activeCarrot to 4..=6.
    let external_speed = frame.fresh(S::CarrotMan, 1.0)
        && (man.external_route_active
            || matches!(man.active_carrot, 1..=3)
            || matches!(man.camera_kind, 100 | 101));
    if external || external_speed {
        return man.road_kph as f32;
    }
    if !frame.this_drive(S::CarState) || !frame.link.healthy(S::CarState) {
        return 0.0;
    }
    // 순정 계기판의 ---는 음수로 구분한다. carrotMan에는 이전 값이나 기본값 30이 남는다.
    let kph = frame.msg.car.speed_limit;
    if kph > 0.0 && kph < 255.0 { kph } else { -1.0 }
}

/// 길 이름만. `carrot_serv.py`는 이름 뒤에 개발용 글(`60,turn,left`, `route=54.3`)을 붙여 보낸다.
fn road_name(man: &CarrotMan) -> &str {
    let is_debug = |word: &str| {
        let limit = word.split_once(',').is_some_and(|(limit, rest)| {
            !limit.is_empty() && limit.bytes().all(|b| b.is_ascii_digit()) && rest.contains(',')
        });
        limit || word.starts_with("route=")
    };
    let name = man.road_name.trim();
    let debug = name.split_whitespace().find(|word| is_debug(word));
    // `word`는 `name`의 일부라 자리를 바로 셈할 수 있다.
    debug.map_or(name, |word| name[..word.as_ptr() as usize - name.as_ptr() as usize].trim_end())
}

/// `carrot/deceleration_source.py` `external_navigation_connected`
pub(super) fn external_navi(frame: &Frame) -> bool {
    let connected = frame.link.healthy(S::CarrotNavi) && frame.msg.navi.connected;
    connected || !frame.msg.man.remote.trim().is_empty()
}

/// `carrot/deceleration_source.py` `navigation_status_presentation`
const fn source_name(external: bool, vehicle: bool) -> &'static str {
    match (external, vehicle) {
        (true, _) => "NAVI",
        (false, true) => "vNAVI",
        (false, false) => "",
    }
}

/// Keep the arrow on the side of the maneuver, including during entry.
pub(super) fn junction(out: &mut String, man: &CarrotMan) {
    out.clear();
    if (man.junction_kind, man.junction_side, man.junction_distance) == (1, 0, 500) {
        return;
    }
    let kind = match man.junction_kind {
        1 => "분기",
        2 => "합류",
        _ => return,
    };
    let (before, after) = match man.junction_side {
        1 => ("← ", ""),
        2 => ("", " →"),
        _ => ("", ""),
    };
    // String 에 쓰는 것은 실패하지 않는다.
    let _ = match man.junction_distance {
        ..=0 => write!(out, "{before}{kind} 진입{after}"),
        distance => write!(out, "{before}{kind} {distance}m{after}"),
    };
}

/// `onroad/hud_renderer.py` `_get_turn_info_hud_data` · `_draw_turn_info_hud`
fn turn(out: &mut Option<TurnGuide>, man: &CarrotMan) {
    let has_goal = man.goal_distance > 0 && man.goal_seconds > 0;
    if !has_goal && man.turn <= 0 {
        *out = None;
        return;
    }
    let guide = out.get_or_insert_default();
    guide.turn = man.turn;
    guide.turn_distance = man.turn_distance as f32;
    guide.goal_distance = man.goal_distance as f32;
    guide.goal_seconds = man.goal_seconds as f32;
    set_text(&mut guide.atc, &man.atc);
    set_text(&mut guide.camera_text, &man.camera_text);
    set_text(&mut guide.road_name, road_name(man));
    set_text(&mut guide.main_text, &man.main_text);
}

/// `onroad/hud_renderer.py` `SetSpeedOverride.compute`. 에코가 감속보다 먼저다.
pub(super) fn speed_override(out: &mut Option<SpeedOverride>, frame: &Frame, external: bool) {
    let (man, target) = (&frame.msg.man, frame.msg.plan.cruise_target);
    // 설정속도가 없으면 견줄 것도 없다. 레거시는 -1 과 견줘 0 km/h 를 띄우기도 한다.
    let Some(set_speed) = car::set_speed(frame) else {
        *out = None;
        return;
    };
    let desired = man.desired_speed as f32;
    if target > set_speed + 0.5 {
        let shown = out.get_or_insert_default();
        set_text(&mut shown.label, "eco");
        shown.speed_kph = Some(target);
        shown.kind = SpeedOverrideKind::Eco;
    } else if (1..200).contains(&man.desired_speed) && desired < set_speed {
        let shown = out.get_or_insert_default();
        let vehicle_navi = man.vehicle_navi_available && !external;
        shown.kind = speed_source::present(&man.desired_source, vehicle_navi, &mut shown.label);
        shown.speed_kph = Some(desired);
    } else {
        *out = None;
    }
}

pub(crate) fn raw_override(frame: &Frame) -> Option<SpeedOverride> {
    let mut out = None;
    speed_override(&mut out, frame, external_navi(frame));
    out
}

/// `onroad/hud_renderer.py` `_get_lane_info_hud_data`
pub(crate) fn lanes(out: &mut Option<LaneGuide>, frame: &Frame) {
    let navi = &frame.msg.navi;
    let shown = navi.connected
        && navi.lane_present
        && navi.lane_visible
        && frame.link.valid(S::CarrotNavi)
        && (0.0..=LANE_MAX_AGE).contains(&frame.link.received_age(S::CarrotNavi))
        && (1..=16).contains(&navi.lane_count)
        && navi.longest_list <= navi.lane_count as u32;
    if !shown {
        *out = None;
        return;
    }
    let guide = out.get_or_insert_default();
    guide.count = navi.lane_count as u8;
    guide.turns.clone_from(&navi.turns);
    guide.open.clone_from(&navi.open);
    guide.flags.clone_from(&navi.flags);
}

/// `signal_status.py` · `onroad/hud_renderer.py` `_draw_carrot_traffic_light`
pub(crate) fn signals(out: &mut Navigation, frame: &Frame) {
    let plan = &frame.msg.plan;
    let trusted = frame.link.healthy(S::LongitudinalPlan);
    out.signal = match frame.msg.man.traffic_state {
        1 => Signal::Red,
        2 => Signal::Green,
        // TUNA 웹은 주행 모델이 본 신호를 점으로 보여준다. 앱이 보낸 신호가 없을 때만 쓴다.
        _ if trusted && plan.traffic_state == 1 => Signal::Red,
        _ if trusted && plan.traffic_state == 2 => Signal::Green,
        _ => Signal::None,
    };
    out.signal_paused = trusted && plan.signal_suspended;
    let action = match plan.assist_action {
        1 if trusted && !plan.signal_suspended => AssistAction::Stop,
        2 if trusted && !plan.signal_suspended => AssistAction::Caution,
        3 if trusted && !plan.signal_suspended => AssistAction::Go,
        _ => AssistAction::None,
    };
    let light = frame.inputs.files.signal_light;
    let assist = SignalAssist { color: light.color, action, stale: light.held };
    out.signal_assist = (light.wanted && assist != SignalAssist::default()).then_some(assist);
}
