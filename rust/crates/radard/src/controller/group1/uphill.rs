//! A delayed Doppler estimate can disagree with range during genuine braking.
//! Require a second inconsistency: even relative to a *stationary* obstacle
//! the raw range closes too fast while a newly acquired lead collapses.
use super::{unique_front, Controller, Input, Output, Point, TrackId, MAX_SKEW_S, TIME_ROUNDING_S};
use crate::primary::constants::{
    RADAR_ONLY_MOVING_MIN_VLEAD_MPS, STATIONARY_RADAR_ONLY_CROSS_SOURCE_MAX_DREL_M,
    STATIONARY_WEAK_VISION_MAX_DISTANCE_ERROR_M, STATIONARY_WEAK_VISION_MIN_PROB,
};

const FRESH_S: f64 = 0.75;
// Two nominal 20 Hz intervals, with half a period of timestamp tolerance.
const MIN_COLLAPSE_NS: u64 = 75_000_000;
const MAX_GAP_NS: u64 = 125_000_000;
const MIN_DROP_MPS: f64 = 3.;
const MIN_OVERRUN_M: f64 = 0.20;
const MIN_DRIFT_MPS: f64 = 0.4;
// Match the moving-lead continuity tolerance for a single range sample.
const MAX_STEP_OVERRUN_M: f64 = 0.75;
// Only start outside 2.5 s of current ego travel, return to stock by 2 s.
const ENTRY_HEADWAY_S: f64 = 2.5;
const EXIT_HEADWAY_S: f64 = 2.;
const MAX_HOLD_NS: u64 = 2_000_000_000;

fn unsupported<'a>(
    controller: &Controller,
    input: &'a Input,
    (ns, pitch): (u64, f64),
    id: TrackId,
) -> Option<&'a Point> {
    let p = unique_front(&input.points, id)?;
    let vision = input.model.primary_vision()?;
    let raw = input.model.leads.first()?;
    let skew = input.time_s - ns as f64 * 1e-9;
    // Device pitch is a context limit, not a calibrated road grade. Never
    // infer a clear path from missing vision, malformed data or a turn.
    (controller.production_live_tracks
        && matches!(controller.enable_radar_tracks, 1 | 3)
        && ns > 0
        && skew.abs() <= MAX_SKEW_S
        && (skew - input.radar_to_model_time_s).abs() <= TIME_ROUNDING_S
        && (5.0..=20.).contains(&pitch.to_degrees())
        && (5.0..=15.).contains(&input.v_ego)
        && input.yaw_rate_rad_s.abs() <= 0.05
        && input.model.lane_change_state == "off"
        && p.measured
        && p.radar_track_state == 0
        && [
            p.d_rel, p.y_rel, p.v_rel, p.a_rel, p.yv_rel, p.v_lead, p.a_lead, p.j_lead,
        ]
        .iter()
        .all(|v| v.is_finite())
        && p.d_rel > EXIT_HEADWAY_S * input.v_ego
        && (0.0..=1.).contains(&raw.probability)
        && [&raw.x, &raw.y, &raw.v].iter().all(|v| {
            v.as_deref()
                .and_then(|a| a.first())
                .is_some_and(|v| v.is_finite())
        })
        && (vision.probability < STATIONARY_WEAK_VISION_MIN_PROB
            || (vision.d_rel - p.d_rel).abs() > STATIONARY_WEAK_VISION_MAX_DISTANCE_ERROR_M)
        && !input.points.iter().any(|q| {
            q.measured
                && (q.corner() || q.source == "scc")
                && (!q.d_rel.is_finite()
                    || (q.d_rel - p.d_rel).abs() <= STATIONARY_RADAR_ONLY_CROSS_SOURCE_MAX_DREL_M)
        }))
    .then_some(p)
}

pub(super) struct Track {
    id: TrackId,
    moving_ns: u64,
    moving_speed: f64,
    expected_range: f64,
    last_d_rel: f64,
    last_ns: u64,
    closing_speed: f64,
    collapse_ns: Option<u64>,
}

impl Track {
    pub(super) fn observe(
        previous: Option<Self>,
        controller: &Controller,
        input: &Input,
        sample: (u64, f64),
        output: &Output,
    ) -> Option<Self> {
        let matcher = &controller.primary_matcher;
        let pending = matcher._radar_only_moving_pending_identity.as_ref()?;
        let id = pending.1;
        if pending.0 != "frontRadar" || !(32..64).contains(&id.0) {
            return None;
        }
        if matcher._radar_only_moving_pending_since_s != Some(input.time_s) {
            let track = previous.filter(|track| track.id == id)?;
            if track.skip().is_none() && matcher.radar_only_moving_identity.is_some() {
                let lead = output.lead_one?;
                if !lead.status
                    || !lead.radar
                    || lead.fcw
                    || lead.model_prob != 0.
                    || i128::from(lead.radar_track_id) != id.0
                {
                    return None;
                }
            }
            return Some(track);
        }
        // Arm only at the first observation, including the pending interval.
        // After even a single supporting sample, never re-arm on that track.
        if matcher._observed_since_s.get(pending) != Some(&input.time_s) {
            return None;
        }
        let p = unsupported(controller, input, sample, id)?;
        Some(Self {
            id,
            moving_ns: sample.0,
            moving_speed: input.v_ego + p.v_rel,
            expected_range: p.d_rel,
            last_d_rel: p.d_rel,
            last_ns: sample.0,
            closing_speed: input.v_ego,
            collapse_ns: None,
        })
    }

    pub(super) fn advance(
        mut self,
        controller: &Controller,
        input: &Input,
        sample: (u64, f64),
    ) -> Option<Self> {
        let p = unsupported(controller, input, sample, self.id)?;
        let matcher = &controller.primary_matcher;
        let dt = input.time_s - matcher._radar_only_moving_last_time_s?;
        let gap = sample.0.checked_sub(self.last_ns)?;
        if !(0. < dt && dt <= MAX_GAP_NS as f64 * 1e-9) || gap > MAX_GAP_NS {
            return None;
        }
        let speed = input.v_ego + p.v_rel;
        let elapsed = sample.0.checked_sub(self.moving_ns)?;
        if self.collapse_ns.is_none()
            && input.time_s - matcher._radar_only_moving_pending_since_s? > FRESH_S
        {
            return None;
        }
        // Before collapse compare against a stationary car. Afterwards require
        // faster closure than BOTH a stationary car and the reported Doppler,
        // so a range step that settles, or coherent rollback, restores stock.
        let closing = if self.collapse_ns.is_some() {
            input.v_ego.max(-p.v_rel)
        } else {
            input.v_ego
        };
        let travel = (self.closing_speed + closing) * 0.5 * gap as f64 * 1e-9;
        // A closer car can reuse this slot within the stock position gate.
        // Never count a sudden range step as evidence of sustained drift.
        if self.last_d_rel - p.d_rel - travel > MAX_STEP_OVERRUN_M {
            return None;
        }
        self.expected_range -= travel;
        self.last_d_rel = p.d_rel;
        self.last_ns = sample.0;
        self.closing_speed = closing;
        if let Some(since) = self.collapse_ns {
            let duration = sample.0.checked_sub(since)?;
            let error = self.expected_range - p.d_rel;
            return (elapsed <= MAX_HOLD_NS
                && (-1.0..=1.5).contains(&speed)
                && (elapsed <= 300_000_000 || speed < 0.)
                && (duration == 0
                    || error > 0.05_f64.max(MIN_DRIFT_MPS * duration as f64 * 1e-9)))
            .then_some(self);
        }
        if speed > RADAR_ONLY_MOVING_MIN_VLEAD_MPS {
            self.moving_ns = sample.0;
            self.moving_speed = speed;
            self.expected_range = p.d_rel;
            return Some(self);
        }
        if !matcher
            .radar_only_moving_identity
            .as_ref()
            .is_some_and(|id| p.has_identity(id))
        {
            return None;
        }
        if elapsed < MIN_COLLAPSE_NS {
            return Some(self);
        }
        let residual = matcher._radar_only_moving_last_point.as_ref()?.d_rel
            - matcher._radar_only_moving_pending_start_d_rel?
            - matcher._radar_only_moving_integrated_v_rel_m;
        // Two nominal radar periods plus a separate confirming measurement.
        // The model-time residual alone must never reject a braking car.
        if !(gap > 0
            && elapsed <= MAX_GAP_NS
            && self.moving_speed - speed >= MIN_DROP_MPS
            && (-1.0..=1.5).contains(&speed)
            && residual < -0.5
            && p.d_rel > ENTRY_HEADWAY_S * input.v_ego
            && self.expected_range - p.d_rel > MIN_OVERRUN_M)
        {
            return None;
        }
        self.collapse_ns = Some(sample.0);
        self.expected_range = p.d_rel;
        self.closing_speed = input.v_ego.max(-p.v_rel);
        Some(self)
    }

    pub(super) fn skip(&self) -> Option<TrackId> {
        (self.last_ns > self.collapse_ns?).then_some(self.id)
    }
}
