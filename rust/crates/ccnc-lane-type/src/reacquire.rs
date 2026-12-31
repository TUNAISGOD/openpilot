// Display output only. Never feed recovered values to the recogniser or ALC.
use crate::display::{Confirmed, Head, MAX_AGE_NS, REPEAT_WINDOW_NS};
use crate::result::{is_reset, SideResult};

// Only an absent / unspecified OEM line or a compatible white dash can
// receive the additional overlay. Never reinterpret an OEM solid as a gap.
pub(crate) fn compatible(line: i16) -> bool {
    matches!(line, -1 | 0 | 10 | 15)
}

#[derive(Default)]
pub(crate) struct WhiteDash {
    last: Option<(i64, i64)>,
    reference: Option<i64>,
    recovered: Option<(i64, Confirmed)>,
}

impl WhiteDash {
    pub(crate) fn display(
        &mut self,
        ordinary: bool,
        raw: &SideResult,
        input: Confirmed,
        stamp: i64,
        now: i64,
    ) -> Confirmed {
        let clear = !ordinary
            || is_reset(raw)
            || stamp <= 0
            || now < stamp
            || now - stamp > MAX_AGE_NS
            || self.last.is_some_and(|(t, sent)| stamp <= t || now < sent)
            || input.kind.is_some() != input.color.is_some()
            || input.kind.is_some_and(|h| h.value != "dashed")
            || input.color.is_some_and(|h| h.value != "white");
        if clear {
            *self = Self::default();
            return input;
        }
        self.last = Some((stamp, now));
        let observed = raw.reason == "strip_model"
            && raw.kind == "dashed"
            && raw.color == "white"
            && raw.dashed_observed
            && raw.dashed_mono == stamp
            && raw.type_mono == stamp
            && raw.color_mono == stamp
            && (0.90..=1.).contains(&raw.type_confidence)
            && (0.90..=1.).contains(&raw.color_confidence)
            && raw.extras.is_some_and(|v| {
                !v.double
                    && !v.blue
                    // The filtered confidence may belong to an older frame.
                    && v.raw_white_dash.into_iter().all(|p| (0.90..=1.).contains(&p))
                    && !v.lane_change_infer
                    && v.type_class == "dashed"
                    && v.color_class == "white"
                    && (0.90..=1.).contains(&v.model_type_confidence)
            });
        if !observed && raw.reason != "aux_deferred" {
            *self = Self::default();
            return input;
        }
        if let (Some(kind), Some(color)) = (input.kind, input.color) {
            self.recovered = None;
            if observed && kind.stamp == stamp && color.stamp == stamp {
                self.reference = Some(stamp);
            }
            return input;
        }
        // A previous validated observation can corroborate a NEW one, never
        // provide a mark by itself after expiry. No timestamp is refreshed on skips.
        if observed
            && self
                .reference
                .is_some_and(|prev| stamp > prev && stamp - prev <= REPEAT_WINDOW_NS)
        {
            // Never let a display-only observation seed another recovery.
            self.reference = None;
            self.recovered = Some((
                stamp,
                Confirmed {
                    kind: Some(Head {
                        value: "dashed",
                        stamp,
                        confidence: raw.type_confidence,
                    }),
                    color: Some(Head {
                        value: "white",
                        stamp,
                        confidence: raw.color_confidence,
                    }),
                },
            ));
        } else if observed {
            self.recovered = None;
        }
        if let Some((last, pair)) = self.recovered {
            if now - last <= MAX_AGE_NS {
                return pair;
            }
            self.recovered = None;
        }
        input
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::display::DisplayPolicy;
    use crate::result::{filter_input, Extras};
    const MS: i64 = 1_000_000;
    fn mark(t: i64) -> SideResult {
        let mut r = filter_input("dashed", "white", 0.98, 0.99, t * MS, true, "strip_model");
        r.extras = Some(Extras {
            type_class: "dashed",
            color_class: "white",
            double: false,
            blue: false,
            p_unknown: 0.0,
            model_type_confidence: 0.98,
            raw_white_dash: [0.98, 0.99],
            lane_change_infer: false,
        });
        r
    }
    fn skipped(t: i64) -> SideResult {
        filter_input("unknown", "unknown", 0., 0., t * MS, false, "aux_deferred")
    }
    fn seeded() -> WhiteDash {
        let mut view = WhiteDash::default();
        let mut policy = DisplayPolicy::default();
        for t in [100, 300] {
            let raw = mark(t);
            let v = policy.confirm(t * MS, &[raw.clone(), skipped(t)], (t + 180) * MS);
            let shown = view.display(true, &raw, v[0], t * MS, (t + 180) * MS);
            assert_eq!(shown, v[0]);
            assert_eq!(shown.kind.is_some(), t == 300);
        }
        view
    }
    #[test]
    fn fresh_recovery_expires_even_during_deferral() {
        let mut view = seeded();
        let f = |v: &mut WhiteDash, r: SideResult, t: i64| {
            v.display(true, &r, Confirmed::default(), t * MS, (t + 180) * MS)
        };
        assert_eq!(f(&mut view, skipped(650), 650), Confirmed::default());
        let pair = f(&mut view, mark(675), 675);
        assert_eq!(pair.kind.unwrap().stamp, 675 * MS);
        assert_eq!(f(&mut view, skipped(875), 875), pair);
        assert_eq!(f(&mut view, skipped(1010), 1010), Confirmed::default());
    }
    #[test]
    fn no_first_sample_or_conflicting_revival() {
        let nil = Confirmed::default();
        assert_eq!(
            WhiteDash::default().display(true, &mark(650), nil, 650 * MS, 830 * MS),
            nil
        );
        for i in 0..8 {
            let mut v = seeded();
            let mut r = mark(650);
            match i {
                0 => r.tracking_reset = true,
                1 => r.kind = "solid",
                2 => r.color = "yellow",
                3 => r.reason = "lane_prob_dip",
                4 => r.type_confidence = 0.43,
                5 => r.extras.as_mut().unwrap().blue = true,
                6 => r.extras.as_mut().unwrap().type_class = "solid",
                _ => (),
            }
            assert_eq!(v.display(i != 7, &r, nil, 650 * MS, 830 * MS), nil);
            assert_eq!(v.display(true, &mark(680), nil, 680 * MS, 860 * MS), nil);
        }
        assert_eq!(
            seeded().display(true, &mark(720), nil, 720 * MS, 900 * MS),
            nil
        );
    }
    #[test]
    fn trace_with_delayed_camera() {
        let mut view = WhiteDash::default();
        let mut policy = DisplayPolicy::default();
        let mut totals = [0; 2];
        for t in [100, 300, 650, 850, 1200, 1400, 1750, 1950] {
            let raw = mark(t);
            let input = policy.confirm(t * MS, &[raw.clone(), skipped(t)], (t + 180) * MS)[0];
            let out = view.display(true, &raw, input, t * MS, (t + 180) * MS);
            totals[0] += i32::from(input.kind.is_none());
            totals[1] += i32::from(out.kind.is_none());
        }
        assert_eq!(totals, [4, 1]);
    }

    #[test]
    fn solid_or_ambiguous_oem_codes_veto_recovery() {
        for line in [1, 11, 12, 13, 20, 21, 25, 30, 31, i16::MAX] {
            assert!(!compatible(line));
        }
        for line in [-1, 0, 10, 15] {
            assert!(compatible(line));
        }
    }
    #[test]
    fn filtered_white_is_not_current_evidence() {
        let nil = Confirmed::default();
        for p in [[0.99, 0.51], [0.7, 0.99], [0.99, f64::NAN]] {
            let mut view = seeded();
            let mut raw = mark(650);
            raw.extras.as_mut().unwrap().raw_white_dash = p;
            assert_eq!(view.display(true, &raw, nil, 650 * MS, 830 * MS), nil);
            assert_eq!(view.display(true, &mark(680), nil, 680 * MS, 860 * MS), nil);
        }
        let d = crate::model::decide4(0.85, &[10., 0., 0., 0., 0.], &[0.04, 0., -100.]);
        assert!((0.50..0.52).contains(&d.raw_white_dash[1]));
        let d = crate::model::decide4(0.85, &[10., 0., 0., 0., 0.], &[0.04, -100., 0.]);
        assert!(d.color_confidence > 0.99 && d.raw_white_dash[1] < 0.52);
    }
    #[test]
    fn cannot_chain_without_new_confirmation() {
        let mut view = seeded();
        let nil = Confirmed::default();
        assert!(view
            .display(true, &mark(650), nil, 650 * MS, 830 * MS)
            .kind
            .is_some());
        assert_eq!(
            view.display(true, &mark(1000), nil, 1000 * MS, 1180 * MS),
            nil
        );
    }
}
