//! Opt-in NX4 replay. Only a run of actual vision-matched moving selections
//! can seed a shield. During a jump the same slot must keep moving as predicted.
//! The jumped vision cannot grant or renew trust.

use super::{
    FreshStationaryGate, Path, Point, TrackId, VisionLead, MOVING_LEAD_SHIELD_MAX_DPATH_M,
    STATIONARY_MAX_ABS_VLEAD_MPS, VISION_LEAD_MAX_GAP_S,
};
use crate::primary::{Matcher, VisionMatch};

use crate::controller::group1::{unique_front, Lead, MAX_SKEW_S, TIME_ROUNDING_S};

#[derive(Default)]
pub(super) struct Replay {
    enabled: bool,
    pending_ns: Option<u64>,
    lead: Option<Lead>,
    trusted: bool,
    pub(super) selected: bool,
    blocked: bool,
}

impl Matcher {
    /// Enable only after verifying NX4 Hyundai Group 1 in replay carParams.
    pub fn set_nx4_group1_replay(&mut self, enabled: bool) {
        if self._fresh_stationary.group1.enabled != enabled {
            self._fresh_stationary.group1.enabled = enabled;
            self.reset_group1_replay();
        }
    }

    pub(in crate::primary) fn reset_group1_replay(&mut self) {
        self._fresh_stationary.group1 = Replay {
            enabled: self._fresh_stationary.group1.enabled,
            ..Replay::default()
        };
    }

    /// Supply liveTracks.logMonoTime before each controller tick, even on repeats.
    pub fn group1_radar_sample(&mut self, timestamp_ns: u64) {
        let replay = &mut self._fresh_stationary.group1;
        replay.pending_ns = replay.enabled.then_some(timestamp_ns);
        replay.clear_diagnostics();
    }

    /// Trusted moving lead, selected Group 1 shield, eligible candidate blocked.
    pub fn group1_diagnostics(&self) -> (bool, bool, bool) {
        let replay = &self._fresh_stationary.group1;
        (replay.trusted, replay.selected, replay.blocked)
    }
}

impl Replay {
    fn clear_diagnostics(&mut self) {
        self.trusted = false;
        self.selected = false;
        self.blocked = false;
    }

    fn sample(&mut self, time: f64) -> Option<u64> {
        self.pending_ns
            .take()
            .filter(|&ns| ns > 0 && (time - ns as f64 * 1e-9).abs() <= MAX_SKEW_S)
    }
}

fn central_moving(p: &Point, d_path: f64) -> bool {
    p.source == "frontRadar"
        && p.measured
        && p.radar_track_state == 0
        && 0.5 < p.d_rel
        && p.d_rel < 180.
        && p.v_lead.is_finite()
        && p.v_lead > STATIONARY_MAX_ABS_VLEAD_MPS
        && p.v_rel.is_finite()
        && p.y_rel.is_finite()
        && p.yv_rel.is_finite()
        && d_path.abs() <= MOVING_LEAD_SHIELD_MAX_DPATH_M
}

fn agrees(p: &Point, vision: VisionLead) -> bool {
    (0.85..=1.).contains(&vision.probability)
        && vision.velocity > STATIONARY_MAX_ABS_VLEAD_MPS
        && (p.d_rel - vision.d_rel).abs() <= 3.
        && (p.y_rel - vision.y_rel).abs() <= 0.75
        && (p.v_lead - vision.velocity).abs() <= 2.
}

impl FreshStationaryGate {
    /// Outside a jump only the actual winner of match_moving can earn trust.
    pub(in crate::primary) fn group1_selection(
        &mut self,
        matched: Option<&VisionMatch>,
        points: &[Point],
    ) {
        let replay = &mut self.group1;
        if !replay.enabled || self.window.is_some() {
            return;
        }
        let previous = replay.lead.take();
        let Some(now) = self.time else {
            replay.pending_ns = None;
            return;
        };
        let Some(ns) = replay.sample(now) else { return };
        let (Some((_, vision)), Some(matched)) = (self.vision_previous, matched) else {
            return;
        };
        let p = &matched.point;
        if !central_moving(p, matched.d_path)
            || !agrees(p, vision)
            || unique_front(points, p.track_id).is_none()
            || previous
                .as_ref()
                .is_some_and(|last| ns <= last.radar_ns || now <= last.time)
        {
            return;
        }
        let mut lead = previous
            .and_then(|last| last.advance(p, now, ns))
            .unwrap_or_else(|| Lead {
                point: p.clone(),
                time: now,
                radar_ns: ns,
                since_ns: ns,
                samples: 0,
                agreed_at: now,
                range_error: 0.,
            });
        lead.samples += 1;
        lead.agreed_at = now;
        replay.trusted = lead.confirmed();
        replay.lead = Some(lead);
    }

    /// Inside a jump carry prior evidence only while the original selection survives.
    pub(super) fn group1_shield(&mut self, points: &[Point], path: &Path) -> Option<TrackId> {
        let replay = &mut self.group1;
        replay.clear_diagnostics();
        self.window?;
        let now = self.time?;
        let previous = replay.lead.take();
        let ns = replay.sample(now)?;
        let previous = previous?;
        let (selected_at, selected) = self.moving_selected.as_ref()?;
        if !previous.confirmed()
            || now - previous.agreed_at > VISION_LEAD_MAX_GAP_S + TIME_ROUNDING_S
            || *selected_at != previous.agreed_at
            || selected.track_id != previous.point.track_id
        {
            return None;
        }
        let p = unique_front(points, previous.point.track_id)?;
        if !central_moving(p, path.project(p.d_rel, p.y_rel).d_path) {
            return None;
        }
        replay.lead = Some(previous.advance(p, now, ns)?);
        replay.trusted = true;
        Some(p.track_id)
    }

    pub(in crate::primary) fn group1_blocked(&mut self) {
        self.group1.blocked = self.group1.selected;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::primary::Frame;

    type Diagnostics = (bool, bool, bool);
    const NONE: Diagnostics = (false, false, false);
    const TRUSTED: Diagnostics = (true, false, false);

    fn ns(i: u64) -> u64 {
        1_000_000_000 + i * 50_000_000
    }

    fn track(id: i128, d: f64, v: f64) -> Point {
        Point {
            track_id: TrackId(id),
            source: "frontRadar".into(),
            measured: true,
            d_rel: d,
            v_lead: v,
            v_rel: v - 20.,
            ..Point::default()
        }
    }

    fn vision(d: f64, v: f64) -> VisionLead {
        VisionLead {
            probability: 0.95,
            d_rel: d,
            velocity: v,
            x_std: 2.,
            y_std: 0.5,
            v_std: 1.5,
            ..VisionLead::default()
        }
    }

    fn tick(
        matcher: &mut Matcher,
        i: u64,
        stamp: Option<u64>,
        points: &[Point],
        lead: VisionLead,
    ) -> Diagnostics {
        if let Some(stamp) = stamp {
            matcher.group1_radar_sample(stamp);
        }
        let path = Path::new(&[[0., 0.], [180., 0.]]).unwrap();
        matcher.update(
            &Frame {
                vision: Some(lead),
                points,
                path: &path,
                time: Some(ns(i) as f64 * 1e-9),
                prefer_corner: false,
                prefer_primary: true,
                yaw_rate: 0.,
                allowed_output_sources: None,
            },
            None,
        );
        matcher.group1_diagnostics()
    }

    fn primed(enabled: bool) -> Matcher {
        let mut matcher = Matcher::default();
        matcher.set_nx4_group1_replay(enabled);
        for i in 0..6 {
            let diag = tick(
                &mut matcher,
                i,
                Some(ns(i)),
                &[track(38, 50., 20.)],
                vision(50., 20.),
            );
            assert_eq!(diag, if enabled && i == 5 { TRUSTED } else { NONE });
        }
        matcher
    }

    #[test]
    fn group1_only_defers_a_new_stop_after_opt_in_and_a_jump() {
        for enabled in [false, true] {
            let mut matcher = primed(enabled);
            for i in 6..10 {
                let d = 30. - (i - 6) as f64;
                let points = [track(38, 50., 20.), track(42, d, 0.)];
                let diag = tick(&mut matcher, i, Some(ns(i)), &points, vision(d, 0.));
                if enabled && i < 9 {
                    assert_eq!(diag, (true, true, true));
                    assert!(matcher._fresh_stationary.deferred.is_some());
                } else {
                    assert_eq!(diag, NONE);
                    assert_eq!(matcher.last_identity, Some(points[1].identity()));
                }
                assert!(points.iter().all(|p| p.radar_track_state == 0));
            }
        }
    }

    #[test]
    fn diagnostics_distinguish_selection_from_rejection_and_stock_shields() {
        let mut matcher = primed(true);
        let far = track(38, 50., 20.);
        assert_eq!(
            tick(
                &mut matcher,
                6,
                Some(ns(6)),
                std::slice::from_ref(&far),
                vision(30., 0.)
            ),
            (true, true, false)
        );
        for range in [45., 50.] {
            let mut matcher = Matcher::default();
            matcher.set_nx4_group1_replay(true);
            let stock = Point {
                radar_track_state: 2,
                y_rel: 0.5,
                ..track(39, range, 20.)
            };
            let mut points = vec![far.clone(), stock];
            for i in 0..6 {
                tick(&mut matcher, i, Some(ns(i)), &points, vision(50., 20.));
            }
            points.push(track(42, 30., 0.));
            assert_eq!(
                tick(&mut matcher, 6, Some(ns(6)), &points, vision(30., 0.)),
                TRUSTED
            );
            assert!(matcher._fresh_stationary.deferred.is_some());
        }
    }

    #[test]
    fn trust_cannot_survive_missing_duplicate_reversed_or_stale_samples_or_reset() {
        let points = [track(38, 50., 20.), track(42, 30., 0.)];
        for (i, radar) in [
            (6, None),
            (6, Some(0)),
            (6, Some(ns(5))),
            (6, Some(ns(4))),
            (6, Some(ns(8))),
            (5, Some(ns(6))),
            (4, Some(ns(6))),
            (8, Some(ns(6))),
            (9, Some(ns(9))),
        ] {
            let mut matcher = primed(true);
            assert_eq!(tick(&mut matcher, i, radar, &points, vision(30., 0.)), NONE);
        }
        let mut matcher = primed(true);
        matcher.reset();
        assert_eq!(matcher.group1_diagnostics(), NONE);
        assert_eq!(
            tick(&mut matcher, 6, Some(ns(6)), &points, vision(30., 0.)),
            NONE
        );
    }

    #[test]
    fn a_reused_slot_or_unrelated_farther_track_cannot_inherit_trust() {
        let far = track(38, 50., 20.);
        for replacement in [
            track(38, 52., 20.),
            track(38, 50., 17.),
            track(38, 50., 0.),
            track(39, 50., 20.),
            Point {
                y_rel: 0.8,
                ..far.clone()
            },
            Point {
                measured: false,
                ..far.clone()
            },
            Point {
                radar_track_state: 1,
                ..far.clone()
            },
            Point {
                source: "scc".into(),
                ..far.clone()
            },
            Point {
                v_rel: f64::NAN,
                ..far.clone()
            },
        ] {
            let mut matcher = primed(true);
            let points = [replacement, track(41, 55., 20.), track(42, 30., 0.)];
            assert_eq!(
                tick(&mut matcher, 6, Some(ns(6)), &points, vision(30., 0.)),
                NONE
            );
        }
        let mut matcher = primed(true);
        let points = [far.clone(), far, track(42, 30., 0.)];
        assert_eq!(
            tick(&mut matcher, 6, Some(ns(6)), &points, vision(30., 0.)),
            NONE
        );
    }

    #[test]
    fn weak_or_inconsistent_vision_and_stationary_returns_never_seed_trust() {
        for lead in [
            VisionLead {
                probability: 0.8,
                ..vision(50., 20.)
            },
            vision(54., 20.),
            vision(50., 17.),
            VisionLead {
                y_rel: 1.,
                ..vision(50., 20.)
            },
            vision(50., 0.),
        ] {
            let mut matcher = Matcher::default();
            matcher.set_nx4_group1_replay(true);
            let points = [track(38, 50., if lead.velocity == 0. { 0. } else { 20. })];
            for i in 0..10 {
                assert_eq!(tick(&mut matcher, i, Some(ns(i)), &points, lead), NONE);
            }
        }
    }
}
