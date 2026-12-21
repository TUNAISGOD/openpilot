//! Compact HUD only. A negative controller request is not measured acceleration.
use crate::{
    onroad::hud::{presentation::ColorMode, slots::Slot},
    state::messages,
};
use openpilot_cereal::{
    car_capnp::car_control::actuators::LongControlState, custom_capnp::carrot_man,
    log_capnp::longitudinal_plan::LongitudinalPlanSource,
};
use openpilot_messaging::{driving_gear, state::State};

#[cfg(test)]
mod tests;

const CONTROL_AGE: f64 = 0.1;
const PLAN_AGE: f64 = 0.2;
const DECEL_THRESHOLD: f32 = -0.05; // m/s², exclude small PID corrections around zero.

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Hint {
    label: &'static str,
    mode: ColorMode,
    target: Option<f32>,
}

const AUTOMATIC: Hint = Hint {
    label: "자동",
    mode: ColorMode::Apply,
    target: None,
};

struct Candidate {
    source: String,
    hint: Hint,
    external: bool,
}

fn candidate(man: carrot_man::Reader<'_>) -> Option<Candidate> {
    use ColorMode::{Apply, External, Vehicle};
    let source = man.get_desired_source().ok()?.to_str().ok()?.trim();
    let external = man.get_external_route_active();
    let (label, mode) = match source {
        "stock_ramp" | "hda_ramp" | "ramp:v" => ("램프", Vehicle),
        "stock_turn" | "turn:v" => ("회전", Vehicle),
        "hda_curve" | "curve:v" => ("커브", Vehicle),
        "hda_atc" => ("내비", Vehicle),
        "ramp" | "ramp:n" => ("램프", External),
        "turn" | "turn:n" => ("회전", External),
        "curve" | "curve:n" => ("커브", External),
        "vturn" | "vturn:c" => ("비전", Apply),
        "atc" | "atc:n" => {
            let kind = man.get_atc_type().ok()?.to_str().ok()?;
            let label = match kind.strip_suffix(" prepare").unwrap_or(kind) {
                "turn left" | "turn right" | "atc left" | "atc right" | "uturn" => "회전",
                _ => "내비",
            };
            (label, External)
        }
        // atcType describes the first maneuver, never the second.
        "atc2" | "atc2:n" | "route" | "route:n" => ("내비", External),
        _ => return None,
    };
    if external && mode == Vehicle {
        return None;
    }
    // carrot-man/wire.rs only sets the floating cap for these two winners.
    // plannerd/runtime/inputs.rs consumes it in preference to the truncated integer.
    let stock = man.get_stock_junction_target_speed();
    let cap = if stock == 0. {
        man.get_desired_speed() as f32
    } else if matches!(source, "stock_ramp" | "stock_turn") {
        stock
    } else {
        return None;
    };
    (0. < cap && cap < 145.).then_some(Candidate {
        source: source.into(),
        hint: Hint {
            label,
            mode,
            target: Some(cap),
        },
        external,
    })
}

#[derive(Clone, Copy)]
struct Plan {
    input_time: u64,
    target: f32,
    accel: f32,
}

// The UI can already have the next plan or carrotMan tick when controlsd is
// using the previous one. Keep one predecessor, never a timed display latch.
type Pair<T> = [Option<(u64, T)>; 2];

fn remember<T>(pair: &mut Pair<T>, sample: Option<(u64, T)>) {
    match (&pair[0], &sample) {
        (Some((last, _)), Some((now, _))) if last < now => pair[1] = pair[0].take(),
        (Some((last, _)), Some((now, _))) if last > now => {
            *pair = [None, None];
            return;
        }
        (_, None) => pair[1] = None,
        _ => {}
    }
    pair[0] = sample;
}

#[derive(Default)]
pub(super) struct Tracker {
    navigation: Pair<Candidate>,
    plans: Pair<Plan>,
}

fn fresh(sm: &State, service: &str, now: f64, age: f64) -> Option<u64> {
    let topic = sm.topic(service).ok()?;
    let stamp = topic.log_mono_time;
    (topic.fresh(now, age) && recent(stamp, now, age)).then_some(stamp)
}

fn recent(stamp: u64, now: f64, age: f64) -> bool {
    stamp != 0
        && ((now * 1e9).round() as u64)
            .checked_sub(stamp)
            .is_some_and(|ns| ns <= (age * 1e9) as u64)
}

fn cruise_plan(sm: &State, now: f64) -> Option<(u64, Plan)> {
    let stamp = fresh(sm, "longitudinalPlan", now, PLAN_AGE)?;
    let plan = messages::longitudinal_plan(sm).ok()?;
    let runtime = plan.get_planner_execution_time();
    if plan.get_longitudinal_plan_source() != Ok(LongitudinalPlanSource::Cruise)
        || !matches!(plan.get_x_state(), 0..=2)
        || plan.get_should_stop()
        || plan.get_fcw()
        || plan.get_signal_assist_action() != 0
        // Lead preview, stop-and-go and blended overrides can change aTarget after the solve.
        || plan.get_a_target() != plan.get_a_target_base()
        || !(0. ..=PLAN_AGE as f32).contains(&runtime)
    {
        return None;
    }
    Some((
        stamp,
        Plan {
            input_time: stamp.checked_sub((f64::from(runtime) * 1e9).round() as u64)?,
            accel: plan.get_a_target(),
            target: plan.get_cruise_target(),
        },
    ))
}

impl Tracker {
    pub(super) fn read(&mut self, sm: &State, now: f64) -> Option<Hint> {
        let hint = self.request(sm, now);
        if hint.is_none() {
            *self = Self::default();
        }
        hint
    }

    fn request(&mut self, sm: &State, now: f64) -> Option<Hint> {
        let command = fresh(sm, "carControl", now, CONTROL_AGE)?;
        fresh(sm, "carState", now, CONTROL_AGE)?;
        fresh(sm, "selfdriveState", now, CONTROL_AGE)?;
        let car = messages::car_state(sm).ok()?;
        let cc = messages::car_control(sm).ok()?;
        let actuators = cc.get_actuators().ok()?;
        let sd = messages::selfdrive_state(sm).ok()?;
        if !sd.get_enabled()
            || !sd.get_active()
            || !cc.get_enabled()
            || !cc.get_long_active()
            || !car.get_can_valid()
            || car.get_can_timeout()
            || car.get_vehicle_sensors_invalid()
            || car.get_acc_faulted()
            || !driving_gear(car.get_gear_shifter())
            || car.get_standstill()
            || !car.get_v_ego().is_finite()
            || car.get_v_ego() <= 0.
            || car.get_gas_pressed()
            || car.get_brake_pressed()
            || car.get_parking_brake()
            || car.get_brake_hold_active()
            || car.get_soft_hold_active() != 0
        {
            return None;
        }

        let accel = actuators.get_accel();
        if !accel.is_finite()
            || accel >= DECEL_THRESHOLD
            || !matches!(
                actuators.get_long_control_state(),
                Ok(LongControlState::Pid | LongControlState::Stopping)
            )
        {
            return None;
        }
        if sd.get_experimental_mode()
            || actuators.get_parallax_active()
            || actuators.get_long_control_state() != Ok(LongControlState::Pid)
        {
            *self = Self::default();
            return Some(AUTOMATIC);
        }
        let nav = fresh(sm, "carrotMan", now, PLAN_AGE)
            .zip(messages::carrot_man(sm).ok().and_then(candidate));
        remember(&mut self.navigation, nav);
        remember(&mut self.plans, cruise_plan(sm, now));
        Some(
            self.matched(sm, now, command, actuators.get_a_target())
                .unwrap_or(AUTOMATIC),
        )
    }

    fn matched(&self, sm: &State, now: f64, command: u64, requested: f32) -> Option<Hint> {
        // controlsd/publication.rs stamps controlsState just before the paired carControl.
        let controls_time = fresh(sm, "controlsState", now, CONTROL_AGE)?;
        let controls = messages::controls_state(sm).ok()?;
        let used = controls.get_longitudinal_plan_mono_time();
        if command.checked_sub(controls_time)? > 5_000_000
            || controls.get_force_decel()
            || controls.get_long_control_state() != Ok(LongControlState::Pid)
            || used > controls_time
            || !recent(used, now, PLAN_AGE)
        {
            return None;
        }
        let (_, plan) = self
            .plans
            .iter()
            .flatten()
            .find(|(stamp, _)| *stamp == used)?;
        let (_, latest) = self.navigation[0].as_ref()?;
        let (at, choice) = self
            .navigation
            .iter()
            .flatten()
            .find(|(stamp, _)| *stamp <= plan.input_time)?;
        let car = messages::car_state(sm).ok()?;
        let set = car.get_v_cruise();
        let ratio = car.get_v_clu_ratio();
        // A lead can already be slowing us below the navigation cap even with
        // Cruise as the first MPC obstacle. Compare speeds in physical km/h.
        let ego = car.get_v_ego() * 3.6;
        let physical = plan.target * if ratio > 0.5 { ratio } else { 1. };
        if !recent(*at, now, PLAN_AGE)
            || latest.source != choice.source
            || latest.hint.label != choice.hint.label
            || latest.external != choice.external
            || !requested.is_finite()
            || requested >= 0.
            || plan.accel != requested
            || choice.hint.target != Some(plan.target)
            || !set.is_finite()
            || set >= 255.
            || plan.target.max(latest.hint.target?) >= set.min(145.)
            || !ratio.is_finite()
            || ego <= physical
        {
            return None;
        }
        Some(choice.hint)
    }
}

pub(super) fn cells(
    reason: Option<Slot>,
    source: &str,
    hint: Option<Hint>,
    scale: f64,
    single: bool,
) -> [Option<Slot>; 2] {
    // The normal limit/eco information is independent of a deceleration request.
    // Never promote the curve preview or the generic source presentation to a cause.
    let info = reason.filter(|slot| {
        slot.color_mode == ColorMode::Eco.code()
            || matches!(
                source.split(':').next().unwrap_or_default(),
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
            )
    });
    let status = hint.map(|h| Slot {
        label: h.label.into(),
        value: "감속".into(),
        color_mode: h.mode.code(),
    });
    if single {
        return [None, info.or(status)];
    }
    let target = hint.and_then(|h| {
        Some(Slot {
            label: "목표".into(),
            value: format!("{:.0}", f64::from(h.target?) * scale),
            color_mode: h.mode.code(),
        })
    });
    [info.or(target), status]
}
