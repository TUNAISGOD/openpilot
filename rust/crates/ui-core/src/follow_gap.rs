//! The gap openpilot keeps behind a lead at the current speed, drawn as a fixed
//! reference whether or not there is a lead (cluster, comma UI and the factory
//! cluster).
//!
//! It is the driver's own setting, `StopDistanceCarrot + v_ego * TFollowGapN`.
//! The planner's `tFollow` is not used: it also moves with acceleration, the
//! driving mode and the lead.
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
