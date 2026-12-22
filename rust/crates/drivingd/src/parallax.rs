//! The policy receives only synchronized, calibrated wide-camera samples.
//! Mode 0 warms its history without authorizing a proposal.
use crate::bus::Inputs;
use openpilot_cereal::{
    car_capnp::{car_control, car_state},
    log_capnp::live_calibration_data,
};
use openpilot_jetlink::parallax::Motion;
use openpilot_messaging::{parallax::grid8_wire_mode, state::State};
use openpilot_modeld::camera::FrameMeta;

/// Keep the local selection until publication. Different auto sections
/// have the same wire mode and cannot be distinguished by the reply alone.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Request {
    pub mode: u8,
    pub section: u8,
    pub connection: u64,
}

impl Request {
    pub fn new(mode: u8, car: car_state::Reader<'_>) -> Self {
        let connection = car.get_parallax_connection();
        let section = if mode == 3 && connection != 0 {
            car.get_parallax_auto_state()
        } else {
            0
        };
        Self {
            mode,
            section,
            connection,
        }
    }

    pub fn wire_mode(self) -> Option<u8> {
        if self.connection == 0 {
            return None;
        }
        grid8_wire_mode(self.mode, self.section)
    }
}

pub fn motion(
    sm: &State,
    inputs: &Inputs<'_>,
    main: FrameMeta,
    wide: FrameMeta,
    now: f64,
    mode: u8,
    r2: bool,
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
    sample(inputs.car, inputs.control, main, mode, r2)
}

fn sample(
    cs: car_state::Reader<'_>,
    cc: car_control::Reader<'_>,
    main: FrameMeta,
    mode: u8,
    r2: bool,
) -> Option<Motion> {
    use car_state::GearShifter::{Drive, Neutral, Park, Reverse};
    let driving = match cs.get_gear_shifter().ok()? {
        Drive => true,
        Park | Neutral | Reverse if r2 => false,
        _ => return None,
    };
    let mut speed = cs.get_v_ego();
    // Grid8 takes a nonnegative speed. Never turn reverse motion into a
    // forward driving request, even with stale enabled/longActive bits.
    if !driving && speed.is_finite() {
        speed = speed.max(0.);
    }
    if (-0.002..0.).contains(&speed) && cs.get_standstill() && cs.get_v_ego_raw() == 0. {
        speed = 0.;
    }
    let curvature = cc.get_current_curvature();
    if !cs.get_can_valid()
        || cs.get_can_timeout()
        || !speed.is_finite()
        || speed < 0.
        || !curvature.is_finite()
    {
        return None;
    }
    let selected = match mode {
        0 => false, // Independent NOO motion, never a PX request.
        1 | 2 => cs.get_carrot_cruise() == 1 && cs.get_parallax_auto_state() == 0,
        3 => {
            cs.get_carrot_cruise() == 0
                && grid8_wire_mode(mode, cs.get_parallax_auto_state()).is_some()
        }
        _ => return None,
    };
    let requested = selected && control_allowed(cs, cc);
    Some(Motion {
        mode: if requested { mode } else { 0 },
        speed,
        curvature,
        left: cs.get_left_blinker(),
        right: cs.get_right_blinker(),
        left_blindspot: cs.get_left_blindspot(),
        right_blindspot: cs.get_right_blindspot(),
        frame: main.frame_id,
        eof: main.timestamp_eof,
    })
}

/// Shared by PX selection and the independent r2 NOO route/readout.
pub fn control_allowed(cs: car_state::Reader<'_>, cc: car_control::Reader<'_>) -> bool {
    cs.get_can_valid()
        && !cs.get_can_timeout()
        && cs.get_gear_shifter() == Ok(car_state::GearShifter::Drive)
        && cc.get_enabled()
        && cc.get_long_active()
        && !cs.get_gas_pressed()
        && !cs.get_brake_pressed()
        && !cs.get_steering_pressed()
        && cs.get_soft_hold_active() == 0
        && !cs.get_brake_hold_active()
        && !cs.get_parking_brake()
        && !cs.get_cruise_cancel_state()
        && cs.get_activate_cruise() >= 0
        && cs.get_button_events().is_ok_and(|buttons| {
            buttons.iter().all(|button| {
                button
                    .get_type()
                    .is_ok_and(|t| t != car_state::button_event::Type::Cancel)
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use capnp::message::Builder;

    #[test]
    fn validated_car_state_passes_both_blindspots_independently_of_blinkers() {
        let mut car = Builder::new_default();
        let mut control = Builder::new_default();
        let mut cs = car.init_root::<car_state::Builder>();
        let cc = control.init_root::<car_control::Builder>();
        cs.set_gear_shifter(car_state::GearShifter::Drive);
        cs.set_can_valid(true);
        for bits in 0u8..16 {
            cs.set_left_blinker(bits & 1 != 0);
            cs.set_right_blinker(bits & 2 != 0);
            cs.set_left_blindspot(bits & 4 != 0);
            cs.set_right_blindspot(bits & 8 != 0);
            let m = sample(
                cs.reborrow_as_reader(),
                cc.reborrow_as_reader(),
                FrameMeta::default(),
                2,
                false,
            )
            .unwrap();
            assert_eq!((m.left, m.right), (bits & 1 != 0, bits & 2 != 0));
            assert_eq!(
                (m.left_blindspot, m.right_blindspot),
                (bits & 4 != 0, bits & 8 != 0)
            );
            assert_eq!(m.mode, 0);
        }
        cs.set_can_timeout(true);
        assert!(sample(
            cs.into_reader(),
            cc.into_reader(),
            FrameMeta::default(),
            2,
            false
        )
        .is_none());
    }

    #[test]
    fn grid8_sends_the_actual_wire_mode_and_keeps_the_requesting_section() {
        let mut car = Builder::new_default();
        let mut control = Builder::new_default();
        let mut cs = car.init_root::<car_state::Builder>();
        let mut cc = control.init_root::<car_control::Builder>();
        cs.set_gear_shifter(car_state::GearShifter::Drive);
        cs.set_can_valid(true);
        cs.set_parallax_connection(77);
        cc.set_enabled(true);
        cc.set_long_active(true);
        for (section, wire) in [
            (0, 0),
            (1, 2),
            (2, 0),
            (3, 2),
            (4, 1),
            (5, 1),
            (6, 0),
            (7, 0),
        ] {
            cs.set_parallax_auto_state(section);
            let car = cs.reborrow_as_reader();
            let motion =
                sample(car, cc.reborrow_as_reader(), FrameMeta::default(), 3, false).unwrap();
            let request = Request::new(motion.mode, car);
            assert_eq!(request.wire_mode().unwrap_or(0), wire);
            if wire != 0 {
                assert_eq!(
                    (request.mode, request.section, request.connection),
                    (3, section, 77)
                );
            }
        }
        cs.set_parallax_auto_state(1);
        cs.reborrow()
            .init_button_events(1)
            .get(0)
            .set_type(car_state::button_event::Type::Cancel);
        assert_eq!(
            sample(
                cs.into_reader(),
                cc.into_reader(),
                FrameMeta::default(),
                3,
                false
            )
            .unwrap()
            .mode,
            0
        );
    }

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
                3,
                false,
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

    #[test]
    fn r2_observes_park_neutral_reverse_without_a_policy_request() {
        use car_state::GearShifter::{Drive, Neutral, Park, Reverse, Unknown};
        let mut car = Builder::new_default();
        let mut control = Builder::new_default();
        let mut cs = car.init_root::<car_state::Builder>();
        let mut cc = control.init_root::<car_control::Builder>();
        cs.set_can_valid(true);
        cs.set_parallax_connection(17);
        cc.set_enabled(true);
        cc.set_long_active(true);
        let frame = FrameMeta {
            frame_id: 42,
            timestamp_eof: 1234,
            ..Default::default()
        };
        let query = |cs: &car_state::Builder<'_>, mode, r2| {
            sample(
                cs.reborrow_as_reader(),
                cc.reborrow_as_reader(),
                frame,
                mode,
                r2,
            )
        };
        for mode in 0..=3 {
            cs.set_carrot_cruise(if mode == 3 { 0 } else { 1 });
            cs.set_parallax_auto_state(if mode == 3 { 1 } else { 0 });
            for gear in [Park, Reverse, Neutral, Drive] {
                cs.set_gear_shifter(gear);
                cs.set_v_ego(if gear == Reverse { -1.5 } else { 0. });
                let m = query(&cs, mode, true).unwrap();
                assert_eq!(
                    control_allowed(cs.reborrow_as_reader(), cc.reborrow_as_reader()),
                    gear == Drive
                );
                assert_eq!((m.frame, m.eof, m.speed), (42, 1234, 0.));
                if gear == Drive {
                    assert_eq!(m.mode, mode);
                } else {
                    assert!(query(&cs, mode, false).is_none());
                    assert_eq!(m.mode, 0);
                    assert!(Request::new(m.mode, cs.reborrow_as_reader())
                        .wire_mode()
                        .is_none());
                }
            }
        }
        cs.set_gear_shifter(Unknown);
        assert!(query(&cs, 3, true).is_none());
        cs.set_gear_shifter(Park);
        cs.set_v_ego(f32::NEG_INFINITY);
        assert!(query(&cs, 3, true).is_none());
        cs.set_v_ego(0.);
        cs.set_can_timeout(true);
        assert!(query(&cs, 3, true).is_none());
    }

    #[test]
    fn manual_policy_requires_carrot_cruise_and_normal_control_permissions() {
        let mut car = Builder::new_default();
        let mut control = Builder::new_default();
        let mut cs = car.init_root::<car_state::Builder>();
        let mut cc = control.init_root::<car_control::Builder>();
        cs.set_gear_shifter(car_state::GearShifter::Drive);
        cs.set_can_valid(true);
        cc.set_enabled(true);
        cc.set_long_active(true);
        let query = |car: &car_state::Builder<'_>, control: &car_control::Builder<'_>, mode| {
            sample(
                car.reborrow_as_reader(),
                control.reborrow_as_reader(),
                FrameMeta::default(),
                mode,
                false,
            )
            .map(|motion| motion.mode)
        };
        for mode in [1, 2] {
            cs.set_carrot_cruise(0);
            assert_eq!(query(&cs, &cc, mode), Some(0));
            cs.set_carrot_cruise(1);
            assert_eq!(query(&cs, &cc, mode), Some(mode));
            assert_eq!(query(&cs, &cc, 3), Some(0));
            cs.set_parallax_auto_state(1);
            assert_eq!(query(&cs, &cc, mode), Some(0));
            cs.set_parallax_auto_state(0);
            cs.set_cruise_cancel_state(true);
            assert_eq!(query(&cs, &cc, mode), Some(0));
            cs.set_cruise_cancel_state(false);
            cc.set_long_active(false);
            assert_eq!(query(&cs, &cc, mode), Some(0));
            cc.set_long_active(true);
        }
        assert_eq!(query(&cs, &cc, 0), Some(0));
        assert_eq!(query(&cs, &cc, 4), None);
        for flag in 0..5 {
            cs.set_gas_pressed(flag == 0);
            cs.set_brake_pressed(flag == 1);
            cs.set_steering_pressed(flag == 2);
            cc.set_enabled(flag != 3);
            cc.set_long_active(flag != 4);
            assert!(!control_allowed(
                cs.reborrow_as_reader(),
                cc.reborrow_as_reader()
            ));
            assert_eq!(query(&cs, &cc, 2), Some(0));
        }
    }
}
