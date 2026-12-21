//! Compass bearing for the stock navigation panel only. The route and camera
//! positions always stay on mapsd's original timeline.

pub const INPUT_AGE: f64 = 0.2;
const STRAIGHT_RATE: f64 = 2.;
const ACQUIRE_SPEED: f64 = 2.8;
const ACQUIRE_TIME: f64 = 2.;
const ACQUIRE_ERROR: f64 = 12.;
const STRAIGHT_SPEED: f64 = 5.;
const STRAIGHT_TIME: f64 = 4.;
const HOLD_TIME: f64 = 0.75;
const FALLBACK_RATE: f64 = 24.;
const CORRECTION_RATE: f64 = 6.;

pub fn normalize(angle: f64) -> f64 {
    // A negative fraction below half an ulp can round up to exactly 360.
    let wrapped = angle.rem_euclid(360.);
    if wrapped == 360. {
        0.
    } else {
        wrapped
    }
}

pub fn difference(to: f64, from: f64) -> f64 {
    (to - from + 180.).rem_euclid(360.) - 180.
}

fn fresh(now: f64, at: f64) -> bool {
    at > 0. && (0. ..=INPUT_AGE).contains(&(now - at))
}

#[derive(Default)]
pub struct StockHeading {
    shown: Option<f64>,
    rendered: Option<f64>,
    motion_at: f64,
    moving_since: Option<f64>,
    yaw_at: f64,
    previous_rate: Option<f64>,
    acquire_since: Option<f64>,
    straight_since: Option<f64>,
    saw_vehicle: bool,
    anchored: bool,
}

impl StockHeading {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn interrupt(&mut self) {
        self.previous_rate = None;
        self.acquire_since = None;
        self.straight_since = None;
    }

    /// A north-up locator dot did not contain a previous course.
    pub fn first_course(&mut self, course: f64) {
        if !self.saw_vehicle && course.is_finite() {
            self.shown = Some(normalize(course));
        }
    }

    fn sample(&mut self, shown: &mut f64, at: f64, rate: f64, speed: f64, course: Option<f64>) {
        let elapsed = at - self.yaw_at;
        if elapsed > INPUT_AGE {
            self.interrupt();
        }
        self.yaw_at = at;
        if let Some(previous) = self.previous_rate.replace(rate) {
            if self.anchored {
                let turn = (previous + rate) * 0.5 * elapsed;
                *shown += turn.clamp(-4.5, 4.5);
            }
        }
        if rate.abs() >= STRAIGHT_RATE {
            self.acquire_since = None;
            self.straight_since = None;
            return;
        }
        // At a slow approach, start following yaw from the displayed angle
        // only when the checked course agrees. Acquisition never sets an angle.
        if !self.anchored && speed >= ACQUIRE_SPEED {
            let since = *self.acquire_since.get_or_insert(at);
            if at - since >= ACQUIRE_TIME
                && course.is_some_and(|v| difference(v, *shown).abs() <= ACQUIRE_ERROR)
            {
                self.anchored = true;
            }
        }
        if speed >= STRAIGHT_SPEED {
            let since = *self.straight_since.get_or_insert(at);
            if let Some(course) = course.filter(|_| at - since >= STRAIGHT_TIME) {
                self.anchored = true;
                // Two-second pull after four seconds of steady motion. No
                // accumulated correction when the course disappears.
                let correction = difference(course, *shown) / 2.;
                *shown += correction.clamp(-CORRECTION_RATE, CORRECTION_RATE) * elapsed.min(0.1);
            }
        }
    }

    /// Called once per visible stock frame. Times are monotonic seconds.
    /// `camera` is the existing interpolated bearing. Only a checked stock
    /// course can be `vehicle`. Motion is forward speed (m/s); yaw is device
    /// Z (degrees/s, right positive). Both carry the original event time.
    pub fn update(
        &mut self,
        now: f64,
        camera: f64,
        vehicle: Option<f64>,
        motion: Option<(f64, f64)>,
        yaw: Option<(f64, f64)>,
    ) -> f64 {
        if !camera.is_finite() {
            self.interrupt();
            return self.shown.unwrap_or_default();
        }
        let mut shown = self.shown.unwrap_or_else(|| normalize(camera));
        if !now.is_finite() || self.rendered.is_some_and(|last| now <= last) {
            return shown;
        }
        let dt = now - self.rendered.replace(now).unwrap_or(now);
        let motion = motion.filter(|&(at, speed)| {
            fresh(now, at) && at >= self.motion_at && (0.5..=90.).contains(&speed)
        });
        let vehicle = vehicle.filter(|v| (0. ..=360.).contains(v));
        self.saw_vehicle |= motion.is_some() && vehicle.is_some();
        if !self.saw_vehicle {
            // Device-only or unheaded stock cameras retain their original
            // rotation. If moving, still measure the straight approach.
            shown = normalize(camera);
        }
        self.shown = Some(shown);
        let Some((at, speed)) = motion else {
            // Includes standstill, reverse, stale carState and a held last fix.
            self.moving_since = None;
            self.interrupt();
            return shown;
        };
        if dt > INPUT_AGE || at - self.motion_at > INPUT_AGE {
            self.interrupt();
        }
        self.motion_at = at;
        if speed < ACQUIRE_SPEED {
            self.acquire_since = None;
        }
        if speed < STRAIGHT_SPEED {
            self.straight_since = None;
        }
        let yaw =
            yaw.filter(|&(at, rate)| fresh(now, at) && at >= self.yaw_at && rate.abs() <= 90.);
        let moving_since = *self.moving_since.get_or_insert(now);
        if now - self.yaw_at.max(moving_since) > HOLD_TIME {
            // A sustained moving outage needs a new straight approach.
            self.anchored = false;
        }
        if let Some((at, rate)) = yaw {
            if at > self.yaw_at {
                self.sample(&mut shown, at, rate, speed, vehicle);
            }
        } else {
            self.interrupt();
        }
        if !self.anchored {
            // Before acquisition (or after a long outage) the stock camera
            // may have a device or derived course rather than a vehicle fix.
            let limit = FALLBACK_RATE * dt.min(0.1);
            shown += difference(camera, shown).clamp(-limit, limit);
        }
        shown = normalize(shown);
        self.shown = Some(shown);
        shown
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tick(h: &mut StockHeading, now: f64, camera: f64, speed: f64, rate: f64) -> f64 {
        h.update(
            now,
            camera,
            Some(camera),
            Some((now, speed)),
            Some((now, rate)),
        )
    }

    fn anchored(camera: f64) -> StockHeading {
        let mut h = StockHeading::default();
        for i in 0..=100 {
            tick(&mut h, 5. + i as f64 / 20., camera, 10., 0.);
        }
        assert!(h.anchored);
        h
    }

    #[test]
    fn acquisition_keeps_the_shown_angle_and_correction_needs_a_faster_straight() {
        let mut h = StockHeading::default();
        assert_eq!(h.update(0.7, 95., None, None, None), 95.);
        assert_eq!(h.update(0.8, 0., None, None, None), 0.);
        for i in 0..40 {
            let t = 1. + i as f64 / 20.;
            let camera = i as f64;
            // Device-only stock cameras still follow their own course.
            assert_eq!(
                h.update(t, camera, None, Some((t, 3.)), Some((t, 0.))),
                camera
            );
        }
        assert!(!h.anchored);
        assert_eq!(tick(&mut h, 3., 48., 3., 0.), 39.);
        assert!(h.anchored);
        for i in 1..=100 {
            assert_eq!(tick(&mut h, 3. + i as f64 / 20., 48., 3., 0.), 39.);
        }
        for i in 1..=80 {
            assert_eq!(tick(&mut h, 8. + i as f64 / 20., 48., 7., 0.), 39.);
        }
        assert!((39. ..39.3).contains(&tick(&mut h, 12.05, 48., 7., 0.)));
    }

    #[test]
    fn parked_time_never_qualifies_and_bias_cannot_rotate_a_stopped_car() {
        let mut h = StockHeading::default();
        for i in 0..200 {
            assert_eq!(tick(&mut h, 1. + i as f64 / 20., 20., 0.1, 1.5), 20.);
        }
        tick(&mut h, 11., 20., 8., 0.);
        assert!(!h.anchored);
        let mut h = anchored(20.);
        for i in 1..=400 {
            assert_eq!(tick(&mut h, 10. + i as f64 / 20., 135., 0., 1.5), 20.);
        }
        for i in 1..=80 {
            assert_eq!(tick(&mut h, 30. + i as f64 / 20., 135., 8., 0.), 20.);
        }
        assert!((20. ..=20.301).contains(&tick(&mut h, 34.05, 135., 8., 0.)));
    }

    #[test]
    fn left_and_right_turns_cross_north_and_ignore_a_lagging_course() {
        assert_eq!(normalize(-f64::EPSILON), 0.);
        let mut cold = StockHeading::default();
        assert_eq!(cold.update(1., -f64::EPSILON, None, None, None), 0.);
        for (start, sign) in [(359., 1.), (1., -1.)] {
            let mut h = anchored(start);
            let mut previous = start;
            for i in 1..=100 {
                let shown = tick(&mut h, 10. + i as f64 / 20., start, 8., sign * 18.);
                assert!((0. ..360.).contains(&shown));
                assert!((0. ..=0.901).contains(&(sign * difference(shown, previous))));
                previous = shown;
            }
            for i in 1..=60 {
                let shown = tick(&mut h, 15. + i as f64 / 20., start, 8., 0.);
                assert!((difference(shown, start) - sign * 90.).abs() < 1e-6);
            }
        }
    }

    #[test]
    fn yaw_dropout_holds_during_a_turn_and_never_integrates_the_gap() {
        let mut h = anchored(50.);
        for i in 1..=20 {
            tick(&mut h, 10. + i as f64 / 20., 50., 9., 30.);
        }
        let shown = h.shown.unwrap();
        for i in 1..=10 {
            let t = 11. + i as f64 / 20.;
            assert_eq!(h.update(t, 50., Some(50.), Some((t, 9.)), None), shown);
        }
        assert_eq!(tick(&mut h, 11.51, 50., 9., 30.), shown);
        assert!((tick(&mut h, 11.56, 50., 9., 30.) - shown - 1.5).abs() < 1e-6);
        let prior = h.shown.unwrap();
        assert_eq!(tick(&mut h, 12.07, 50., 9., 30.), prior);
    }

    #[test]
    fn longer_yaw_outage_slews_to_gps_and_gps_return_has_no_catch_up_step() {
        let mut h = anchored(359.);
        for i in 1..=16 {
            let t = 10. + i as f64 / 20.;
            h.update(t, 45., Some(45.), Some((t, 8.)), None);
        }
        let shown = h.shown.unwrap();
        assert!((difference(shown, 359.) - 1.2).abs() < 1e-6);
        assert!(!h.anchored);
        let resumed = tick(&mut h, 10.85, 45., 8., 0.);
        assert!((difference(resumed, shown) - 1.2).abs() < 1e-6);
        for i in 1..=45 {
            tick(&mut h, 10.85 + i as f64 / 20., 45., 8., 0.);
        }
        assert!(h.anchored);
        let mut h = anchored(359.);
        for i in 1..=60 {
            let t = 10. + i as f64 / 20.;
            assert_eq!(h.update(t, 0., None, Some((t, 8.)), Some((t, 0.))), 359.);
        }
        assert!((tick(&mut h, 13.05, 120., 8., 0.) - 359.3).abs() < 1e-6);
    }

    #[test]
    fn unanchored_fallback_keeps_following_a_real_device_course() {
        let mut h = StockHeading::default();
        tick(&mut h, 10., 90., 10., 0.);
        for i in 1..=10 {
            let t = 10. + i as f64 / 20.;
            let shown = h.update(t, 150., None, Some((t, 10.)), Some((t, 30.)));
            assert!((shown - (90. + i as f64 * 1.2)).abs() < 1e-6);
        }
        assert!(!h.anchored);
    }

    #[test]
    fn stale_future_invalid_and_repeated_inputs_do_not_advance_yaw() {
        let mut h = anchored(10.);
        for (t, motion, yaw) in [
            (10.02, (10.02, 10.), (10., 30.)),
            (10.03, (10.03, 10.), (9.99, 30.)),
            (10.04, (10.04, 10.), (10.1, 30.)),
            (10.05, (10.05, 10.), (10.05, f64::NAN)),
            (10.06, (10.06, 10.), (10.06, 400.)),
            (10.07, (10.07, 10.), (9., 30.)),
            (10.08, (10.01, 10.), (10.08, 30.)),
            (10.09, (9., 10.), (10.09, 30.)),
            (10.1, (10.1, f64::NAN), (10.1, 30.)),
        ] {
            assert_eq!(
                h.update(t, 10., Some(f64::NAN), Some(motion), Some(yaw)),
                10.
            );
        }
        assert_eq!(tick(&mut h, 10.15, 10., 10., 30.), 10.);
        assert!((tick(&mut h, 10.20, 10., 10., 30.) - 11.5).abs() < 1e-6);
        h.reset();
        assert_eq!(tick(&mut h, 10.25, 180., 10., 30.), 180.);
    }
}
