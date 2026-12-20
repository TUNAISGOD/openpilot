//! The policy receives only synchronized, calibrated wide-camera samples.
//! Mode 0 warms its history without authorizing a proposal.
use crate::bus::Inputs;
use openpilot_cereal::{
    car_capnp::{car_control, car_state},
    log_capnp::live_calibration_data,
};
use openpilot_jetlink::parallax::Motion;
use openpilot_messaging::state::State;
use openpilot_modeld::camera::FrameMeta;

pub fn motion(
    sm: &State,
    inputs: &Inputs<'_>,
    main: FrameMeta,
    wide: FrameMeta,
    now: f64,
) -> Option<Motion> {
    // controlsState.curvature and carControl.currentCurvature are written
    // from the same measured curvature on each controlsd tick.
    let now_ns = (now * 1e9).round() as u64;
    for (name, limit) in [
        ("carState", 0.15),
        ("carControl", 0.15),
        ("liveCalibration", 2.),
    ] {
        let topic = sm.topic(name).ok()?;
        if !topic.fresh(now, limit)
            || topic.log_mono_time == 0
            || now_ns.checked_sub(topic.log_mono_time)? >= (limit * 1e9) as u64
        {
            return None;
        }
    }
    if inputs.calibration.get_cal_status() != Ok(live_calibration_data::Status::Calibrated)
        || main.timestamp_sof.abs_diff(wide.timestamp_sof) > 10_000_000
    {
        return None;
    }
    sample(inputs.car, inputs.control, main)
}

fn sample(
    cs: car_state::Reader<'_>,
    cc: car_control::Reader<'_>,
    main: FrameMeta,
) -> Option<Motion> {
    let mut speed = cs.get_v_ego();
    if (-0.002..0.).contains(&speed) && cs.get_standstill() && cs.get_v_ego_raw() == 0. {
        speed = 0.;
    }
    let curvature = cc.get_current_curvature();
    if !cs.get_can_valid()
        || cs.get_can_timeout()
        || cs.get_gear_shifter().ok()? != car_state::GearShifter::Drive
        || !speed.is_finite()
        || speed < 0.
        || !curvature.is_finite()
    {
        return None;
    }
    let requested = cs.get_parallax_auto_state() == 1
        && cc.get_enabled()
        && cc.get_long_active()
        && !cs.get_gas_pressed()
        && !cs.get_brake_pressed()
        && !cs.get_steering_pressed()
        && cs.get_soft_hold_active() == 0
        && !cs.get_brake_hold_active()
        && !cs.get_parking_brake()
        && !cs.get_cruise_cancel_state()
        && cs.get_activate_cruise() >= 0;
    Some(Motion {
        mode: if requested { 3 } else { 0 },
        speed,
        curvature,
        left: cs.get_left_blinker(),
        right: cs.get_right_blinker(),
        frame: main.frame_id,
        eof: main.timestamp_eof,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use capnp::message::Builder;

    #[test]
    fn history_is_separate_from_active_requests_and_invalid_samples() {
        let mut car = Builder::new_default();
        let mut control = Builder::new_default();
        let mut cs = car.init_root::<car_state::Builder>();
        let mut cc = control.init_root::<car_control::Builder>();
        cs.set_gear_shifter(car_state::GearShifter::Drive);
        cs.set_can_valid(true);
        cc.set_enabled(true);
        cc.set_long_active(true);
        let frame = FrameMeta {
            frame_id: 42,
            timestamp_eof: 1234,
            ..Default::default()
        };
        let query = |car: &car_state::Builder<'_>, control: &car_control::Builder<'_>| {
            sample(
                car.reborrow_as_reader(),
                control.reborrow_as_reader(),
                frame,
            )
        };
        for (state, mode) in [(0, 0), (2, 0), (1, 3)] {
            cs.set_parallax_auto_state(state);
            let motion = query(&cs, &cc).unwrap();
            assert_eq!((motion.mode, motion.frame, motion.eof), (mode, 42, 1234));
        }
        cs.set_steering_pressed(true);
        assert_eq!(query(&cs, &cc).unwrap().mode, 0);
        cs.set_steering_pressed(false);
        cc.set_long_active(false);
        assert_eq!(query(&cs, &cc).unwrap().mode, 0);
        cc.set_long_active(true);
        cs.set_v_ego(-0.001);
        assert!(query(&cs, &cc).is_none());
        cs.set_standstill(true);
        assert_eq!(query(&cs, &cc).unwrap().speed, 0.);
        cs.set_v_ego_raw(0.1);
        assert!(query(&cs, &cc).is_none());
        cs.set_v_ego(0.);
        cc.set_current_curvature(f32::NAN);
        assert!(query(&cs, &cc).is_none());
        cc.set_current_curvature(0.);
        cs.set_gear_shifter(car_state::GearShifter::Reverse);
        assert!(query(&cs, &cc).is_none());
    }
}
