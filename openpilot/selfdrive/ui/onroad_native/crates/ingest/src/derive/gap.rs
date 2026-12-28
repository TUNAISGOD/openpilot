//! 길 위의 차간 기준선. TUNA `ui-core` 의 `follow_gap.rs` 와 당근비전 `follow_gap.js` 를 그대로 옮겼다.
//! 앞차가 있으면 플래너의 목표 거리, 없으면 정지 거리와 차간 시간으로 정한 거리다. P 단에서는 없다.

use super::Frame;
use crate::decode::Gear;
use crate::service::Service as S;

/// `StopDistanceCarrot` 와 `TFollowGap1..4`. 미터와 초다.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct GapSettings {
    /// `ShowPathEnd`
    pub shown: bool,
    pub stop: f64,
    pub times: [f64; 4],
}

impl Default for GapSettings {
    fn default() -> Self {
        Self { shown: true, stop: 5.5, times: [1.1, 1.2, 1.4, 1.6] }
    }
}

const FARTHEST: f64 = 204.5;
const TIME_CONSTANT: f64 = 0.4;
const MAX_RATE: f64 = 16.0;
const DROPOUT_HOLD: f64 = 0.2;
const RESET_AFTER: f64 = 0.5;
const SPEED_JUMP: f64 = 5.0;

#[derive(Clone, Copy, Debug)]
struct Sample {
    at_ns: u64,
    speed: f64,
    distance: f64,
    /// 앞차의 목표 거리를 마지막으로 쓴 때
    lead_ns: Option<u64>,
}

#[derive(Debug, Default)]
pub(crate) struct GapWatch {
    last: Option<Sample>,
    pub shown: Option<f32>,
}

impl GapWatch {
    pub fn update(&mut self, frame: &Frame) {
        let now = frame.link.now_ns();
        let previous = self.last.take();
        self.shown = None;
        let (settings, msg) = (&frame.inputs.files.gap, frame.msg);
        let known = frame.this_drive(S::CarState) && frame.this_drive(S::SelfdriveState);
        if !settings.shown || !known || msg.car.gear == Gear::Park {
            return;
        }
        let speed = f64::from(msg.car.v_ego);
        let time = settings.times[usize::from(msg.selfdrive.personality).min(3)];
        let reference = (settings.stop + speed.max(0.0) * time).min(FARTHEST);
        let has_lead = msg.radar.lead_one.present || msg.radar.lead_two.present;
        let desired = f64::from(msg.plan.desired_distance);
        let lead = has_lead && desired > 0.0;
        let target = if lead { desired.clamp(settings.stop, FARTHEST) } else { reference };
        let mut next = Sample { at_ns: now, speed, distance: target, lead_ns: lead.then_some(now) };
        let seconds = |from: u64| now.checked_sub(from).map(|ns| ns as f64 / 1e9);
        if let Some(last) = previous
            && let Some(passed) = seconds(last.at_ns)
            && passed <= RESET_AFTER
            && (speed - last.speed).abs() <= SPEED_JUMP
        {
            next.lead_ns = next.lead_ns.or(last.lead_ns);
            // 앞차는 한두 장씩 끊긴다. 그동안에는 거리를 그대로 둔다.
            let hold = !lead && next.lead_ns.and_then(seconds).is_some_and(|gone| gone <= DROPOUT_HOLD);
            let part = if hold { 0.0 } else { 1.0 - (-passed / TIME_CONSTANT).exp() };
            let limit = MAX_RATE * passed;
            next.distance = last.distance + ((target - last.distance) * part).clamp(-limit, limit);
        }
        self.last = Some(next);
        self.shown = Some(next.distance as f32);
    }
}
