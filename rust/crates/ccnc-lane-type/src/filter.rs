//! strip_filter.StripFilter in the product configuration only: 'asym' A8/4 type windows, the 8 m colour window, the
//! colour latch (a change after COLOR_LATCH_FRAMES confident frames) and an evidence-based type latch.

use std::collections::VecDeque;

use crate::result::{SideResult, RESET_REASONS};

pub const MAX_GAP_NS: i64 = 300_000_000;
pub const WINDOW_NS: i64 = 3_000_000_000;
pub const THRESHOLD: f64 = 0.90;
pub const LONG_M: f64 = 8.;
pub const SHORT_M: f64 = 4.;
pub const COLOR_M: f64 = 8.;
pub const COLOR_LATCH_FRAMES: u32 = 10;
/// A dashed line reads as solid whenever one dash fills most of the 4.5-20 m strip, while a solid line is almost never
/// read as dashed. Expressway dashes repeat every 20 m, so a held dashed line turns solid only after this distance
/// (or `WINDOW_NS`, when slow or stopped) without a dashed reading.
pub const DASH_HOLD_M: f64 = 24.;
/// A held dashed line survives a missed inference up to this gap (the display's own expiry). Everything else clears at
/// `MAX_GAP_NS`.
pub const DASH_KEEP_NS: i64 = crate::display::MAX_AGE_NS;

const TYPE_OPPOSITION_FLOOR: f64 = 0.87;
const TYPE_OPPOSITION_WINDOW: f64 = 0.89;
const TYPE_DASHED_OPPOSITION: f32 = 2.5;
const TYPE_SOLID_OPPOSITION: f32 = 5.;
const TYPE_STRONG_PROBABILITY: f64 = 0.95;
const TYPE_STRONG_SHORT_SUPPORT: f64 = 0.90;
const TYPE_STRONG_FRAMES: u8 = 6;

#[derive(Default)]
struct Side {
    items: VecDeque<(i64, f64, f64, f64)>,
    state: Option<&'static str>,
    colors: VecDeque<(i64, f64, f64, f64)>,
    latched_type: Option<(&'static str, f64)>,
    /// Stamp and odometer of the latest dashed reading.
    dashed_at: Option<(i64, f64)>,
    latched_color: Option<(&'static str, f64)>,
    type_opposition: f32,
    strong_type_opposition: u8,
    flips: u8,
    last_stamp: Option<i64>,
}

impl Side {
    fn clear(&mut self) {
        self.items.clear();
        self.state = None;
        self.colors.clear();
        self.latched_type = None;
        self.dashed_at = None;
        self.clear_type_opposition();
        self.latched_color = None;
        self.flips = 0;
    }

    fn clear_type_opposition(&mut self) {
        self.type_opposition = 0.;
        self.strong_type_opposition = 0;
    }

    fn type_transition_supported(
        &mut self,
        held: &str,
        kind: &str,
        probability: f64,
        short: f64,
        moved: bool,
    ) -> bool {
        if !moved {
            self.clear_type_opposition();
            return false;
        }

        let (fresh, window) = if held == "solid" {
            (probability, short)
        } else {
            (1. - probability, 1. - short)
        };
        let changed = kind != "unknown" && kind != held;
        let support = fresh.min(window);

        // Count new opposing observations only. A weak or missing observation
        // spends accumulated support without invalidating the displayed type.
        if changed && support > TYPE_OPPOSITION_FLOOR {
            self.type_opposition += ((support - TYPE_OPPOSITION_FLOOR)
                / (TYPE_STRONG_PROBABILITY - TYPE_OPPOSITION_FLOOR))
                as f32;
        } else {
            self.type_opposition = (self.type_opposition - 1.).max(0.);
        }
        // Strong dashed observations can build support while the distance
        // window still contains solid paint. Entering the solid latch keeps
        // the higher evidence requirement.
        self.strong_type_opposition = if held == "solid" && fresh >= TYPE_STRONG_PROBABILITY {
            (self.strong_type_opposition + 1).min(TYPE_STRONG_FRAMES)
        } else {
            0
        };

        // Keep the short-window check at the point of switching, so credit
        // accumulated on earlier frames cannot overrule a weakening window.
        let required = if kind == "dashed" {
            TYPE_DASHED_OPPOSITION
        } else {
            TYPE_SOLID_OPPOSITION
        };
        changed
            && ((self.type_opposition >= required && window >= TYPE_OPPOSITION_WINDOW)
                || (window >= TYPE_STRONG_SHORT_SUPPORT
                    && self.strong_type_opposition == TYPE_STRONG_FRAMES))
    }
}

#[derive(Default)]
pub struct StripFilter {
    sides: [Option<Side>; 2],
}

/// strip_filter.p_dashed / p_yellow on a decide4 result (candidate + its confidence).
pub fn p_of(candidate: &str, confidence: f64, first: &str) -> f64 {
    if candidate == first {
        confidence
    } else {
        1. - confidence
    }
}

fn weighted_mean<'a>(it: impl Iterator<Item = &'a (i64, f64, f64, f64)>) -> f64 {
    let (mut total, mut sum) = (0., 0.);
    for x in it {
        total += x.3;
        sum += x.2 * x.3;
    }
    if total > 0. {
        sum / total
    } else {
        0.5
    }
}

impl StripFilter {
    pub fn reset(&mut self) {
        self.sides = [None, None];
    }

    pub fn update(
        &mut self,
        side: usize,
        result: SideResult,
        p: Option<f64>,
        stamp: i64,
        odometer: f64,
        py: Option<f64>,
    ) -> SideResult {
        let s = self.sides[side].get_or_insert_with(Side::default);
        let gap = s.last_stamp.map(|last| stamp - last);
        if result.tracking_reset || RESET_REASONS.contains(&result.reason) {
            s.clear();
        } else if gap.is_some_and(|gap| !(0 < gap && gap <= MAX_GAP_NS)) {
            let held = s
                .latched_type
                .filter(|l| l.0 == "dashed" && gap.is_some_and(|g| 0 < g && g <= DASH_KEEP_NS));
            let dashed_at = s.dashed_at;
            s.clear();
            if held.is_some() {
                (s.latched_type, s.dashed_at) = (held, dashed_at);
            }
        }
        s.last_stamp = Some(stamp);
        if RESET_REASONS.contains(&result.reason) {
            return result;
        }
        let out = Self::type_window(s, result, p, stamp, odometer);
        Self::color_window(s, out, py, stamp, odometer)
    }

    fn type_window(
        s: &mut Side,
        result: SideResult,
        p: Option<f64>,
        stamp: i64,
        odometer: f64,
    ) -> SideResult {
        let moved = s.items.back().is_some_and(|f| odometer > f.1);
        if let Some(p) = p {
            s.items
                .push_back((stamp, odometer, p, (p - 0.5).abs() * 2.));
        }
        let span = LONG_M.max(SHORT_M);
        while s
            .items
            .front()
            .is_some_and(|f| odometer - f.1 > span || stamp - f.0 > WINDOW_NS)
        {
            s.items.pop_front();
        }
        let Some(p) = p else {
            s.type_opposition = (s.type_opposition - 1.).max(0.);
            s.strong_type_opposition = 0;
            return result;
        };
        if p > 0.5 {
            s.dashed_at = Some((stamp, odometer));
        }
        let mean = |items: &VecDeque<(i64, f64, f64, f64)>, metres: f64| {
            weighted_mean(items.iter().filter(|x| odometer - x.1 <= metres))
        };
        let (short, long) = (mean(&s.items, SHORT_M), mean(&s.items, LONG_M));
        let (kind, m) = if s.state == Some("dashed") {
            if short < 0.5 {
                (Some("solid"), short)
            } else {
                (Some("dashed"), short)
            }
        } else if long > 0.5 {
            (Some("dashed"), long)
        } else if short < 0.5 {
            (Some("solid"), short)
        } else if s.state == Some("solid") {
            (Some("solid"), long)
        } else {
            (None, 0.5)
        };
        if kind == Some("solid") && s.state != Some("solid") {
            while s.items.front().is_some_and(|f| odometer - f.1 > SHORT_M) {
                s.items.pop_front();
            }
        }
        s.state = kind;
        let kind = kind.unwrap_or("unknown");
        let confidence = (m - 0.5).abs() * 2.;
        let mut confident = kind != "unknown" && confidence >= THRESHOLD;
        let (mut kind, mut confidence) = (kind, confidence);
        let held_dash = s.latched_type.filter(|l| {
            l.0 == "dashed"
                && kind == "solid"
                && s.dashed_at
                    .is_some_and(|(t, at)| stamp - t <= WINDOW_NS && odometer - at < DASH_HOLD_M)
        });
        if let Some(held) = held_dash {
            s.clear_type_opposition();
            (kind, confidence) = held;
            confident = true;
        } else if confident {
            s.latched_type = Some((kind, confidence));
            s.clear_type_opposition();
        } else if let Some((held, held_confidence)) = s.latched_type {
            if s.type_transition_supported(held, kind, p, short, moved) {
                // Sustained evidence satisfies the display's minimum confidence
                // even when the current window is below the fast latch threshold.
                confidence = confidence.max(crate::display::MIN_CONFIDENCE);
                s.latched_type = Some((kind, confidence));
                s.clear_type_opposition();
            } else {
                (kind, confidence) = (held, held_confidence);
            }
            confident = true;
        }
        let mut out = result;
        out.kind = if confident { kind } else { "unknown" };
        out.type_confidence = if confident { confidence } else { 0. };
        out.type_mono = stamp;
        out.dashed_observed = out.kind == "dashed";
        out.dashed_mono = stamp;
        out
    }

    fn color_window(
        s: &mut Side,
        result: SideResult,
        py: Option<f64>,
        stamp: i64,
        odometer: f64,
    ) -> SideResult {
        if let Some(py) = py {
            s.colors
                .push_back((stamp, odometer, py, (py - 0.5).abs() * 2.));
        }
        while s
            .colors
            .front()
            .is_some_and(|f| odometer - f.1 > COLOR_M || stamp - f.0 > WINDOW_NS)
        {
            s.colors.pop_front();
        }
        if py.is_none() {
            return result;
        }
        let m = weighted_mean(s.colors.iter());
        let mut confidence = if m >= 1. - m { m } else { 1. - m };
        let mut color = if m > 0.5 {
            "yellow"
        } else if m < 0.5 {
            "white"
        } else {
            "unknown"
        };
        let mut confident = color != "unknown" && confidence >= THRESHOLD;
        // _latch for the colour head.
        let mut held = false;
        if confident && s.latched_color.is_some_and(|l| l.0 != color) {
            s.flips += 1;
            if u32::from(s.flips) < COLOR_LATCH_FRAMES {
                let (k, c) = s.latched_color.unwrap();
                (color, confidence, confident) = (k, c, true);
                held = true;
            }
        }
        if !held {
            s.flips = 0;
            if confident {
                s.latched_color = Some((color, confidence));
            } else if let Some((k, c)) = s.latched_color {
                (color, confidence, confident) = (k, c, true);
            }
        }
        let mut out = result;
        out.color = if confident { color } else { "unknown" };
        out.color_confidence = if confident { confidence } else { 0. };
        out.color_mono = stamp;
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::result::filter_input;

    const STEP_NS: i64 = 200_000_000;

    /// One side read every 200 ms at 25 m/s (5 m apart), as on the road with alternating sides.
    struct Road {
        filter: StripFilter,
        stamp: i64,
        odometer: f64,
        speed: f64,
    }

    impl Road {
        fn new() -> Self {
            Road {
                filter: StripFilter::default(),
                stamp: STEP_NS,
                odometer: 0.,
                speed: 25.,
            }
        }

        fn read(&mut self, p: f64, gap_ns: i64, reason: &'static str) -> &'static str {
            self.stamp += gap_ns;
            self.odometer += self.speed * gap_ns as f64 / 1e9;
            let result = filter_input("unknown", "white", 0., 0.99, self.stamp, false, reason);
            let p = (reason == "strip_model").then_some(p);
            self.filter
                .update(0, result, p, self.stamp, self.odometer, Some(0.01))
                .kind
        }

        fn strip(&mut self, p: f64) -> &'static str {
            self.read(p, STEP_NS, "strip_model")
        }

        fn dashed() -> Self {
            let mut road = Self::new();
            for _ in 0..4 {
                road.strip(0.99);
            }
            assert_eq!(road.strip(0.99), "dashed");
            road
        }
    }

    #[test]
    fn strong_solid_readings_inside_one_dash_period_do_not_flip_a_dashed_line() {
        let mut road = Road::dashed();
        for _ in 0..10 {
            for p in [0.01, 0.01, 0.02, 0.98] {
                assert_eq!(road.strip(p), "dashed");
            }
        }
    }

    #[test]
    fn a_real_solid_line_follows_after_the_hold_distance() {
        let mut road = Road::dashed();
        let kinds: Vec<_> = (0..6).map(|_| road.strip(0.01)).collect();
        assert_eq!(
            kinds,
            ["dashed", "dashed", "dashed", "dashed", "solid", "solid"]
        );
        // Without a dashed line to hold, a solid one is not delayed.
        assert_eq!(Road::new().strip(0.01), "solid");
    }

    #[test]
    fn a_stopped_car_or_a_long_occlusion_does_not_keep_a_stale_dash() {
        // Stopped: the distance never passes, the time window does.
        let mut road = Road::dashed();
        road.speed = 0.;
        let kinds: Vec<_> = (0..20).map(|_| road.strip(0.01)).collect();
        assert!(kinds[..15].iter().all(|k| *k == "dashed"), "{kinds:?}");
        assert!(kinds[15..].iter().all(|k| *k == "solid"), "{kinds:?}");

        // Stopped behind a close lead, then solid paint.
        let mut road = Road::dashed();
        road.speed = 0.;
        for _ in 0..50 {
            road.read(0., STEP_NS, "lead_close");
        }
        assert_eq!(road.strip(0.01), "solid");
    }

    #[test]
    fn a_missed_inference_keeps_only_the_dashed_type() {
        let mut road = Road::dashed();
        assert_eq!(road.read(0.01, 400_000_000, "strip_model"), "dashed");
        assert_eq!(road.read(0.01, 600_000_000, "strip_model"), "solid");

        let mut road = Road::new();
        road.strip(0.01);
        assert_eq!(road.strip(0.01), "solid");
        assert_eq!(road.read(0.6, 400_000_000, "strip_model"), "unknown");
    }

    #[test]
    fn a_lane_change_or_lost_line_drops_the_held_dash() {
        for reason in RESET_REASONS {
            let mut road = Road::dashed();
            road.read(0., STEP_NS, reason);
            assert_eq!(road.strip(0.01), "solid", "{reason}");
        }
    }
}
