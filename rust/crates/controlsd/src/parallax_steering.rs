//! When an admitted PX request may steer (carrot-wip b90ea9e312,
//! controls/lib/parallax_steering.py). It yields to the driver's hands, a
//! lane change and the unwinding after a turn. The longitudinal channel is
//! not affected. Positive curvature points right.
use crate::inputs::{Inputs, Noo, Parallax};

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Steering {
    turn: f64,
    exit_until: f64,
    hold_until: f64,
}

impl Steering {
    /// The request that steers this tick. None hands steering back to the
    /// target `Model::steering_targets` gives without PX.
    pub(crate) fn select(
        &mut self,
        input: &Inputs,
        lateral: bool,
        admitted: Option<Parallax>,
        noo: Option<Noo>,
        measured: f64,
    ) -> Option<Parallax> {
        let (now, model) = (input.now, &input.model);
        if !lateral {
            *self = Self::default();
            return None;
        }
        // Observed even while the request is refused: a turn desire can end
        // several seconds before the wheel unwinds.
        let turning = model.turn != 0;
        if turning {
            self.turn = f64::from(model.turn);
            self.exit_until = now + 6.;
        }
        if input.car.steering_pressed || model.lane_changing {
            // Bridge short gaps in steeringPressed and the end of a lane change.
            self.hold_until = self.hold_until.max(now + 0.75);
        }
        let px = admitted.filter(|p| p.steering_curvature(model.lane_change).is_some())?;
        let (base, direct) = model.steering_targets(admitted, noo, measured);
        // A renewed request into the old turn is refused once the normal
        // path is straight or points the other way.
        if !turning
            && now < self.exit_until
            && self.turn * base <= 0.
            && direct.is_some_and(|k| self.turn * k > 0.003)
        {
            self.hold_until = self.hold_until.max(self.exit_until);
        }
        (now >= self.hold_until).then_some(px)
    }
}

/// The curvature to aim at: small highway corrections through a 100 ms
/// filter, faded out before bends. A large new request and every other case
/// go straight through.
pub(crate) fn target(input: &Inputs, raw: f64, previous: f64, dt: f64) -> f64 {
    let (car, model) = (&input.car, &input.model);
    let slow = !car.speed.is_finite() || car.speed <= 20.;
    if slow || car.blinker || model.lane_change || model.desire_requested {
        return raw;
    }
    let accel = raw.abs().max(previous.abs()) * car.speed * car.speed;
    let weight = 1f64
        .min((car.speed - 20.) / 2.)
        .min((0.8 - accel).max(0.) / 0.4);
    raw + weight * (-dt / 0.1).exp() * (previous - raw)
}

#[cfg(test)]
mod tests {
    use super::*;
    use openpilot_messaging::parallax::NooValidity;

    fn sample(mode: u8, section: u8) -> Inputs {
        let mut input = Inputs {
            now: 100.,
            ..Inputs::default()
        };
        input.car.speed = 10.;
        input.model.parallax = Some(Parallax {
            mode,
            section,
            connection: 7,
            acceleration: -0.4,
            curvature: 0.01,
            stop: false,
            timestamp_eof: 1,
        });
        input
    }

    fn steers(s: &mut Steering, i: &Inputs) -> bool {
        s.select(i, true, i.model.parallax, i.model.noo, 0.)
            .is_some()
    }

    #[test]
    fn parallax_steering_yields_to_the_driver_and_after_a_turn() {
        for turn in [1, -1] {
            let mut i = sample(2, 0);
            i.model.parallax.as_mut().unwrap().curvature *= f64::from(turn);
            let mut s = Steering::default();
            assert!(steers(&mut s, &i));
            assert!(s.select(&i, false, i.model.parallax, None, 0.).is_none());
            // The driver's hands, then 0.75 s more.
            i.car.steering_pressed = true;
            assert!(!steers(&mut s, &i));
            i.car.steering_pressed = false;
            i.now += 0.7;
            assert!(!steers(&mut s, &i));
            i.now += 0.1;
            assert!(steers(&mut s, &i));
            // A turn ends; the path is straight again and PX still asks for
            // the same side: held until 6 s after the turn.
            i.model.turn = turn;
            assert!(steers(&mut s, &i));
            let end = i.now;
            i.model.turn = 0;
            i.now += 1.;
            assert!(!steers(&mut s, &i));
            i.now = end + 6.;
            assert!(steers(&mut s, &i));
        }
    }

    #[test]
    fn a_request_that_agrees_with_the_path_after_a_turn_keeps_steering() {
        let mut i = sample(2, 0);
        let mut s = Steering::default();
        i.model.turn = 1;
        assert!(steers(&mut s, &i));
        i.model.turn = 0;
        i.now += 0.5;
        i.model.desired_curvature = 0.004; // still turning right
        assert!(steers(&mut s, &i));
        i.model.desired_curvature = -0.001;
        i.model.parallax.as_mut().unwrap().curvature = 0.002; // already small
        assert!(steers(&mut s, &i));
        // With NOO, its base and its selected steering are compared.
        i.model.noo = Some(Noo {
            connection: 7,
            curvature: 0.004,
            steering: Some(0.01),
            timestamp_eof: 1,
        });
        assert!(steers(&mut s, &i));
        i.model.noo.as_mut().unwrap().curvature = 0.;
        assert!(!steers(&mut s, &i));
    }

    #[test]
    fn a_lane_change_and_its_end_use_the_ordinary_path_in_both_steering_modes() {
        for (mode, section) in [(2, 0), (3, 1), (3, 3)] {
            let mut i = sample(mode, section);
            let mut s = Steering::default();
            assert!(steers(&mut s, &i));
            // Waiting for the lane change: mode 3 still follows its section.
            i.model.lane_change = true;
            assert_eq!(steers(&mut s, &i), mode == 3);
            i.model.lane_changing = true;
            assert!(!steers(&mut s, &i));
            i.model.lane_change = false;
            i.model.lane_changing = false;
            i.now += 0.7;
            assert!(!steers(&mut s, &i));
            i.now += 0.1;
            assert!(steers(&mut s, &i));
        }
    }

    #[test]
    fn modes_without_px_steering_and_the_noo_base_are_left_alone() {
        for (mode, section) in [(1, 0), (3, 4), (3, 5)] {
            assert!(!steers(&mut Steering::default(), &sample(mode, section)));
        }
        // CarrotCruiseMode 0, JetlinkMode 0 or a native model: no request.
        let mut i = sample(2, 0);
        i.model.parallax = None;
        i.model.noo = Some(Noo {
            connection: 7,
            curvature: 0.004,
            steering: None,
            timestamp_eof: 1,
        });
        i.car.steering_pressed = true;
        assert!(!steers(&mut Steering::default(), &i));
        assert_eq!(
            i.model.steering_targets(None, i.model.noo, 0.),
            (0.004, None)
        );
        // A yield on a revoked map falls back to the measured curvature.
        i.model.noo = None;
        i.model.noo_map = Some(NooValidity::default());
        assert_eq!(
            i.model.steering_targets(None, None, -0.008),
            (-0.008, Some(-0.008))
        );
    }

    #[test]
    fn small_highway_corrections_are_smoothed_and_bends_are_not() {
        let mut i = sample(2, 0);
        i.car.speed = 30.;
        let smoothed = target(&i, 0.0002, 0., 0.01);
        assert!(smoothed > 0. && smoothed < 0.0002 * 0.2);
        // 0.002 1/m at 30 m/s is 1.8 m/s2: a bend, straight through.
        assert_eq!(target(&i, 0.002, 0., 0.01), 0.002);
        let direct: &[fn(&mut Inputs)] = &[
            |i| i.car.blinker = true,
            |i| i.model.lane_change = true,
            |i| i.model.desire_requested = true,
            |i| i.car.speed = 20.,
            |i| i.car.speed = f64::NAN,
            |i| i.car.speed = f64::INFINITY,
        ];
        for change in direct {
            let mut i = sample(2, 0);
            i.car.speed = 30.;
            change(&mut i);
            assert_eq!(target(&i, 0.0002, 0., 0.01), 0.0002);
        }
    }
}
