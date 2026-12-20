//! Modes 1 and 2 follow the driver's Carrot Cruise selection. Mode 3 selects
//! a section only. None can engage cruise or grant steering permissions.
use super::state::CruiseState;
use openpilot_cereal::{
    car_capnp::car_state::{self, button_event::Type, GearShifter},
    log_capnp::{event, model_data_v2, LaneChangeDirection, LaneChangeState},
};
use openpilot_messaging::state::State;
use std::hash::{DefaultHasher, Hash, Hasher};

pub(super) mod adapter;
mod px407;

fn fresh<'a>(sm: &'a State, name: &str, now: f64, age: f64) -> Option<event::Reader<'a>> {
    let topic = sm.topic(name).ok()?;
    let now_ns = (now * 1e9).round() as u64;
    (topic.fresh(now, age)
        && topic.log_mono_time != 0
        && now_ns.checked_sub(topic.log_mono_time)? < (age * 1e9) as u64)
        .then(|| topic.event().ok())
        .flatten()
}

fn model(sm: &State, now: f64) -> Option<model_data_v2::Reader<'_>> {
    let event::ModelV2(value) = fresh(sm, "modelV2", now, 0.15)?.which().ok()? else {
        return None;
    };
    value.ok()
}

#[derive(Default)]
pub(super) struct Selection {
    mode: u8,
    paused: bool,
    section: Section,
    px: Option<adapter::Adapter>,
}

impl Selection {
    pub(super) fn manual(&self) -> bool {
        matches!(self.mode, 1 | 2)
    }

    pub(super) fn automatic(&self) -> bool {
        self.mode == 3
    }

    pub(super) fn configure(&mut self, configured: u8, sm: &State, now: f64) -> bool {
        let previous = self.mode;
        let switched = self.px.is_some();
        if switched {
            *self = Self::default();
        }
        if !(1..=3).contains(&configured) {
            *self = Self::default();
        } else {
            // A saved setting must not change LS2 or the native model's buttons.
            // On a missing frame keep only an already verified, unchanged selection.
            let verified = model(sm, now).map_or(self.mode == configured, |m| {
                m.get_action().is_ok_and(|a| a.get_parallax_session())
            });
            self.mode = if verified { configured } else { 0 };
            if configured != 3 {
                self.paused = false;
            }
        }
        switched || previous != self.mode
    }

    pub(super) fn toggle_pause(&mut self) {
        if let Some(px) = &mut self.px {
            px.short_lfa = !px.short_lfa;
        } else {
            self.paused = !self.paused;
        }
        self.section = Section::default();
    }

    pub(super) fn state(&self) -> u8 {
        if !self.automatic() {
            0
        } else if let Some(px) = &self.px {
            px.state as u8
        } else if self.paused {
            2
        } else {
            u8::from(self.section.active)
        }
    }

    pub(super) fn update(
        &mut self,
        cruise: &CruiseState,
        cs: car_state::Reader<'_>,
        sm: &State,
        now: f64,
    ) {
        if let Some(px) = &mut self.px {
            px.update(self.mode, &mut self.section, cruise, cs, sm, now);
            return;
        }
        if !self.automatic() || self.paused {
            self.section = Section::default();
            return;
        }
        let Some(frame) = Frame::read(cruise, cs, sm, now) else {
            self.section = Section::default();
            return;
        };
        self.section.update(frame, (now * 1e9).round() as u64);
    }
}

pub(super) fn protect_braking(sm: &State, now: f64) -> bool {
    use openpilot_cereal::car_capnp::car_control::h_u_d_control::VisualAlert;
    // A rejected PX proposal (including FCW) clears parallaxActive. Only
    // permit a fixed-decel fallback on fresh, positive plan and PID inputs.
    let Some(event::LongitudinalPlan(Ok(plan))) =
        fresh(sm, "longitudinalPlan", now, 0.15).and_then(|e| e.which().ok())
    else {
        return true;
    };
    let Some(event::CarControl(Ok(control))) =
        fresh(sm, "carControl", now, 0.15).and_then(|e| e.which().ok())
    else {
        return true;
    };
    let positive = |a: f32| a.is_finite() && a > 0.;
    plan.get_fcw()
        || plan.get_should_stop()
        || !positive(plan.get_a_target())
        || !control.get_enabled()
        || !control.get_long_active()
        || !control.get_hud_control().is_ok_and(|hud| {
            hud.get_visual_alert()
                .is_ok_and(|alert| alert != VisualAlert::Fcw)
        })
        || !control
            .get_actuators()
            .is_ok_and(|a| positive(a.get_a_target()) && positive(a.get_accel()))
}

#[derive(Clone, Copy)]
struct Guidance {
    session: u64,
    kind: i32,
    distance: f64,
    eligible: bool,
}

fn guidance(sm: &State, now: f64) -> Option<Guidance> {
    let event::CarrotMan(nav) = fresh(sm, "carrotMan", now, 0.3)?.which().ok()? else {
        return None;
    };
    let nav = nav.ok()?;
    let atc = nav.get_atc_type().ok()?.to_str().ok()?;
    let owner = nav.get_navi_owner().ok()?.to_str().ok()?;
    let session = nav.get_navi_session_id().ok()?.to_str().ok()?;
    // vehicleNaviActive here describes speed cameras, not route guidance.
    // An off-route session can still own the external route in this fork.
    if !nav.get_external_route_active()
        || !nav.get_navi_control_allowed()
        || owner.is_empty()
        || session.is_empty()
        || nav.get_navi_lifecycle().ok()?.to_str().ok()? != "guiding"
        || !(0..=1000).contains(&nav.get_navi_owner_age_ms())
        || matches!(
            nav.get_navi_safety_rejection().ok()?.to_str().ok()?,
            "off_route" | "no_owner"
        )
        || atc.contains("canceled")
    {
        return None;
    }
    let kind = nav.get_x_turn_info();
    // The sequence changes as distances update. The owner and session identify
    // the route whose near-turn evidence may be used after the prompt changes.
    let mut identity = DefaultHasher::new();
    (owner, session).hash(&mut identity);
    Some(Guidance {
        session: identity.finish(),
        kind,
        distance: f64::from(nav.get_x_dist_to_turn()),
        eligible: matches!(
            (kind, atc),
            (1..=4, "none")
                | (1, "turn left" | "atc left")
                | (2, "turn right" | "atc right")
                | (3, "fork left")
                | (4, "fork right")
        ),
    })
}

fn yaw_rate(sm: &State, now: f64) -> Option<f64> {
    let event::LivePose(pose) = fresh(sm, "livePose", now, 0.15)?.which().ok()? else {
        return None;
    };
    let pose = pose.ok()?;
    let rate = pose.get_angular_velocity_device().ok()?;
    (pose.get_inputs_o_k() && pose.get_sensors_o_k() && pose.get_posenet_o_k() && rate.get_valid())
        .then(|| -f64::from(rate.get_z()).to_degrees())
}

fn changing_lane(model: model_data_v2::Reader<'_>) -> Option<i32> {
    let meta = model.get_meta().ok()?;
    if !matches!(
        meta.get_lane_change_state().ok()?,
        LaneChangeState::LaneChangeStarting | LaneChangeState::LaneChangeFinishing
    ) {
        return None;
    }
    match meta.get_lane_change_direction().ok()? {
        LaneChangeDirection::Left => Some(3),
        LaneChangeDirection::Right => Some(4),
        _ => None,
    }
}

#[derive(Default, Clone, Copy)]
struct Frame {
    speed: f64,
    stopped: bool,
    angle: f64,
    yaw: Option<f64>,
    changing: Option<i32>,
    red_stop: bool,
    nav: Option<Guidance>,
}

impl Frame {
    fn read(cruise: &CruiseState, cs: car_state::Reader<'_>, sm: &State, now: f64) -> Option<Self> {
        let event::CarControl(control) = fresh(sm, "carControl", now, 0.15)?.which().ok()? else {
            return None;
        };
        let cc = control.ok()?;
        let event::LongitudinalPlan(plan) =
            fresh(sm, "longitudinalPlan", now, 0.15)?.which().ok()?
        else {
            return None;
        };
        let plan = plan.ok()?;
        let model = model(sm, now)?;
        let speed = f64::from(cs.get_v_ego());
        if !cc.get_enabled()
            || !cc.get_long_active()
            || !model.get_action().ok()?.get_parallax_session()
            || !cs.get_can_valid()
            || cs.get_can_timeout()
            || cs.get_gear_shifter().ok()? != GearShifter::Drive
            || !speed.is_finite()
            || speed < 0.
            || !cs.get_steering_angle_deg().is_finite()
            || cs.get_gas_pressed()
            || cs.get_brake_pressed()
            || cs.get_brake_hold_active()
            || cs.get_parking_brake()
            || cs.get_steering_pressed()
            || cruise._soft_hold_active != 0
            || cruise._cruise_cancel_state
            || cruise._activate_cruise < 0
            || cruise._paddle_decel_active
            || cs
                .get_button_events()
                .ok()?
                .iter()
                .any(|b| b.get_type() == Ok(Type::Cancel))
        {
            return None;
        }
        Some(Self {
            speed,
            stopped: cs.get_standstill(),
            angle: f64::from(cs.get_steering_angle_deg()),
            yaw: yaw_rate(sm, now),
            changing: changing_lane(model),
            red_stop: plan.get_traffic_state() == 1 && matches!(plan.get_x_state(), 3 | 5),
            nav: guidance(sm, now),
        })
    }
}

#[derive(Default)]
struct Exit {
    start: u64,
    distance: f64,
    turning: bool,
    straight_since: Option<u64>,
}

impl Exit {
    fn continuing(&mut self, kind: i32, frame: Frame, now: u64, last: u64) -> bool {
        self.distance += frame.speed * (now - last.max(self.start)) as f64 * 1e-9;
        let elapsed = now - self.start;
        if elapsed >= 8_000_000_000 || self.distance >= 65. || frame.stopped || frame.speed < 0.3 {
            return false;
        }
        if matches!(kind, 3 | 4) {
            return frame.changing == Some(kind);
        }
        let Some(rate) = frame.yaw.filter(|v| v.is_finite()) else {
            return false;
        };
        let sign = if kind == 1 { 1. } else { -1. };
        let (yaw, angle) = (sign * rate, sign * frame.angle);
        if yaw < -5. || angle < -20. {
            return false;
        }
        if !self.turning {
            // The first evidence must arrive before either grace limit.
            if elapsed >= 1_500_000_000 || self.distance >= 12. {
                return false;
            }
            self.turning = yaw >= 5. && angle >= 15.;
            return true;
        }
        if yaw.abs() > 3. || angle.abs() > 12. {
            self.straight_since = None;
            return true;
        }
        now - *self.straight_since.get_or_insert(now) < 500_000_000
    }
}

#[derive(Default)]
struct Section {
    // 0 idle, 1..4 current turn/fork, 5 red-light stop.
    source: i32,
    since: u64,
    last: u64,
    active: bool,
    session: Option<u64>,
    nearest: Option<f64>,
    exit: Option<Exit>,
}

impl Section {
    fn route(&mut self, frame: Frame, now: u64) -> Option<i32> {
        let nav = frame.nav?;
        if self.session.is_some_and(|id| id != nav.session) {
            *self = Self::default();
        }
        let same = self.source == nav.kind;
        let previous = self.nearest.filter(|_| same);
        let approach = (frame.speed * 6.).clamp(35., 120.);
        let limit = previous
            .filter(|_| self.active)
            .map_or(approach, |d| approach.max(d + 10.).min(120.));
        let jitter = self.exit.is_some() && same && nav.distance <= 15.;
        if nav.eligible && !jitter && nav.distance > 0. && nav.distance <= limit {
            // A second nearby turn in the same direction still needs its own
            // confirmation and approach before it may extend past the junction.
            if !same || self.exit.is_some() || previous.is_some_and(|d| nav.distance > d + 10.) {
                *self = Self::default();
            }
            self.session = Some(nav.session);
            self.nearest = Some(self.nearest.map_or(nav.distance, |d| d.min(nav.distance)));
            return Some(nav.kind);
        }
        let nearest = self.nearest?;
        if !self.active
            || nearest > 15.
            || (self.exit.is_none() && same && nav.distance > 0. && nav.distance <= nearest + 10.)
        {
            return None;
        }
        self.exit
            .get_or_insert_with(|| Exit {
                start: now,
                ..Exit::default()
            })
            .continuing(self.source, frame, now, self.last)
            .then_some(self.source)
    }

    fn update(&mut self, frame: Frame, now: u64) {
        if now
            .checked_sub(self.last)
            .is_none_or(|dt| dt >= 150_000_000)
        {
            *self = Self::default();
        }
        let source = if let Some(kind) = self.route(frame, now) {
            kind
        } else if frame.red_stop {
            self.session = None;
            self.nearest = None;
            self.exit = None;
            5
        } else {
            *self = Self::default();
            return;
        };
        self.last = now;
        if self.source != source {
            self.source = source;
            self.since = now;
        }
        self.active = now - self.since >= 200_000_000;
    }
}

#[cfg(test)]
mod tests;
