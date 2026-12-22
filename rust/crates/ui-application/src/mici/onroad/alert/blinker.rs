//! Comma 4 acknowledgment of the turn signal while Parallax steers
//! (ajouatom/openpilot fecac60f1). Display only: selfdrived still owns every
//! event, lane-change confirmation and blind-spot check.
use crate::{onroad::alert::Alert, state::messages};
use openpilot_cereal::{
    car_capnp::car_control::h_u_d_control::{AudibleAlert, VisualAlert},
    log_capnp::{
        selfdrive_state::{AlertSize, AlertStatus},
        LaneChangeState,
    },
};
use openpilot_messaging::{
    parallax::{grid8_wire_mode, Session},
    state::State,
};

#[cfg(test)]
mod tests;

const MAX_AGE: f64 = 0.15;
const LANE_CHANGE_SPEED_MIN: f64 = 30. / 3.6; // desire_lib/constants.py

fn fresh(sm: &State, service: &str, now: f64) -> bool {
    sm.topic(service).is_ok_and(|topic| {
        topic.fresh(now, MAX_AGE)
            && ((now * 1e9).round() as u64)
                .checked_sub(topic.log_mono_time)
                .is_some_and(|age| age <= (MAX_AGE * 1e9) as u64)
    })
}

/// controlsState has no parallaxSteeringActive here. controlsd uses the PX
/// curvature exactly when it admitted the proposal (actuators.parallaxActive),
/// lateral control is on and the proposal steers, i.e. wire mode 2 outside a
/// lane change (controlsd Parallax::steering_curvature). The longitudinal-only
/// mode 1 and sections 4 and 5 are admitted without steering.
fn steering(sm: &State) -> Option<bool> {
    let control = messages::car_control(sm).ok()?;
    let model = messages::model(sm).ok()?;
    let action = model.get_action().ok()?;
    Some(
        control.get_lat_active()
            && control.get_actuators().ok()?.get_parallax_active()
            && Session::read(model).is_some()
            && !model.get_parallax_head().ok()?.is_empty()
            && grid8_wire_mode(action.get_parallax_mode(), action.get_parallax_section())
                == Some(2)
            // A missing meta reads as Off.
            && model.has_meta()
            && model.get_meta().ok()?.get_lane_change_state() == Ok(LaneChangeState::Off),
    )
}

/// Only for an empty selfdrived alert. Never kept once a condition ends.
pub(super) fn acknowledgment(sm: &State, now: f64) -> Option<Alert> {
    let car = messages::car_state(sm).ok()?;
    let left = car.get_left_blinker();
    if left == car.get_right_blinker() {
        return None;
    }
    let ss = messages::selfdrive_state(sm).ok()?;
    if !ss.get_active()
        || !ss.get_enabled()
        || ss.get_alert_size() != Ok(AlertSize::None)
        || !ss.get_alert_type().ok()?.is_empty()
        || ss.get_alert_hud_visual() != Ok(VisualAlert::None)
        || ss.get_alert_sound() != Ok(AudibleAlert::None)
        || !steering(sm)?
        || ![
            "selfdriveState",
            "controlsState",
            "carControl",
            "carState",
            "modelV2",
        ]
        .iter()
        .all(|service| fresh(sm, service, now))
    {
        return None;
    }
    let blindspot = if left {
        car.get_left_blindspot()
    } else {
        car.get_right_blindspot()
    };
    let (text1, status, alert_type) =
        if blindspot && f64::from(car.get_v_ego()) >= LANE_CHANGE_SPEED_MIN {
            // The compact text and layout of the existing laneChangeBlocked.
            (
                "Car in Blindspot",
                AlertStatus::UserPrompt,
                "laneChangeBlocked/warning",
            )
        } else if left {
            (
                "Blinker seen",
                AlertStatus::Normal,
                "parallaxBlinkerLeft/warning",
            )
        } else {
            (
                "Blinker seen",
                AlertStatus::Normal,
                "parallaxBlinkerRight/warning",
            )
        };
    Some(Alert {
        text1: text1.into(),
        size: AlertSize::Small.into(),
        status: status.into(),
        alert_type: alert_type.into(),
        ..Alert::default()
    })
}
