//! Opt-in NX4 Group 1 moving-lead continuity and uphill stopping-hold check.
//! The experimental #648 stationary blocker stays in the offline matcher.
mod handoff;
pub use handoff::Handoff;
mod uphill;
use super::{Controller, Input, Output};
use crate::{
    path::Path,
    point::{Point, TrackId},
    Error,
};

pub fn requested(raw: &[u8]) -> bool {
    raw == b"1"
}

pub fn eligible(brand: &str, car: &str, flags: u32, ext: u32, mode: i32) -> bool {
    matches!(mode, 1 | 3)
        && brand == "hyundai"
        && car == "HYUNDAI_TUCSON_4TH_GEN"
        && flags & (1 << 13) != 0
        && ext & (1 << 7) != 0
        && ext & (1 << 17) == 0
}

// Six distinct samples at nominal 20 Hz, with independent radar and model clocks.
const MIN_SAMPLES: usize = 6;
const MIN_SPAN_NS: u64 = 250_000_000;
const MAX_GAP_NS: u64 = 100_000_000;
// Stock match_radar_moving limits radar-only acquisition to 100 m
// (RADAR_ONLY_MOVING_MAX_DREL_M). Stock vision matching accepts <180 m.
// Allow continuity only up to 150 m within that envelope, for one sample
// after six stock radar + vision matches. Never acquire from radar alone.
const MAX_CONTINUITY_M: f64 = 150.;
pub(crate) const MAX_SKEW_S: f64 = 0.10;
// Model time is the nanosecond timestamp converted to floating-point seconds.
pub(crate) const TIME_ROUNDING_S: f64 = 1e-9;

pub(crate) struct Lead {
    pub(crate) point: Point,
    pub(crate) time: f64,
    pub(crate) radar_ns: u64,
    pub(crate) since_ns: u64,
    pub(crate) samples: usize,
    pub(crate) agreed_at: f64,
    pub(crate) range_error: f64,
}

pub(crate) fn unique_front(points: &[Point], id: TrackId) -> Option<&Point> {
    let mut same = points
        .iter()
        .filter(|p| p.source == "frontRadar" && p.track_id == id);
    let p = same.next()?;
    same.next().is_none().then_some(p)
}

// Hyundai CAN-FD SCC reports a single longitudinal object in slot 0.
// Only a measured moving duplicate may corroborate the selected front track.
fn duplicate_scc(p: &Point, other: &Point) -> bool {
    other.source == "scc"
        && other.track_id == TrackId(0)
        && other.measured
        && (0.0..150.).contains(&other.d_rel)
        && (5.0..=45.).contains(&other.v_lead)
        && (p.d_rel - other.d_rel).abs() <= 0.5
        && (p.v_rel - other.v_rel).abs() <= 0.5
}

impl Lead {
    pub(crate) fn confirmed(&self) -> bool {
        self.samples >= MIN_SAMPLES && self.radar_ns - self.since_ns >= MIN_SPAN_NS
    }

    pub(crate) fn advance(mut self, p: &Point, time: f64, radar_ns: u64) -> Option<Self> {
        // Positions are aligned to model time. Check publication freshness separately.
        let dt = time - self.time;
        let last = &self.point;
        let residual = p.d_rel - last.d_rel - (p.v_rel + last.v_rel) * 0.5 * dt;
        self.range_error += residual;
        if !(p.track_id == last.track_id
            && (1..=MAX_GAP_NS).contains(&radar_ns.checked_sub(self.radar_ns)?)
            && 0. < dt
            && dt <= 0.10 + TIME_ROUNDING_S
            && residual.abs() <= 0.75
            && self.range_error.abs() <= 0.75
            && (p.y_rel - last.y_rel - last.yv_rel * dt).abs() <= 0.5
            && (p.v_rel - last.v_rel).abs() <= 1.5
            && (p.v_lead - last.v_lead).abs() <= 1.5)
        {
            return None;
        }
        self.point = p.clone();
        self.time = time;
        self.radar_ns = radar_ns;
        Some(self)
    }
}

#[derive(Default)]
pub struct Group1 {
    former: Option<handoff::Track>,
    lead: Option<Lead>,
    uphill: Option<uphill::Track>,
    pub filled: bool,
}

impl Group1 {
    pub fn trusted(&self) -> bool {
        self.lead.as_ref().is_some_and(Lead::confirmed)
    }

    /// Without a valid pitch measurement only the continuity fill is available.
    pub fn update(
        &mut self,
        controller: &mut Controller,
        input: &Input,
        radar_ns: Option<u64>,
    ) -> Result<Output, Error> {
        self.update_with_pitch(controller, input, radar_ns, None)
    }

    pub fn update_with_pitch(
        &mut self,
        controller: &mut Controller,
        input: &Input,
        radar_ns: Option<u64>,
        pitch_rad: Option<f64>,
    ) -> Result<Output, Error> {
        self.filled = false;
        let previous = self.lead.take();
        let sample = radar_ns.zip(pitch_rad);
        let uphill = self
            .uphill
            .take()
            .and_then(|track| track.advance(controller, input, sample?));
        let skip = uphill.as_ref().and_then(uphill::Track::skip);
        let mut output = controller.update_with_group1(input, skip)?;
        self.uphill = sample
            .and_then(|sample| uphill::Track::observe(uphill, controller, input, sample, &output));
        if let Some(ns) = radar_ns {
            self.lead = Self::observe(controller, input, ns, &output, previous);
            if output.lead_one.is_none() {
                if let Some(history) = self.lead.take() {
                    // Consume the evidence. No chained fills or renewed trust
                    // from weak model samples, even with a repeated radar slot.
                    let p = &history.point;
                    output.lead_one = Path::new(&input.model.path()).ok().and_then(|path| {
                        let offset = path.project(p.d_rel, p.y_rel).d_path;
                        controller.radar_lead(p, offset, 0., 0.).ok()
                    });
                    self.filled = output.lead_one.is_some();
                }
            }
        }
        Ok(output)
    }

    fn observe(
        controller: &Controller,
        input: &Input,
        ns: u64,
        output: &Output,
        previous: Option<Lead>,
    ) -> Option<Lead> {
        let now = input.time_s;
        let model = &input.model;
        // modeld's leadsV3 entries are probability horizons at 0, 2 and
        // 4 seconds. Only the first describes current vision confidence.
        // The independently selected secondary and cut-in leads still veto.
        let vision = model.primary_vision()?;
        let raw = model.leads.first()?;
        let skew = now - ns as f64 * 1e-9;
        if !controller.production_live_tracks
            || !matches!(controller.enable_radar_tracks, 1 | 3)
            || ns == 0
            || !now.is_finite()
            || now <= 0.
            || skew.abs() > MAX_SKEW_S
            || !input.radar_to_model_time_s.is_finite()
            || (skew - input.radar_to_model_time_s).abs() > TIME_ROUNDING_S
            || !(5.0..=45.).contains(&input.v_ego)
            || !(-0.05..=0.05).contains(&input.yaw_rate_rad_s)
            || model.lane_change_state != "off"
            || output.lead_two.is_some()
            || output.lead_cutin_risk.is_some()
            || !output.leads_cutin.is_empty()
            || output
                .lead_one
                .is_some_and(|l| !l.status || !l.radar || l.fcw || l.cut_out_confidence > 0.)
            || ![
                &raw.x, &raw.y, &raw.v, &raw.a, &raw.x_std, &raw.y_std, &raw.v_std,
            ]
            .iter()
            .all(|field| {
                field
                    .as_deref()
                    .and_then(|v| v.first())
                    .is_some_and(|v| v.is_finite())
            })
            || !model.velocity.first().is_some_and(|v| v.is_finite())
            || model.position.x.len() < 2
            || model.position.x.len() != model.position.y.len()
            || !model
                .position
                .x
                .iter()
                .chain(&model.position.y)
                .all(|v| v.is_finite())
            || input.points.iter().filter(|p| p.measured).any(|p| {
                ![p.d_rel, p.y_rel, p.v_rel, p.v_lead, p.yv_rel]
                    .iter()
                    .all(|v| v.is_finite())
            })
        {
            return None;
        }
        let id = match output.lead_one {
            Some(l) if (0.85..=1.).contains(&vision.probability) && l.model_prob >= 0.85 => {
                TrackId(i128::from(l.radar_track_id))
            }
            None if (0.2..=0.35).contains(&vision.probability)
                && previous.as_ref()?.confirmed() =>
            {
                previous.as_ref()?.point.track_id
            }
            _ => return None,
        };
        // Point::aligned substitutes zero for missing dynamics. A continuity
        // fill must not promote a corrupt measurement into a control lead.
        let measured = unique_front(&input.points, id)?;
        if ![measured.a_lead, measured.a_rel, measured.j_lead]
            .iter()
            .all(|v| v.is_finite())
        {
            return None;
        }
        let points = controller.points_at_model_time(
            &input.points,
            input.v_ego,
            input.radar_to_model_time_s,
        );
        let p = unique_front(&points, id)?;
        let path = Path::new(&model.path()).ok()?;
        let mut scc_seen = false;
        if !p.measured
            || !(32..64).contains(&id.0)
            || p.radar_track_state != 0
            || ![
                p.d_rel, p.y_rel, p.v_rel, p.v_lead, p.yv_rel, p.a_lead, p.a_rel, p.j_lead,
            ]
            .iter()
            .all(|v| v.is_finite())
            || !(10.0..=MAX_CONTINUITY_M).contains(&p.d_rel)
            || !(5.0..=45.).contains(&p.v_lead)
            || !(-4.0..=0.5).contains(&p.v_rel)
            || p.yv_rel.abs() > 0.75
            || !(-0.75..=0.75).contains(&path.project(p.d_rel, p.y_rel).d_path)
            || (p.d_rel - vision.d_rel).abs() > 3.
            || (p.y_rel - vision.y_rel).abs() > 0.75
            || (p.v_lead - vision.velocity).abs() > 2.
            || vision.velocity <= 4.
            || points.iter().any(|other| {
                if !scc_seen && duplicate_scc(p, other) {
                    scc_seen = true;
                    return false;
                }
                !std::ptr::eq(p, other) && other.d_rel > 0. && other.d_rel <= p.d_rel + 3.
            })
        {
            return None;
        }
        let mut history = match previous {
            Some(last) if now - last.agreed_at <= 0.10 + TIME_ROUNDING_S => {
                last.advance(p, now, ns)?
            }
            Some(_) => return None,
            None => Lead {
                point: p.clone(),
                time: now,
                radar_ns: ns,
                since_ns: ns,
                samples: 0,
                agreed_at: now,
                range_error: 0.,
            },
        };
        history.agreed_at = now;
        history.samples += 1;
        Some(history)
    }
}

#[cfg(test)]
mod tests;
