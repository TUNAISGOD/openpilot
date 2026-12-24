//! PX V4.2.0 highway assist (carrot-wip 97bd415, modeld/lane_assist.py).
//! Positive y and curvature point right. Update the fit and filter at 20 Hz,
//! but revoke a correction at the 100 Hz control rate.
use crate::inputs::{Inputs, Noo, Parallax};
use openpilot_cereal::log_capnp::model_data_v2;

const DT: f64 = 0.05;
const MIN_SPEED: f64 = 20.;
const FULL_SPEED: f64 = 22.;
const MIN_PROB: f64 = 0.5;
const FULL_PROB: f64 = 0.7;
const MAX_ACCEL: f64 = 0.3;
const BLINKER_HOLD: u8 = 60; // three seconds at 20 Hz
const FIT_POINTS: usize = 19; // X_IDXS <= 61 m, last point at 60.75 m

#[derive(Clone, Copy)]
pub struct Lane {
    offset: f64,
    heading: f64,
    width: f64,
    probability: f64,
}

impl Lane {
    /// Read only the two ego lines in the stock driving model. The PX scene
    /// is for display, and the control loop may have laneless centering off.
    pub(crate) fn read(model: model_data_v2::Reader<'_>) -> Option<Self> {
        let lines = model.get_lane_lines().ok()?;
        let probs = model.get_lane_line_probs().ok()?;
        if lines.len() != 4 || probs.len() != 4 {
            return None;
        }
        let (lp, rp) = (probs.get(1), probs.get(2));
        if !(0. ..=1.).contains(&lp) || !(0. ..=1.).contains(&rp) {
            return None;
        }
        let (left, right) = (lines.get(1), lines.get(2));
        let (lx, rx) = (left.get_x().ok()?, right.get_x().ok()?);
        let (ly, ry) = (left.get_y().ok()?, right.get_y().ok()?);
        if [lx, rx, ly, ry].iter().any(|p| p.len() != 33) {
            return None;
        }

        // Least squares y = offset + heading*x + bend*x². Eliminate the
        // intercept by centering the two regressors x and z = x². The fixed
        // model grid is full rank. Only offset and heading enter the error.
        let (mut sx, mut sz, mut sxz, mut szz) = (0., 0., 0., 0.);
        let (mut sy, mut sxy, mut szy) = (0., 0., 0.);
        let mut widths = [0.; FIT_POINTS];
        for i in 0..33 {
            let x = 0.1875 * f64::from(i * i); // 192 * (i / 32)²
            let (l, r) = (f64::from(ly.get(i)), f64::from(ry.get(i)));
            if f64::from(lx.get(i)) != x
                || f64::from(rx.get(i)) != x
                || !l.is_finite()
                || !r.is_finite()
            {
                return None;
            }
            if let Some(width) = widths.get_mut(i as usize) {
                *width = r - l;
                let y = (l + r) * 0.5;
                let z = x * x;
                sx += x;
                sz += z;
                sxz += x * z;
                szz += z * z;
                sy += y;
                sxy += x * y;
                szy += z * y;
            }
        }
        let n = FIT_POINTS as f64;
        let xx = sz - sx * sx / n;
        let xz = sxz - sx * sz / n;
        let zz = szz - sz * sz / n;
        let xy = sxy - sx * sy / n;
        let zy = szy - sz * sy / n;
        let det = xx * zz - xz * xz;
        let heading = (xy * zz - zy * xz) / det;
        let bend = (zy * xx - xy * xz) / det;
        widths.sort_unstable_by(f64::total_cmp);
        Some(Self {
            offset: (sy - heading * sx - bend * sz) / n,
            heading,
            width: widths[FIT_POINTS / 2],
            probability: f64::from(lp.max(rp)),
        })
    }
}

#[derive(Default)]
pub(crate) struct LaneAssist {
    last_frame: Option<(u64, u32)>,
    channel: Option<(u64, u8, u8, Option<u64>)>,
    hold: u8,
    weight: f64,
    accel: f64,
}

impl LaneAssist {
    // Do not forget a recent blinker or frame gap across a veto.
    pub(crate) fn reset(&mut self) {
        self.channel = None;
        self.weight = 0.;
        self.accel = 0.;
    }

    /// `on` is the driver's switch (`ParallaxLaneAssist`). Off, the
    /// correction fades out and the selected steering stays.
    pub(crate) fn steering_targets(
        &mut self,
        input: &Inputs,
        lateral: bool,
        admitted: Option<Parallax>,
        noo: Option<Noo>,
        measured: f64,
        on: bool,
    ) -> (f64, Option<f64>) {
        let m = &input.model;
        let car = &input.car;
        let targets = m.steering_targets(admitted, noo, measured);
        let frame = (input.model_time, m.frame_id);
        let new_frame = self.last_frame != Some(frame);
        if new_frame
            && self.last_frame.is_some_and(|(time, id)| {
                id.checked_add(1) != Some(m.frame_id)
                    || !matches!(input.model_time.checked_sub(time), Some(1..150_000_000))
            })
        {
            self.reset();
            self.hold = BLINKER_HOLD;
        }
        self.last_frame = (input.model_time != 0).then_some(frame);
        if car.blinker {
            self.hold = BLINKER_HOLD;
        }

        // The controller has checked the session, age, configured mode,
        // pedals, handoff and section. A lane change can still admit a mode
        // 3 maneuver, but never this assist. Require the separate PX channel
        // even if a revoked NOO prefix supplies a direct measured fallback.
        let eligible = lateral
            && input.model_fresh
            && input.model_time != 0
            && car.can_valid
            && !car.can_timeout
            && !car.steering_pressed
            && car.speed.is_finite()
            && !m.lane_change
            && m.noo_map.is_none_or(|v| v.key != 0)
            && (m.noo.is_none() || noo.is_some_and(|n| n.steering.is_some()));
        let Some((px, lane)) = admitted
            .filter(|p| eligible && p.steering_curvature(m.lane_change).is_some())
            .zip(m.parallax_lane)
        else {
            self.reset();
            return targets;
        };
        let channel = (px.connection, px.mode, px.section, m.noo_map.map(|v| v.key));
        if self.channel != Some(channel) {
            self.reset();
            self.channel = Some(channel);
        }
        if new_frame {
            self.update(lane, car.speed, on);
            if !car.blinker {
                self.hold = self.hold.saturating_sub(1);
            }
        }
        // Recompute the curvature bound with the current 100 Hz speed.
        let delta = self.weight * self.accel / car.speed.max(1.).powi(2);
        let (base, direct) = targets;
        (base, direct.map(|k| (k + delta).clamp(-0.2, 0.2)))
    }

    fn update(&mut self, lane: Lane, speed: f64, on: bool) {
        let mut target = 0.;
        let error = lane.offset + lane.heading * speed * 2.5;
        if on
            && self.hold == 0
            && speed > MIN_SPEED
            && error.is_finite()
            && lane.offset.abs() <= 1.5
            && (2.8..=4.5).contains(&lane.width)
            && lane.probability > MIN_PROB
        {
            target = ((speed - MIN_SPEED) / (FULL_SPEED - MIN_SPEED)).min(1.)
                * ((lane.probability - MIN_PROB) / (FULL_PROB - MIN_PROB)).min(1.);
            let accel = (0.3 * error).clamp(-MAX_ACCEL, MAX_ACCEL);
            self.accel += (accel - self.accel) * DT / (0.2 + DT);
        }
        let step = if target > self.weight {
            DT / 2.
        } else {
            DT / 0.5
        };
        self.weight = target.clamp(self.weight - step, self.weight + step);
        if self.weight == 0. {
            self.accel = 0.;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openpilot_messaging::parallax::NooValidity;

    fn lane(offset: f64, heading: f64, bend: f64) -> Lane {
        let mut msg = capnp::message::Builder::new_default();
        let mut m = msg.init_root::<model_data_v2::Builder>();
        let mut lines = m.reborrow().init_lane_lines(4);
        let x: [f32; 33] = std::array::from_fn(|i| 0.1875 * (i * i) as f32);
        for (index, side) in [(1, -1.75), (2, 1.75)] {
            let mut line = lines.reborrow().get(index);
            line.set_x(&x[..]).unwrap();
            let y = x.map(|x| {
                let x = f64::from(x);
                (offset + heading * x + bend * x * x + side) as f32
            });
            line.set_y(&y[..]).unwrap();
        }
        m.set_lane_line_probs(&[0., 0.2, 0.95, 0.][..]).unwrap();
        let lane = Lane::read(m.reborrow_as_reader()).unwrap();
        m.reborrow()
            .get_lane_lines()
            .unwrap()
            .get(1)
            .get_y()
            .unwrap()
            .set(32, f32::NAN);
        assert!(Lane::read(m.reborrow_as_reader()).is_none());
        lane
    }

    fn sample() -> Inputs {
        let mut i = Inputs::default();
        i.car.speed = 30.;
        i.car.can_valid = true;
        i.model_fresh = true;
        i.model.parallax_lane = Some(lane(0.5, 0., 0.));
        i.model.parallax = Some(Parallax {
            mode: 2,
            section: 0,
            connection: 7,
            acceleration: -0.4,
            curvature: 0.001,
            stop: false,
            timestamp_eof: 1,
        });
        i
    }

    fn tick(a: &mut LaneAssist, i: &mut Inputs) -> f64 {
        i.model.frame_id += 1;
        i.model_time += 50_000_000;
        let px = i.model.parallax;
        let noo = i.model.noo;
        let raw = i.model.steering_targets(px, noo, 0.);
        let corrected = a.steering_targets(i, true, px, noo, 0., true);
        assert_eq!(raw.0, corrected.0);
        for _ in 1..5 {
            assert_eq!(a.steering_targets(i, true, px, noo, 0., true), corrected);
        }
        (corrected.1.unwrap_or_default() - raw.1.unwrap_or_default()) * i.car.speed.powi(2)
    }

    #[test]
    fn quadratic_fit_excludes_the_road_curve_and_keeps_the_rightward_sign() {
        for (offset, heading, expected) in [
            (0., 0., 0.),
            (-0.5, 0., -0.15),
            (0., 0.01, 0.225),
            (1.4, 0., 0.3),
            (-1.4, 0., -0.3),
            (1.6, 0., 0.),
        ] {
            let mut i = sample();
            i.model.parallax_lane = Some(lane(offset, heading, 0.0005));
            let mut a = LaneAssist::default();
            for _ in 0..100 {
                assert!(tick(&mut a, &mut i).abs() <= MAX_ACCEL + 1e-12);
            }
            assert!((tick(&mut a, &mut i) - expected).abs() < 1e-6);
        }
    }

    #[test]
    fn only_steering_sections_can_fade_in_with_plausible_lines() {
        for (mode, section, allowed) in [
            (0, 0, false),
            (1, 0, false),
            (2, 0, true),
            (3, 1, true),
            (3, 2, false),
            (3, 3, true),
            (3, 4, false),
            (3, 5, false),
        ] {
            let mut i = sample();
            let px = i.model.parallax.as_mut().unwrap();
            px.mode = mode;
            px.section = section;
            assert_eq!(tick(&mut LaneAssist::default(), &mut i) > 0., allowed);
        }
        for (speed, prob, width, expected) in [
            (20., 1., 3.5, 0.),
            (30., 0.5, 3.5, 0.),
            (30., 1., 2.7, 0.),
            (30., 1., 4.6, 0.),
            (21., 0.6, 2.8, 0.25),
            (22., 0.7, 4.5, 1.),
        ] {
            let mut i = sample();
            i.car.speed = speed;
            let lane = i.model.parallax_lane.as_mut().unwrap();
            lane.width = width;
            lane.probability = prob;
            let mut a = LaneAssist::default();
            for _ in 0..40 {
                tick(&mut a, &mut i);
            }
            assert!((a.weight - expected).abs() < 1e-9);
        }
    }

    #[test]
    fn blinker_fades_for_half_a_second_and_gap_restarts_the_three_second_hold() {
        let mut i = sample();
        let mut a = LaneAssist::default();
        for frame in 1..=40 {
            tick(&mut a, &mut i);
            assert!((a.weight - f64::from(frame) / 40.).abs() < 1e-9);
        }
        i.car.blinker = true;
        for frame in 1..=10 {
            tick(&mut a, &mut i);
            assert!((a.weight - (1. - f64::from(frame) / 10.)).abs() < 1e-9);
        }
        i.car.blinker = false;
        for _ in 0..60 {
            assert!(tick(&mut a, &mut i).abs() < 1e-12);
        }
        assert!(tick(&mut a, &mut i) > 0.);
        i.model.frame_id += 1;
        for _ in 0..60 {
            assert_eq!(tick(&mut a, &mut i), 0.);
        }
        assert!(tick(&mut a, &mut i) > 0.);
    }

    #[test]
    fn switching_off_fades_the_correction_but_not_the_steering() {
        let mut i = sample();
        let mut a = LaneAssist::default();
        for _ in 0..100 {
            tick(&mut a, &mut i);
        }
        let px = i.model.parallax;
        let mut off = |i: &mut Inputs, on| {
            i.model.frame_id += 1;
            i.model_time += 50_000_000;
            let k = a.steering_targets(i, true, px, None, 0., on).1.unwrap();
            (k, a.weight)
        };
        let mut last = 0.001 + 0.15 / 900.;
        for frame in 1..=10 {
            let (k, weight) = off(&mut i, false);
            assert!((weight - (1. - f64::from(frame) / 10.)).abs() < 1e-9);
            assert!((0.001..last).contains(&k));
            last = k;
        }
        for _ in 0..100 {
            assert_eq!(off(&mut i, false), (0.001, 0.));
        }
        // Back on, it fades in again over two seconds.
        assert_eq!(off(&mut i, true).1, 1. / 40.);
        // Every hard cutoff still ends it at once, on or off.
        i.car.steering_pressed = true;
        assert_eq!(off(&mut i, false), (0.001, 0.));
    }

    #[test]
    fn loss_of_authority_clears_even_the_current_cached_frame() {
        for veto in 0..=7 {
            let mut i = sample();
            let mut a = LaneAssist::default();
            assert!(tick(&mut a, &mut i) > 0.);
            let mut px = i.model.parallax;
            match veto {
                0 => i.car.steering_pressed = true,
                1 => i.car.can_valid = false,
                2 => i.model_fresh = false,
                3 => i.model.lane_change = true,
                4 => i.model.parallax_lane = None,
                5 => px = None,
                6 => px.as_mut().unwrap().connection += 1,
                _ => {}
            }
            assert_eq!(
                a.steering_targets(&i, veto != 7, px, None, 0., true),
                i.model.steering_targets(px, None, 0.)
            );
            assert_eq!((a.accel, a.weight), (0., 0.));
        }
    }

    #[test]
    fn correct_the_selected_noo_steering_once_but_never_a_fallback() {
        let mut i = sample();
        let mut a = LaneAssist::default();
        i.model.noo_map = Some(NooValidity {
            key: 42,
            expires_ns: 1_000_000_000,
        });
        i.model.noo = Some(Noo {
            connection: 7,
            curvature: 0.003,
            steering: Some(0.004),
            timestamp_eof: 1,
        });
        assert!((tick(&mut a, &mut i) - 0.15 * 0.2 / 40.).abs() < 1e-12);
        let px = i.model.parallax;
        assert_eq!(px.unwrap().curvature, 0.001);
        assert_eq!(i.model.noo.unwrap().steering, Some(0.004));
        assert_eq!(
            a.steering_targets(&i, true, px, None, 0., true),
            (0., Some(0.001))
        );
        assert!(tick(&mut a, &mut i) > 0.);
        i.model.noo.as_mut().unwrap().steering = None;
        assert_eq!(tick(&mut a, &mut i), 0.);
        i.model.noo = None;
        i.model.noo_map = Some(NooValidity::default());
        assert_eq!(tick(&mut a, &mut i), 0.);
        assert_eq!(
            a.steering_targets(&i, true, None, None, -0.008, true),
            (-0.008, Some(-0.008))
        );
    }
}
