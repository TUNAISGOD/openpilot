//! Display-only following gap shared by the factory cluster, external cluster
//! and comma HUD. Keep Carrot Vision's follow_gap.js in sync.
use serde::{Deserialize, Serialize};

pub const STOP_DISTANCE_KEY: &str = "StopDistanceCarrot";
/// Following time of gap 1 (closest) to 4 (farthest).
pub const FOLLOW_TIME_KEYS: [&str; 4] =
    ["TFollowGap1", "TFollowGap2", "TFollowGap3", "TFollowGap4"];

/// `StopDistanceCarrot` (cm) and `TFollowGap1..4` (0.01 s) in metres and seconds.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct GapSettings {
    pub stop_m: f64,
    pub times_s: [f64; 4],
}
impl Default for GapSettings {
    /// The `params_keys.h` defaults.
    fn default() -> Self {
        Self {
            stop_m: 5.5,
            times_s: [1.1, 1.2, 1.4, 1.6],
        }
    }
}
impl GapSettings {
    /// `raw` reads one setting as stored. Each missing or impossible value
    /// keeps its own default.
    #[must_use]
    pub fn read(raw: impl Fn(&str) -> Option<f64>) -> Self {
        let setting = |key, highest: f64, default| {
            raw(key)
                .map(|value| value / 100.0)
                .filter(|value| *value > 0.0 && *value <= highest)
                .unwrap_or(default)
        };
        let default = Self::default();
        Self {
            stop_m: setting(STOP_DISTANCE_KEY, 20.0, default.stop_m),
            times_s: std::array::from_fn(|index| {
                setting(FOLLOW_TIME_KEYS[index], 5.0, default.times_s[index])
            }),
        }
    }

    /// `gap` is the setting from 1 to 4; without one there is nothing to draw.
    /// An unusable speed counts as a standstill.
    #[must_use]
    pub fn reference_gap_m(&self, v_ego_mps: f64, gap: Option<i64>) -> Option<f64> {
        let time = match gap? {
            ..=1 => self.times_s[0],
            2 => self.times_s[1],
            3 => self.times_s[2],
            4.. => self.times_s[3],
        };
        let speed = if v_ego_mps.is_finite() {
            v_ego_mps.max(0.0)
        } else {
            0.0
        };
        Some(self.stop_m + speed * time)
    }

    /// Pass the planner's desiredDistance only for a current lead (either one).
    /// Missing bars or a hidden marker (Park) have no target.
    #[must_use]
    pub fn target(
        &self,
        speed_mps: f64,
        gap: Option<i64>,
        desired_m: Option<f64>,
    ) -> Option<GapTarget> {
        let reference = self.reference_gap_m(speed_mps, gap)?;
        if !(self.stop_m > 0.0 && self.stop_m <= 20.0 && reference.is_finite()) {
            return None;
        }
        let desired = desired_m.filter(|d| speed_mps.is_finite() && d.is_finite() && *d > 0.0);
        // Keep the planner's full range, including braking gaps many times the
        // reference. Only bound the marker by the stop setting and 0x161 range.
        Some(GapTarget {
            distance_m: desired.unwrap_or(reference).clamp(self.stop_m, 204.5),
            speed_mps,
            dynamic: desired.is_some(),
        })
    }
}

#[derive(Clone, Copy, Debug)]
pub struct GapTarget {
    pub distance_m: f64,
    speed_mps: f64,
    dynamic: bool,
}

const TIME_CONSTANT_S: f64 = 0.4;
const MAX_RATE_MPS: f64 = 16.0;
const DROPOUT_HOLD_S: f64 = 0.2;
const RESET_AFTER_S: f64 = 0.5;
const SPEED_JUMP_MPS: f64 = 5.0;

#[derive(Clone, Copy, Debug)]
struct Sample {
    time_s: f64,
    speed_mps: f64,
    distance_m: f64,
    last_dynamic_s: Option<f64>,
}

#[derive(Debug, Default)]
pub struct GapSmoother {
    previous: Option<Sample>,
}

impl GapSmoother {
    /// Update once per display frame using monotonic seconds. No history crosses
    /// Park, a seek, a stalled stream or a discontinuity in ego speed.
    pub fn update(&mut self, now_s: f64, target: Option<GapTarget>) -> Option<f64> {
        let previous = self.previous.take();
        let target = target?;
        if !now_s.is_finite() || !target.speed_mps.is_finite() {
            return Some(target.distance_m);
        }
        let mut sample = Sample {
            time_s: now_s,
            speed_mps: target.speed_mps,
            distance_m: target.distance_m,
            last_dynamic_s: target.dynamic.then_some(now_s),
        };
        if let Some(prev) = previous.filter(|prev| {
            (0.0..=RESET_AFTER_S).contains(&(now_s - prev.time_s))
                && (target.speed_mps - prev.speed_mps).abs() <= SPEED_JUMP_MPS
        }) {
            let dt = now_s - prev.time_s;
            sample.last_dynamic_s = sample.last_dynamic_s.or(prev.last_dynamic_s);
            // Brief losses often last only 1-4 frames at 20 Hz. Do not keep
            // advancing towards a stale lead during this interval.
            let hold = !target.dynamic
                && prev
                    .last_dynamic_s
                    .is_some_and(|last| now_s - last <= DROPOUT_HOLD_S);
            let alpha = if hold {
                0.0
            } else {
                1.0 - (-dt / TIME_CONSTANT_S).exp()
            };
            let limit = MAX_RATE_MPS * dt;
            let step = (target.distance_m - prev.distance_m) * alpha;
            sample.distance_m = prev.distance_m + step.clamp(-limit, limit);
        }
        self.previous = Some(sample);
        Some(sample.distance_m)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(values: &[(&str, f64)]) -> GapSettings {
        GapSettings::read(|key| {
            values
                .iter()
                .find(|(name, _)| *name == key)
                .map(|(_, value)| *value)
        })
    }
    fn close(actual: Option<f64>, expected: f64) {
        assert!((actual.unwrap() - expected).abs() < 1e-9, "{actual:?}");
    }

    fn target(d: f64) -> Option<GapTarget> {
        GapSettings::default().target(20.0, Some(3), Some(d))
    }

    #[test]
    fn use_the_dynamic_gap_with_physical_display_limits() {
        for (raw, expected) in [(0.01, 5.5), (17.3, 17.3), (129.0, 129.0), (250.0, 204.5)] {
            close(target(raw).map(|t| t.distance_m), expected);
        }
        for raw in [0.0, -1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            close(target(raw).map(|t| t.distance_m), 33.5);
        }
        assert!(GapSettings::default()
            .target(20.0, None, Some(30.0))
            .is_none());
    }

    #[test]
    fn switch_and_dropout_are_bounded_in_both_directions() {
        let mut filter = GapSmoother::default();
        close(filter.update(0.0, target(50.0)), 50.0);
        close(filter.update(0.05, target(12.0)), 49.2);
        close(filter.update(0.1, target(120.0)), 50.0);
        close(filter.update(0.15, target(0.0)), 50.0);
        close(filter.update(0.25, target(f64::NAN)), 50.0);
        close(filter.update(0.35, target(0.0)), 48.4);
        for frame in 8..=220 {
            filter.update(f64::from(frame) / 20.0, target(0.0));
        }
        close(filter.update(11.05, target(0.0)), 33.5);
    }

    #[test]
    fn elapsed_time_is_independent_of_display_rate() {
        for hz in [10, 20, 60, 100] {
            let mut filter = GapSmoother::default();
            filter.update(0.0, target(20.0));
            for frame in 1..hz {
                filter.update(f64::from(frame) / f64::from(hz), target(24.0));
            }
            close(
                filter.update(1.0, target(24.0)),
                24.0 - 4.0 * (-2.5_f64).exp(),
            );
            close(
                filter.update(1.0, target(5.0)),
                24.0 - 4.0 * (-2.5_f64).exp(),
            );
        }
    }

    #[test]
    fn hidden_marker_or_discontinuity_discards_history() {
        let mut filter = GapSmoother::default();
        filter.update(1.0, target(30.0));
        assert_eq!(filter.update(1.05, None), None);
        close(filter.update(1.1, target(90.0)), 90.0);
        close(filter.update(2.0, target(20.0)), 20.0);
        close(filter.update(1.9, target(80.0)), 80.0);
        close(filter.update(f64::NAN, target(40.0)), 40.0);
        close(filter.update(1.95, target(30.0)), 30.0);
        let settings = GapSettings::default();
        close(filter.update(2.0, settings.target(0.0, Some(2), None)), 5.5);
        close(
            filter.update(2.05, settings.target(f64::NAN, Some(2), Some(40.0))),
            5.5,
        );
        close(filter.update(2.1, target(40.0)), 40.0);
    }

    #[test]
    fn the_drivers_settings_give_the_gap() {
        // The values set on the Tucson NX4.
        let settings = read(&[
            ("StopDistanceCarrot", 400.0),
            ("TFollowGap1", 65.0),
            ("TFollowGap2", 100.0),
            ("TFollowGap3", 160.0),
            ("TFollowGap4", 240.0),
        ]);
        for (gap, standstill, at_36_kph, at_100_kph) in [
            (1, 4.0, 10.5, 4.0 + 65.0 / 3.6),
            (2, 4.0, 14.0, 4.0 + 100.0 / 3.6),
            (3, 4.0, 20.0, 4.0 + 160.0 / 3.6),
            (4, 4.0, 28.0, 4.0 + 240.0 / 3.6),
        ] {
            close(settings.reference_gap_m(0.0, Some(gap)), standstill);
            close(settings.reference_gap_m(10.0, Some(gap)), at_36_kph);
            close(settings.reference_gap_m(100.0 / 3.6, Some(gap)), at_100_kph);
        }
    }

    #[test]
    fn defaults_are_those_of_params_keys() {
        let settings =
            GapSettings::read(|key| openpilot_params::metadata(key)?.default?.parse().ok());
        assert_eq!(settings, GapSettings::default());
        assert_eq!(read(&[]), GapSettings::default());
    }

    #[test]
    fn an_impossible_value_keeps_only_its_own_default() {
        for bad in [0.0, -65.0, 1e9, f64::NAN, f64::INFINITY] {
            let settings = read(&[
                ("StopDistanceCarrot", bad),
                ("TFollowGap1", 65.0),
                ("TFollowGap2", bad),
            ]);
            assert_eq!(settings.stop_m, 5.5);
            assert_eq!(settings.times_s, [0.65, 1.2, 1.4, 1.6]);
        }
    }

    #[test]
    fn unusable_speeds_and_gaps() {
        let settings = GapSettings::default();
        for speed in [-1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            close(settings.reference_gap_m(speed, Some(1)), 5.5);
        }
        close(settings.reference_gap_m(10.0, Some(0)), 16.5);
        close(settings.reference_gap_m(10.0, Some(9)), 21.5);
        assert_eq!(settings.reference_gap_m(10.0, None), None);
    }
}
