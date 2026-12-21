//! Springbock NOO v8. The readout and weights7/8 are unchanged between
//! 04c3bc80 and 97bd415b. The 420 host still returns the same stock prefix.
//! The readout runs on the compact stock row, before loss of the raw lane
//! logits. The ordinary model and the PX steering proposal have independent
//! histories so a missing or ineligible proposal cannot steer via the base.
use std::collections::VecDeque;

// Fixed calibration from the same commit's weights7.json and weights8.json.
const PX_WEIGHT: f64 = 0.23095250520733987;
const TEMPORAL: [f64; 3] = [
    0.48050146064319915,
    0.5469436517943339,
    -0.06951101132545222,
];
const RECOVERY: [f64; 5] = [
    0.9493300703876095,
    1.4046784858802928,
    0.022967464797489144,
    0.8572981610407735,
    -1.5345514021347118,
];
const OFF: [f64; 5] = [
    0.062048486725761985,
    0.04445369596024397,
    0.017594790765371803,
    0.,
    -0.01873768150277667,
];
const ON: [f64; 5] = [
    0.0491752111624904,
    0.03063241013020555,
    0.018542801032327538,
    0.014780476044052405,
    -0.014454540186296907,
];

pub struct Frame<'a> {
    pub connection: u64,
    pub frame: u32,
    pub eof: u64,
    pub speed: f32,
    pub curvature: f32,
    pub route: u64,
    pub command: &'a [f32; 47],
    pub row: &'a [f32],
    pub steering: Option<f32>,
}

#[derive(Default, Debug, PartialEq)]
pub struct Corrections {
    pub base: Option<f32>,
    pub steering: Option<f32>,
}

#[derive(Default)]
pub struct Readout {
    last: Option<(u64, u64, u32, u64)>,
    off: History,
    on: History,
}

impl Readout {
    pub fn update(&mut self, frame: Option<Frame<'_>>) -> Corrections {
        let Some(f) = frame.filter(|f| {
            f.connection != 0
                && f.route != 0
                && f.eof != 0
                && f.row.len() == 2066
                && f.row.iter().all(|x| x.is_finite())
                && f.speed.is_finite()
                && f.speed >= 0.
                && f.curvature.is_finite()
                && f.command.iter().all(|x| x.is_finite())
                && f.steering.is_none_or(|x| (-0.2..=0.2).contains(&x))
        }) else {
            *self = Self::default();
            return Corrections::default();
        };
        if self.last.is_some_and(|(connection, route, id, time)| {
            f.connection != connection
                || f.route != route
                || id.checked_add(1) != Some(f.frame)
                || !f
                    .eof
                    .checked_sub(time)
                    .is_some_and(|dt| (35_000_000..=65_000_000).contains(&dt))
        }) {
            *self = Self::default();
        }
        self.last = Some((f.connection, f.route, f.frame, f.eof));
        let command = if (0. ..=1.).contains(&f.command[46])
            && f.command[..46].iter().filter(|&&x| x != 0.).count() == 1
        {
            [10, 15].into_iter().find(|&i| f.command[i] == 1.)
        } else {
            None
        };
        let base = self.off.select(&f, command, None);
        let steering = self.on.select(&f, command, f.steering.map(f64::from));
        if [base, steering]
            .into_iter()
            .flatten()
            .any(|x| !(-0.2..=0.2).contains(&x))
        {
            *self = Self::default();
            return Corrections::default();
        }
        Corrections {
            base: base.map(|x| x as f32),
            steering: steering.filter(|_| f.steering.is_some()).map(|x| x as f32),
        }
    }
}

#[derive(Default)]
struct Turn {
    phase: u8,
    peak: f64,
    yaw: f64,
    travel: f64,
    mix: f64,
    tail: f64,
    loss: f64,
    grace: u32,
}

#[derive(Default)]
struct History {
    previous: Option<f64>,
    turn: Turn,
    delay: Option<f64>,
    bases: VecDeque<f64>,
    samples: VecDeque<(f64, f64)>,
}

fn dot<const N: usize>(a: [f64; N], b: [f64; N]) -> f64 {
    a.into_iter().zip(b).map(|(x, y)| x * y).sum()
}

impl History {
    // Fit delay to the last nine measured changes, excluding today's output.
    fn estimate(&mut self, k: f64) {
        let n = self.samples.len();
        if n < 22 {
            return;
        }
        let observed = |i| if i == n { k } else { self.samples[i].1 };
        let (lo, hi) = (n - 8..=n)
            .map(observed)
            .fold((k, k), |(a, b), y| (a.min(y), b.max(y)));
        if hi - lo <= 0.002 || hi <= 0.002 {
            return;
        }
        let r = (-0.05_f64 / 0.08).exp();
        let mut best = (f64::INFINITY, 0.29);
        for j in 0..=50 {
            let lag = 0.17 + 0.005 * f64::from(j);
            let mut error = 0.;
            for i in n - 9..n {
                let x = i as f64 + 0.5 - (lag - 0.08) / 0.05;
                let left = x as usize;
                let a = self.samples[left].0;
                let b = self.samples[left + 1].0;
                let delayed = a + (b - a) * x.fract();
                let residual = observed(i + 1) - r * observed(i) - (1. - r) * delayed;
                error += residual * residual;
            }
            if error < best.0 {
                best = (error, lag);
            }
        }
        let delay = self.delay.get_or_insert(0.29);
        *delay += 0.47 * (best.1 - *delay);
    }

    fn select(&mut self, f: &Frame<'_>, command: Option<usize>, px: Option<f64>) -> Option<f64> {
        let (v, k) = (f64::from(f.speed), f64::from(f.curvature));
        let smooth = 0.11 + ((f64::from(f.row[1563]).exp() - 0.15) * 2.2).clamp(0., 0.22);
        let raw = f64::from(f.row[2062]) / v.max(2.5).powi(2);
        let prev = self
            .previous
            .map_or(raw, |old| old + (1. - (-0.05 / smooth).exp()) * (raw - old));
        self.previous = Some(prev);
        let standard = px.unwrap_or(prev);
        let right = command == Some(10);
        let t = &mut self.turn;
        if command == Some(15) || v <= 2.5 || k < -0.015 || t.travel > 88. {
            *t = Turn::default();
        }
        if right && t.phase == 0 && v > 2.5 && k >= -0.015 {
            t.phase = 1;
        }
        t.grace = if right { 0 } else { t.grace.saturating_add(1) };
        let continuing =
            t.peak >= 0.028 || (t.grace <= 24 && t.peak >= 0.014 && k >= 0.010 && t.yaw >= 0.028);
        if t.phase != 0 && !right && !continuing {
            t.phase = 0;
            t.peak = 0.;
            t.yaw = 0.;
            t.travel = 0.;
        }
        let active = t.phase != 0;
        let request = if active {
            self.estimate(k);
            let delay = self.delay.unwrap_or(0.29);
            let t = &mut self.turn;
            let vv = v * v;
            t.peak = t.peak.max(k);
            t.yaw += k.max(0.) * v * 0.05;
            if t.peak > 0.028 {
                t.travel += v * 0.05;
            }
            if t.phase == 1 && t.peak > 0.035 && t.yaw > 0.75 && k < t.peak * 0.68 {
                t.phase = 2;
            }
            t.mix = (t.mix + 0.08).min(1.);
            if t.travel > 76. {
                t.mix = t.mix.min(((88. - t.travel) / 12.).max(0.));
            }
            let mut base = prev + PX_WEIGHT * (standard - prev);
            // Continue only a physically observed turn after its distance cue.
            if !right && t.peak >= 0.014 && t.yaw >= 0.028 {
                t.loss = (t.loss + 0.125).min(1.);
            } else {
                t.loss *= 0.81;
            }
            if t.loss > 0.001 && t.phase == 1 && prev > 0. {
                let gate =
                    ((0.99 - t.yaw) / 0.37).clamp(0., 1.) * ((k - 0.010) / 0.010).clamp(0., 1.);
                let features = [
                    prev * vv,
                    k * vv,
                    (prev - k) * vv,
                    (standard - prev) * vv,
                    prev * 30.,
                ];
                let delta = dot(features, if px.is_some() { ON } else { OFF })
                    .clamp(0., (0.12 * prev * vv).min(0.25));
                base += delta * t.loss * gate / vv;
            }
            if self.bases.len() == 6 {
                self.bases.pop_front();
            }
            self.bases.push_back(base);
            let mut timed = base;
            if self.bases.len() == 6 && self.bases.iter().any(|&b| b > 0.0005) {
                let slope = [1, 3, 5].map(|j| (base - self.bases[5 - j]) / (j as f64 * 0.05));
                let mut change = (delay - 0.29) * dot(TEMPORAL, slope);
                if t.peak > 0.035 && t.yaw > 0.75 && k > 0.012 && slope[1] < 0. {
                    change = change.max(0.);
                }
                timed += change.clamp(-0.40 / vv, 0.40 / vv);
            }
            if t.phase == 2 {
                let (left, right) = (f64::from(f.row[66]), f64::from(f.row[132]));
                let e = (left + right) * 0.5;
                let ahead = f64::from(f.row[82] + f.row[148]) * 0.5;
                let heading = (ahead - e) / 12.;
                let ok = (2.35..=4.5).contains(&(right - left))
                    && e.abs() < 1.7
                    && heading.abs() < 0.18
                    && f.row[531].max(f.row[533]) > -2.2;
                let target = if ok {
                    ((0.047 - k) / 0.032).clamp(0., 1.)
                } else {
                    0.
                };
                t.tail += (target - t.tail).clamp(-0.12, 0.055);
                let candidate = dot(
                    RECOVERY,
                    [e, heading * v, k * vv, delay * heading * v, delay * k * vv],
                ) / vv;
                let mut delta = (candidate - timed).clamp(-1.05 / vv, 1.05 / vv);
                if delta < 0. && ahead > 0.25 {
                    delta *= ((0.020 - k) / 0.010).clamp(0., 1.);
                }
                let preview = if ok {
                    ((ahead - 0.40) / 0.7).clamp(0., 1.)
                } else {
                    0.
                };
                let lift = ((k - 0.004) / 0.012).clamp(0., 1.);
                timed += t.tail * (0.90 * delta + 0.17 * preview * lift / vv);
            }
            standard + t.mix * (timed - standard)
        } else {
            t.loss = 0.;
            self.bases.clear();
            self.delay = None;
            standard
        };
        if self.samples.len() == 35 {
            self.samples.pop_front();
        }
        self.samples.push_back((request, k));
        active.then_some(request)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v420_missing_px_samples_leave_base_independent_and_a_gap_resets_both() {
        // 97bd415b noo_readout.py, 10 m/s, right cue removed at frame 32.
        // Every fifth PX steering prediction is absent. Frame 45 is dropped.
        let mut readout = Readout::default();
        let mut command = [0.; 47];
        let mut row = [0.; 2066];
        row[1563] = -1.6;
        for i in 0..=45u32 {
            let k = 0.001 * f64::from(i.min(42));
            row[2062] = (100. * (k + 0.002)) as f32;
            command[10] = if i < 32 { 1. } else { 0. };
            let frame = if i == 45 { 46 } else { i };
            let out = readout.update(Some(Frame {
                connection: 100,
                frame,
                eof: 1_000_000_000 + u64::from(frame) * 50_000_000,
                speed: 10.,
                curvature: k as f32,
                route: 7,
                command: &command,
                row: &row,
                steering: (i % 5 != 0).then_some(0.015),
            }));
            if i == 45 {
                assert_eq!(out, Corrections::default());
                continue;
            }
            assert!(out.base.is_some());
            assert_eq!(out.steering.is_some(), i % 5 != 0);
            let (base, steering) = match i {
                29 => (0.0247233938, 0.0224777516),
                31 => (0.0267094630, 0.0274622207),
                32 => (0.0275325405, 0.0246281084),
                35 => (0.0312231466, 0.),
                44 => (0.0422807747, 0.0365578803),
                _ => continue,
            };
            assert!((f64::from(out.base.unwrap()) - base).abs() < 1e-7);
            assert!((f64::from(out.steering.unwrap_or_default()) - steering).abs() < 1e-7);
        }
    }

    #[test]
    fn base_and_steering_match_04c3bc80_through_cue_loss_and_recovery() {
        let mut readout = Readout::default();
        let mut row = [0.; 2066];
        row[66] = -1.75;
        row[132] = 1.75;
        row[82] = -1.;
        row[148] = 2.5;
        row[1563] = -1.6;
        let mut command = [0.; 47];
        let mut frame = |i: u32, route, connection, right| {
            let k = 0.001 * f64::from(i.min(42).min(95u32.saturating_sub(i)));
            row[2062] = (100. * (k + 0.002)) as f32;
            command[10] = if right { 1. } else { 0. };
            readout.update(Some(Frame {
                connection,
                frame: i,
                eof: 1_000_000_000 + u64::from(i) * 50_000_000,
                speed: 10.,
                curvature: k as f32,
                route,
                command: &command,
                row: &row,
                steering: Some(0.015),
            }))
        };
        for i in 0..=85 {
            let out = frame(i, 7, 100, i < 32);
            let (base, steering) = match i {
                0 => (0.002, 0.0142001903),
                31 => (0.026709463, 0.0240051331),
                35 => (0.0312231466, 0.0275081605),
                60 => (0.0412689768, 0.0370711277),
                67 => (0.0369117123, 0.0320274585),
                85 => (0.009270406, 0.0087583838),
                _ => continue,
            };
            assert!(
                (f64::from(out.base.unwrap()) - base).abs() < 1e-7,
                "frame {i}"
            );
            assert!(
                (f64::from(out.steering.unwrap()) - steering).abs() < 1e-7,
                "frame {i}"
            );
        }
        assert_eq!(frame(86, 8, 100, false), Corrections::default());
        assert!(frame(87, 8, 100, true).base.is_some());
        assert_eq!(frame(88, 8, 101, false), Corrections::default());
        assert!(frame(89, 8, 101, true).base.is_some());
        assert_eq!(frame(91, 8, 101, false), Corrections::default());
        assert_eq!(frame(92, 0, 101, true), Corrections::default());
    }
}
