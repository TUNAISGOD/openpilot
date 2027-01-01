//! Offer a currently measured former primary to an unused MPC slot.
//! Never infer a vehicle from an old position, or change primary selection.
use super::{
    unique_front, Group1, Input, Output, TrackId, MAX_GAP_NS, MAX_SKEW_S, MIN_SAMPLES, MIN_SPAN_NS,
    TIME_ROUNDING_S,
};
use crate::{
    stationary_lane::{at, ego_lane},
    Lead,
};

const SCC_WAIT_NS: u64 = 300_000_000;

#[derive(Default, Debug, PartialEq, Eq, serde::Serialize)]
pub enum Handoff {
    #[default]
    Disabled,
    InvalidTime,
    Road,
    NoPrimary,
    Unconfirmed,
    Lost,
    Lane,
    Discontinuity,
    Following,
    Vision,
    Pending,
    ShortHistory,
    Closing,
    Duplicate,
    Occupied,
    WaitingForFresh,
    Added,
}

#[derive(Clone, Copy)]
pub(super) struct Track {
    last: Lead,
    time: f64,
    stamp: u64,
    since: u64,
    samples: usize,
    reused: bool,
    pass: Option<Lead>,
    pending: Option<(u64, Lead)>,
    vision: bool,
    published: bool,
}

fn valid(l: &Lead, ego: f64) -> bool {
    l.radar
        && l.status
        && (0.8..=100.).contains(&l.d_rel)
        && (0.0..=60.).contains(&l.v_lead)
        && l.v_rel.abs() <= 45.
        && l.a_lead_k.abs() <= 15.
        && (l.v_lead - ego - l.v_rel).abs() <= 0.5
}

fn measured(input: &Input, q: &Output, id: i32) -> Option<Lead> {
    if !(32..64).contains(&id)
        || q.leads_left
            .iter()
            .chain(&q.leads_right)
            .any(|l| l.radar_track_id == id)
    {
        return None;
    }
    let raw = unique_front(&input.points, TrackId(i128::from(id)))?;
    let mut center = q.leads_center.iter().filter(|l| l.radar_track_id == id);
    let l = *center.next()?;
    (center.next().is_none()
        && raw.measured
        && raw.radar_track_state == 0
        && (0.8..=100.).contains(&raw.d_rel)
        && (0.0..=60.).contains(&raw.v_lead)
        && raw.v_rel.abs() <= 45.
        && raw.a_lead.abs() <= 15.
        && [
            raw.y_rel,
            raw.yv_rel,
            raw.a_rel,
            raw.j_lead,
            l.d_path,
            l.y_rel,
            l.v_lat,
            l.a_lead_tau,
        ]
        .into_iter()
        .all(f64::is_finite)
        && valid(&l, input.v_ego))
    .then_some(l)
}

// Ok(None) is reserved for a plausible SCC lead with no matching center
// track yet. Ambiguity or a rejected measurement must not enter the wait.
fn selected(input: &Input, q: &Output, first: Lead) -> Result<Option<Lead>, Handoff> {
    if !valid(&first, input.v_ego) {
        return Err(Handoff::Unconfirmed);
    }
    let id = if first.radar_track_id == 0 {
        let mut near = q.leads_center.iter().filter(|l| {
            (32..64).contains(&l.radar_track_id)
                && (l.d_rel - first.d_rel).abs() <= 1.
                && (l.v_rel - first.v_rel).abs() <= 1.
        });
        let Some(l) = near.next() else {
            return Ok(None);
        };
        if near.next().is_some() {
            return Err(Handoff::Unconfirmed);
        }
        l.radar_track_id
    } else {
        first.radar_track_id
    };
    measured(input, q, id)
        .filter(|l| (l.d_rel - first.d_rel).abs() <= 1. && (l.v_rel - first.v_rel).abs() <= 1.)
        .map(Some)
        .ok_or(Handoff::Unconfirmed)
}

fn continuous(prev: Lead, l: Lead, dt: f64) -> bool {
    (l.d_rel - prev.d_rel - 0.5 * (l.v_rel + prev.v_rel) * dt).abs() <= 0.75
        && (l.v_rel - prev.v_rel).abs() <= 1.5
        && (l.v_lead - prev.v_lead).abs() <= 1.5
}

fn closing(l: Lead) -> bool {
    l.v_rel <= 0. || l.a_lead_k < -0.1
}

impl Track {
    fn advance(&mut self, input: &Input, ns: u64, a: Lead) -> Result<bool, Handoff> {
        let dt = input.time_s - self.time;
        let fresh = ns != self.stamp;
        if !((fresh || !self.reused)
            && ns
                .checked_sub(self.stamp)
                .is_some_and(|gap| gap <= MAX_GAP_NS)
            && dt > 0.
            && dt <= MAX_SKEW_S + TIME_ROUNDING_S
            && continuous(self.last, a, dt)
            && (a.y_rel - self.last.y_rel).abs() <= 0.35
            && (a.d_path - self.last.d_path).abs() <= 0.35)
        {
            return Err(Handoff::Discontinuity);
        }
        self.last = a;
        self.time = input.time_s;
        self.stamp = ns;
        self.reused = !fresh;
        Ok(fresh)
    }
    fn step(
        old: Option<Self>,
        input: &Input,
        ns: u64,
        q: &Output,
    ) -> Result<(Self, Handoff), Handoff> {
        use Handoff::*;
        if ns == 0
            || !(0.0..=MAX_SKEW_S).contains(&input.radar_to_model_time_s.abs())
            || !input.time_s.is_finite()
            || (input.time_s - ns as f64 * 1e-9 - input.radar_to_model_time_s).abs()
                > TIME_ROUNDING_S
        {
            return Err(InvalidTime);
        }
        if !(12.0..=45.).contains(&input.v_ego)
            || !(0.0..=0.04).contains(&input.yaw_rate_rad_s.abs())
        {
            return Err(Road);
        }
        let first = q.lead_one.ok_or(NoPrimary)?;
        let current = if first.radar {
            selected(input, q, first)?
        } else {
            None
        };
        let id = old
            .map(|s| s.last.radar_track_id)
            .or_else(|| current.map(|l| l.radar_track_id))
            .ok_or(Unconfirmed)?;
        let a = measured(input, q, id).ok_or(Lost)?;
        if a.d_path.abs() > 0.8
            || a.y_rel.abs() > 1.25
            || a.v_lat.abs() > 2.5
            || a.v_lead < 5.
            || a.d_rel > input.v_ego * 2.5 + 5.
        {
            return Err(Lane);
        }
        let (lane, end) = ego_lane(&input.model, 0.8).ok_or(Lane)?;
        if a.d_rel > end {
            return Err(Lane);
        }
        lane.offset(a.d_rel, a.y_rel).ok_or(Lane)?;
        lane.offset(a.d_rel, -at(&input.model.position, a.d_rel).ok_or(Lane)?)
            .ok_or(Lane)?;
        let dt = old.map_or(0., |s| input.time_s - s.time);
        let mut s = old.unwrap_or(Self {
            last: a,
            time: input.time_s,
            stamp: ns,
            since: ns,
            samples: 0,
            reused: false,
            pass: None,
            pending: None,
            vision: false,
            published: false,
        });
        let fresh = old.is_none() || s.advance(input, ns, a)?;
        if !first.radar {
            if s.vision || s.pass.is_some() || s.pending.is_some() {
                return Err(Unconfirmed);
            }
            s.vision = true;
            return Ok((s, Vision));
        }
        if current.is_some_and(|l| l.radar_track_id == id) {
            s.vision = false;
            s.pass = None;
            s.pending = None;
            if fresh {
                s.samples = s.samples.saturating_add(1)
            }
            return Ok((s, Following));
        }
        if s.samples < MIN_SAMPLES || ns - s.since < MIN_SPAN_NS {
            return Err(ShortHistory);
        }
        if a.d_rel - first.d_rel <= 5. || crate::lead::duplicates_primary(&a, Some(&first)) {
            return Err(Duplicate);
        }
        if (s.pass.is_none() || s.pending.is_some() || !s.published)
            && (closing(first) || current.is_some_and(closing))
        {
            return Err(Closing);
        }
        if let Some((start, prior)) = s.pending {
            if ns - start > SCC_WAIT_NS || !continuous(prior, first, dt) {
                return Err(Unconfirmed);
            }
        }
        let Some(b) = current else {
            if s.pending.is_none() && s.pass.is_some_and(|prev| !continuous(prev, first, dt)) {
                return Err(Discontinuity);
            }
            // A remains fully measured every tick. Slot 0 is not an identity.
            // Wait for corroboration without publishing A during this interval.
            s.pending = Some((s.pending.map_or(ns, |p| p.0), first));
            return Ok((s, Pending));
        };
        if a.d_rel - b.d_rel <= 5. {
            return Err(Duplicate);
        }
        if s.pass.is_some_and(|prev| {
            prev.radar_track_id != b.radar_track_id
                || (s.pending.is_none() && !continuous(prev, b, dt))
        }) {
            return Err(Discontinuity);
        }
        // Preserve lead_margin (closing faster than 0.2 m/s) and the
        // stricter moving-engagement brake preview. Do not toggle slots
        // when the closing speed fluctuates about this boundary.
        if first.v_rel < -0.20 || b.v_rel < -0.20 {
            return Err(Closing);
        }
        // A late SCC match can flicker at the center-list boundary.
        // Require a second new observation before using this match.
        if s.pending.is_some() {
            if fresh {
                s.pass = Some(b);
                s.pending = None;
            }
            return Ok((s, Pending));
        }
        if fresh {
            s.pass = Some(b)
        }
        // Higher-priority stock decisions mask publication, not observation.
        if q.lead_two.is_some() || q.lead_cutin_risk.is_some() || !q.leads_cutin.is_empty() {
            return Ok((s, Occupied));
        }
        if !fresh && !s.published {
            return Ok((s, WaitingForFresh));
        }
        Ok((s, Added))
    }
}

impl Group1 {
    pub fn handoff(
        &mut self,
        input: &Input,
        radar_ns: Option<u64>,
        clear: bool,
        output: &mut Output,
    ) -> Handoff {
        let prior = self.former.take();
        let Some(ns) = radar_ns.filter(|_| clear) else {
            return Handoff::Disabled;
        };
        match Track::step(prior, input, ns, output) {
            Ok((mut track, state)) => {
                track.published = state == Handoff::Added;
                if track.published {
                    output.lead_two = Some(track.last)
                }
                self.former = Some(track);
                state
            }
            Err(reason) => reason,
        }
    }
}

#[cfg(test)]
mod tests;
