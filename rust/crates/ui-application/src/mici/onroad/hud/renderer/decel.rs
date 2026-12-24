//! Compact HUD only. Names the limit carrotMan selected below the set speed, as
//! Carrot Vision does. It is shown while the limit applies, not only while braking.
use crate::{
    onroad::hud::{presentation::ColorMode, slots::Slot},
    state::messages,
};
use openpilot_cereal::custom_capnp::carrot_man;
use openpilot_messaging::{driving_gear, state::State};

#[cfg(test)]
mod tests;

// The same limits as Slots::from_messages, so both cells expire together.
const STATE_AGE: f64 = 0.1;
const NAVIGATION_AGE: f64 = 1.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Hint {
    label: &'static str,
    mode: ColorMode,
    target: f32,
}

fn candidate(man: carrot_man::Reader<'_>) -> Option<Hint> {
    use ColorMode::{Apply, External, Vehicle};
    let source = man.get_desired_source().ok()?.to_str().ok()?.trim();
    let external = man.get_external_route_active();
    let (label, mode) = match source {
        "stock_ramp" | "hda_ramp" | "ramp:v" => ("Ramp", Vehicle),
        "stock_turn" | "turn:v" => ("Turn", Vehicle),
        "hda_curve" | "curve:v" => ("Curve", Vehicle),
        "hda_atc" => ("ATC", Vehicle),
        "ramp" | "ramp:n" => ("Ramp", External),
        "turn" | "turn:n" => ("Turn", External),
        "curve" | "curve:n" => ("Curve", External),
        "vturn" | "vturn:c" => ("Vturn", Apply),
        "atc" | "atc:n" => {
            let kind = man.get_atc_type().ok()?.to_str().ok()?;
            let label = match kind.strip_suffix(" prepare").unwrap_or(kind) {
                "turn left" | "turn right" | "atc left" | "atc right" | "uturn" => "Turn",
                _ => "ATC",
            };
            (label, External)
        }
        // atcType describes the first maneuver, never the second.
        "atc2" | "atc2:n" | "route" | "route:n" => ("NAVI", External),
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
    (0. < cap && cap < 145.).then_some(Hint {
        label,
        mode,
        target: cap,
    })
}

#[derive(Default)]
pub(super) struct Tracker;

impl Tracker {
    pub(super) fn read(&self, sm: &State, now: f64) -> Option<Hint> {
        let fresh = |service, age| sm.topic(service).is_ok_and(|topic| topic.fresh(now, age));
        if !fresh("selfdriveState", STATE_AGE)
            || !fresh("carState", STATE_AGE)
            || !fresh("carrotMan", NAVIGATION_AGE)
            || !messages::selfdrive_state(sm).ok()?.get_enabled()
        {
            return None;
        }
        let car = messages::car_state(sm).ok()?;
        if !car.get_can_valid()
            || car.get_can_timeout()
            || car.get_vehicle_sensors_invalid()
            || !driving_gear(car.get_gear_shifter())
            || car.get_parking_brake()
            || !car.get_v_ego().is_finite()
        {
            return None;
        }
        let hint = candidate(messages::carrot_man(sm).ok()?)?;
        // The panel shows the cluster set speed and plannerd limits vCruise, both in
        // the units of the cap. The cap is a reason only while it is below both.
        [car.get_v_cruise_cluster(), car.get_v_cruise()]
            .into_iter()
            .all(|set| hint.target < set && set < 255.)
            .then_some(hint)
    }
}

pub(super) fn cells(
    reason: Option<Slot>,
    source: &str,
    hint: Option<Hint>,
    scale: f64,
    single: bool,
) -> [Option<Slot>; 2] {
    // The normal limit/eco information is independent of the hint.
    // Never promote the curve preview or the generic source presentation to a cause.
    let mut info = reason.filter(|slot| {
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
    // Only the color separates a stock navigation camera from an external one here.
    if let Some(slot) = info.as_mut().filter(|slot| slot.label == "HDA cam") {
        slot.label = "cam".into();
    }
    let status = hint.map(|h| Slot {
        label: h.label.into(),
        value: format!("{:.0}", f64::from(h.target) * scale),
        color_mode: h.mode.code(),
    });
    if single {
        return [None, info.or(status)];
    }
    // The first cell is beside the set speed. Leave no hole there for a lone hint.
    if info.is_none() {
        return [status, None];
    }
    [info, status]
}
