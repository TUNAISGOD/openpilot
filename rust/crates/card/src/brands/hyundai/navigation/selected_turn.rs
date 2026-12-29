//! NX4 selected-route ADASIS city turns for mapsd. Independent of the
//! camera, cruise, and ATC navigation state.
use super::{
    curve::{STUB_EXIT_BRANCH_TYPE, STUB_MERGE_BRANCH_TYPE},
    display_route::Route,
};
use openpilot_can::Packet;

const SECOND: u64 = 1_000_000_000;
pub(super) const CITY_MAX_DISTANCE: f64 = 300.;
pub(super) const FOLLOWUP_GAP: f64 = 120.;
pub(super) const ROUTE_AGE: u64 = 360 * SECOND;
pub(super) const MOVING_AGE: u64 = 180 * SECOND;
pub(super) const RAMP_AGE: u64 = 150 * SECOND;
// A distant initial A9 must still go through the independent approach matcher.
const DIRECT_AGE: u64 = 45 * SECOND;
const MIN_APPROACH_REPEAT: u64 = 50_000_000;
const MIN_SELECTION_RECONFIRMATION: u64 = 10 * SECOND;
const SAME_TURN_DISTANCE: f64 = 15.;
const NEARBY_BRANCH_DISTANCE: f64 = 60.;
const APPROACH_ANGLE_TOLERANCE: f64 = 10.;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ApproachEvidence {
    pub(crate) path: u8,
    pub(crate) selection_epoch: u64,
    pub(crate) side: u8,
    pub(crate) distance: f64,
    pub(crate) first_seen: u64,
    pub(crate) last_seen: u64,
    pub(crate) selection_stamp: u64,
    pub(crate) initial_distance: u16,
}

struct ApproachPoint {
    moving: u64,
    target: f64,
    angle: f64,
    initial_distance: u16,
    first_seen: u64,
    last_seen: u64,
}

#[derive(Default)]
enum ApproachProgress {
    #[default]
    Waiting,
    First(ApproachPoint),
    // A later maneuver may not take the place of the first one in this route epoch.
    Rejected,
}

#[derive(Default)]
struct Approach {
    route: Route,
    selection_epoch: u64,
    first_branch: Option<f64>,
    progress: ApproachProgress,
}

impl Approach {
    fn reject(&mut self) {
        self.progress = ApproachProgress::Rejected;
    }

    fn observe_branch(&mut self, target: f64) {
        self.first_branch = Some(self.first_branch.map_or(target, |first| first.min(target)));
        if let ApproachProgress::First(point) = &self.progress {
            if target - point.target < NEARBY_BRANCH_DISTANCE {
                self.reject();
            }
        }
    }

    fn observe_turn(&mut self, target: f64, angle: f64, offset: u16, stamp: u64) {
        if self.selection_epoch == 0 || stamp < self.selection_epoch {
            return;
        }
        let in_initial_range =
            (451..=1500).contains(&offset) && (45. ..=135.).contains(&angle.abs());
        match &mut self.progress {
            ApproachProgress::Waiting => {
                if !self.route.includes(stamp)
                    || !in_initial_range
                    || self
                        .first_branch
                        .is_some_and(|branch| branch - target < NEARBY_BRANCH_DISTANCE)
                {
                    self.reject();
                    return;
                }
                self.progress = ApproachProgress::First(ApproachPoint {
                    moving: 0,
                    target,
                    angle,
                    initial_distance: offset,
                    first_seen: stamp,
                    last_seen: stamp,
                });
            }
            ApproachProgress::First(point) => {
                let gap = target - point.target;
                if gap.abs() < SAME_TURN_DISTANCE {
                    if (point.angle - angle).abs() > APPROACH_ANGLE_TOLERANCE
                        || !(45. ..=135.).contains(&angle.abs())
                    {
                        self.reject();
                    } else if in_initial_range
                        && f64::from(point.initial_distance.abs_diff(offset)) < SAME_TURN_DISTANCE
                        && stamp > point.last_seen
                        && fresh(stamp, point.first_seen, DIRECT_AGE)
                    {
                        point.last_seen = stamp;
                    }
                } else if gap < NEARBY_BRANCH_DISTANCE
                    || (point.angle.signum() != angle.signum()
                        && gap <= 0.06 * f64::from(point.initial_distance.max(offset)))
                {
                    self.reject();
                }
            }
            ApproachProgress::Rejected => {}
        }
    }
}

#[derive(Clone, Copy)]
struct Point {
    moving: u64,
    near: bool,
    last_seen: u64,
    predecessor: Option<u64>,
    target: f64,
    angle: f64,
    stamp: u64,
    ambiguous: bool,
}

impl Point {
    fn confirmed(self) -> bool {
        !self.ambiguous && self.last_seen.saturating_sub(self.stamp) >= MIN_APPROACH_REPEAT
    }
}

#[derive(Default)]
pub struct SelectedTurn {
    tick: u64,
    odometer: f64,
    selection: Option<(u8, u64)>,
    road: Option<(u8, u64)>,
    position: Option<u64>,
    points: Vec<Point>,
    // Only a turn actually offered on this selection can anchor its successor.
    offered: Option<Point>,
    approach: Approach,
}

fn fresh(now: u64, stamp: u64, limit: u64) -> bool {
    now.checked_sub(stamp).is_some_and(|age| age <= limit)
}

impl SelectedTurn {
    pub(crate) fn set_approach_route(&mut self, route: Route) {
        if self.approach.route != route {
            self.points.clear();
            self.offered = None;
            self.approach = Approach {
                route,
                ..Approach::default()
            };
        }
    }

    pub(crate) fn approach_evidence(&self, control_side: u8) -> Option<ApproachEvidence> {
        let ApproachProgress::First(point) = &self.approach.progress else {
            return None;
        };
        let (path, selection_stamp) = self.selection?;
        let distance = point.target - self.odometer;
        (control_side == 0
            && self.tick.checked_sub(point.last_seen)? > DIRECT_AGE
            && fresh(self.tick, point.first_seen, ROUTE_AGE)
            && point.moving <= MOVING_AGE
            && (1. ..=CITY_MAX_DISTANCE).contains(&distance)
            && point.last_seen - point.first_seen >= MIN_APPROACH_REPEAT
            && selection_stamp.checked_sub(point.first_seen)? >= MIN_SELECTION_RECONFIRMATION
            && fresh(self.tick, selection_stamp, ROUTE_AGE))
        .then_some(ApproachEvidence {
            path,
            selection_epoch: self.approach.selection_epoch,
            side: if point.angle < 0. { 1 } else { 2 },
            distance,
            first_seen: point.first_seen,
            last_seen: point.last_seen,
            selection_stamp,
            initial_distance: point.initial_distance,
        })
    }

    pub(crate) fn buffered_followup(&self) -> bool {
        self.points
            .first()
            .is_some_and(|p| !p.near && !fresh(self.tick, p.stamp, DIRECT_AGE))
    }

    pub fn candidate_stamp(&self) -> u64 {
        self.points.first().map_or(0, |point| point.stamp)
    }

    pub fn update(
        &mut self,
        packets: &[Packet],
        bus: u8,
        now: u64,
        speed: f64,
        valid: bool,
    ) -> Option<(u8, f64)> {
        if !valid || !speed.is_finite() {
            self.reset();
            return None;
        }
        if self.tick != 0 && !fresh(now, self.tick, SECOND / 2) {
            self.reset();
        }
        if self.tick != 0 {
            if speed >= 1. {
                let delta = now - self.tick;
                for point in &mut self.points {
                    point.moving += delta;
                }
                if let ApproachProgress::First(point) = &mut self.approach.progress {
                    point.moving += delta;
                }
            }
            self.odometer += speed.max(0.) * (now - self.tick) as f64 / SECOND as f64;
        }
        self.tick = now;
        if !self
            .selection
            .is_some_and(|(_, stamp)| fresh(now, stamp, ROUTE_AGE))
        {
            if self.selection.is_some() {
                self.approach.reject();
            }
            self.selection = None;
            self.points.clear();
            self.offered = None;
        }
        for packet in packets
            .iter()
            .filter(|p| fresh(now, p.mono_time, SECOND / 2))
        {
            for frame in packet
                .frames
                .iter()
                .filter(|f| f.bus == bus && f.data.len() == 8)
            {
                self.consume(frame.address, frame.data.as_slice(), packet.mono_time);
            }
        }
        if !self.live(now) {
            if self.approach.selection_epoch != 0 {
                self.approach.reject();
            }
            self.points.clear();
            self.offered = None;
            return None;
        }
        if let ApproachProgress::First(point) = &self.approach.progress {
            let unconfirmed = point.last_seen - point.first_seen < MIN_APPROACH_REPEAT;
            if !fresh(now, point.first_seen, ROUTE_AGE)
                || point.moving > MOVING_AGE
                || (unconfirmed && !fresh(now, point.first_seen, DIRECT_AGE))
                || point.target - self.odometer < 1.
            {
                self.approach.reject();
            }
        }
        // Keep a just-passed/ambiguous turn as a blocker while traversing it.
        // Buffer repeated later observations on the same live selection, but
        // never turn an unconfirmed distant first point into a control source.
        self.points.retain(|p| {
            fresh(
                now,
                p.stamp,
                if p.near || (p.predecessor.is_some() && p.confirmed()) {
                    ROUTE_AGE
                } else {
                    DIRECT_AGE
                },
            ) && p.moving <= MOVING_AGE
                && p.target >= self.odometer - 20.
        });
        let p = self.points.first_mut()?;
        // Resolve a provisional link as soon as this point reaches the front.
        // A direct offer within 45 s must not certify its own predecessor.
        p.predecessor = p.predecessor.filter(|&stamp| {
            self.offered.is_some_and(|prior| {
                prior.stamp == p.stamp
                    || (prior.stamp == stamp
                        && prior.confirmed()
                        && prior.target + 20. < self.odometer)
            })
        });
        let remaining = p.target - self.odometer;
        if p.ambiguous {
            self.offered = None;
            return None;
        }
        if now.saturating_sub(p.stamp) < SECOND || !(1. ..=CITY_MAX_DISTANCE).contains(&remaining) {
            return None;
        }
        if !p.near && !fresh(now, p.stamp, DIRECT_AGE) && p.predecessor.is_none() {
            return None;
        }
        self.offered = Some(*p);
        Some((if p.angle < 0. { 1 } else { 2 }, remaining))
    }

    fn reset(&mut self) {
        let route = self.approach.route;
        *self = Self::default();
        self.approach.route = route;
        if matches!(route, Route::Active(_)) {
            self.approach.reject();
        }
    }

    fn live(&self, now: u64) -> bool {
        self.road
            .is_some_and(|(kind, stamp)| matches!(kind, 0 | 5) && fresh(now, stamp, SECOND))
            && self.position.is_some_and(|stamp| fresh(now, stamp, SECOND))
    }

    fn consume(&mut self, address: u32, data: &[u8], stamp: u64) {
        let Ok(bytes) = <[u8; 8]>::try_from(data) else {
            return;
        };
        let raw = u64::from_le_bytes(bytes);
        let offset = (raw & 8191) as u16;
        let path = ((raw >> 13) & 63) as u8;
        match address {
            0x4A3 => {
                let kind = bytes[0] & 7;
                self.road = Some((kind, stamp));
                if !matches!(kind, 0 | 5) {
                    self.offered = None;
                    self.points.clear();
                }
                if self.approach.selection_epoch != 0 && !matches!(kind, 0 | 5) {
                    self.approach.reject();
                }
            }
            0x4B4 => {
                self.position = (offset != 8191 && (raw >> 21) & 511 < 510).then_some(stamp);
                if self.position.is_none() {
                    self.offered = None;
                    self.points.clear();
                }
                if self.approach.selection_epoch != 0 && self.position.is_none() {
                    self.approach.reject();
                }
            }
            0x4B9 if raw != u64::MAX => {
                let route = (raw >> 22) & 3;
                let selected =
                    (route == 1 && !matches!(path, 0 | 63) && offset != 8191).then_some(path);
                if let Route::Active(epoch) = self.approach.route {
                    if stamp >= epoch {
                        if selected.is_none()
                            || (self.approach.selection_epoch != 0
                                && self.selection.map(|p| p.0) != selected)
                        {
                            self.approach.reject();
                        } else if self.approach.selection_epoch == 0 {
                            self.approach.selection_epoch = stamp;
                        }
                    }
                }
                if self.selection.map(|p| p.0) != selected || selected.is_none() {
                    self.points.clear();
                    self.offered = None;
                }
                self.selection = selected.map(|path| (path, stamp));
            }
            0x4BF
                if matches!(
                    u32::from(bytes[3]),
                    STUB_EXIT_BRANCH_TYPE | STUB_MERGE_BRANCH_TYPE
                ) && self.approach.selection_epoch != 0
                    && stamp >= self.approach.selection_epoch
                    && (1..=2000).contains(&offset)
                    && self.selection.is_some_and(|(selected, at)| {
                        selected == path && fresh(stamp, at, ROUTE_AGE)
                    }) =>
            {
                self.approach
                    .observe_branch(self.odometer + f64::from(offset));
            }
            0x4BF
                if self.live(stamp)
                    && self.selection.is_some_and(|(selected, at)| {
                        selected == path && fresh(stamp, at, ROUTE_AGE)
                    })
                    && bytes[3] == 0xA9
                    && (raw >> 21) & 7 == 0 =>
            {
                if bytes[4] & 8 == 0 {
                    self.approach.reject();
                    self.selection = None;
                    self.points.clear();
                    self.offered = None;
                    return;
                }
                let angle = f64::from(bytes[5] as i8) * 1.40625;
                // An unsigned tight turn can block the extra approach even
                // though the original junction queue never selects it.
                if (1..=2000).contains(&offset) && angle.abs() > 135. {
                    self.approach
                        .observe_branch(self.odometer + f64::from(offset));
                }
                if !(1..=2000).contains(&offset) || !(45. ..=135.).contains(&angle.abs()) {
                    return;
                }
                let target = self.odometer + f64::from(offset);
                if self
                    .points
                    .first()
                    .is_some_and(|point| point.stamp < self.approach.selection_epoch)
                {
                    self.approach.reject();
                }
                self.approach.observe_turn(target, angle, offset, stamp);
                if let Some(point) = self
                    .points
                    .iter_mut()
                    .find(|p| (p.target - target).abs() < 15.)
                {
                    point.near |= offset <= 450;
                    if (point.angle - angle).abs() <= APPROACH_ANGLE_TOLERANCE {
                        point.last_seen = point.last_seen.max(stamp);
                    } else {
                        point.predecessor = None;
                    }
                    point.ambiguous |= point.angle.signum() != angle.signum();
                    return;
                }
                let predecessor = self
                    .points
                    .iter()
                    .rev()
                    .copied()
                    .find(|p| p.target < target)
                    .or(self.offered)
                    .filter(|p| {
                        // Record order at first sight. The prior turn may only
                        // be confirmed on approach, after this burst. Promotion
                        // still requires that confirmed turn to have been offered.
                        self.approach.route.includes(p.stamp)
                            && !p.ambiguous
                            && p.stamp < stamp
                            && target - p.target >= FOLLOWUP_GAP
                    })
                    .map(|p| p.stamp);
                let mut point = Point {
                    moving: 0,
                    predecessor,
                    last_seen: stamp,
                    near: offset <= 450,
                    target,
                    angle,
                    stamp,
                    ambiguous: false,
                };
                for other in &mut self.points {
                    if (other.target - target).abs() < 60. && (other.angle + angle).abs() > 135. {
                        other.ambiguous = true;
                        point.ambiguous = true;
                    }
                }
                self.points.push(point);
                self.points
                    .sort_unstable_by(|a, b| a.target.total_cmp(&b.target));
                self.points.truncate(32);
            }
            _ => (),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openpilot_can::Frame;

    fn frame(address: u32, raw: u64) -> Frame {
        Frame {
            address,
            bus: 0,
            data: raw.to_le_bytes().to_vec(),
        }
    }

    fn tick(decoder: &mut SelectedTurn, ms: u64, frames: Vec<Frame>) -> Option<(u8, f64)> {
        let t = ms * 1_000_000;
        decoder.update(
            &[Packet {
                mono_time: t,
                frames,
            }],
            0,
            t,
            10.,
            true,
        )
    }

    fn active_turn() -> SelectedTurn {
        let mut decoder = SelectedTurn::default();
        assert!(tick(
            &mut decoder,
            1000,
            vec![
                frame(0x4A3, 0),
                frame(0x4B4, 1),
                frame(0x4B9, 1 << 22 | 8 << 13),
                frame(0x4B9, u64::MAX),
                frame(0x4BF, 64 << 40 | 8 << 32 | 0xA9 << 24 | 8 << 13 | 100),
            ]
        )
        .is_none());
        for ms in [1250, 1500, 1750] {
            assert!(tick(&mut decoder, ms, vec![frame(0x4B4, 1)]).is_none());
        }
        assert_eq!(
            tick(&mut decoder, 2000, vec![frame(0x4A3, 0)]),
            Some((2, 90.))
        );
        decoder
    }

    #[test]
    fn selected_turn_counts_down_ignores_padding_and_clears_on_reroute() {
        let mut decoder = active_turn();
        assert_eq!(
            tick(&mut decoder, 2250, vec![frame(0x4B9, u64::MAX)]),
            Some((2, 87.5))
        );
        assert_eq!(
            tick(&mut decoder, 2500, vec![frame(0x4B9, 2 << 22 | 8 << 13)]),
            None
        );
    }

    #[test]
    fn loses_turn_when_position_or_odometry_is_stale() {
        let mut decoder = active_turn();
        assert_eq!(
            tick(&mut decoder, 2500, vec![frame(0x4A3, 0)]),
            Some((2, 85.))
        );
        assert_eq!(tick(&mut decoder, 2751, vec![frame(0x4A3, 0)]), None);
        let mut decoder = active_turn();
        assert_eq!(
            tick(&mut decoder, 2501, vec![frame(0x4A3, 0), frame(0x4B4, 1)]),
            None
        );
    }

    const MS: u64 = 1_000_000;
    const PATH: u64 = 8 << 13;
    const ACTIVE: u64 = PATH | 1 << 22;
    const FIRST: u64 = 1550;
    const LAST: u64 = 1637;

    fn city(angle: i8, offset: u16) -> Frame {
        frame(
            0x4BF,
            (u64::from(angle as u8) << 40) | 8 << 32 | 0xA9 << 24 | PATH | u64::from(offset),
        )
    }

    fn drive(decoder: &mut SelectedTurn, ms: u64, speed: f64, frames: Vec<Frame>) -> Option<u8> {
        let mut live = vec![frame(0x4A3, 0), frame(0x4B4, 1)];
        live.extend(frames);
        decoder
            .update(
                &[Packet {
                    mono_time: ms * MS,
                    frames: live,
                }],
                0,
                ms * MS,
                speed,
                true,
            )
            .map(|(side, _)| side)
    }

    fn start(first: Frame, repeat: Frame, delay: u64) -> SelectedTurn {
        let mut decoder = SelectedTurn::default();
        decoder.set_approach_route(Route::Active(1100 * MS));
        drive(&mut decoder, 1100, 0., vec![frame(0x4B9, ACTIVE)]);
        drive(&mut decoder, FIRST, 0., vec![first]);
        drive(&mut decoder, FIRST + delay, 0., vec![repeat]);
        decoder
    }

    fn continue_driving(decoder: &mut SelectedTurn, to: u64, speed: f64, confirm: bool) {
        while decoder.tick < to * MS {
            let ms = (decoder.tick / MS + 250).min(to);
            let selection = if confirm {
                vec![frame(0x4B9, ACTIVE)]
            } else {
                vec![]
            };
            drive(decoder, ms, speed, selection);
        }
    }

    #[test]
    fn city_deadlines_include_stops_only_in_wall_time() {
        for (speed, limit) in [(1., 180_000), (0., 360_000)] {
            let mut decoder = start(city(-64, 210), city(-64, 210), 100);
            continue_driving(&mut decoder, FIRST + limit, speed, true);
            assert_eq!(decoder.candidate_stamp(), FIRST * MS);
            continue_driving(&mut decoder, FIRST + limit + 101, speed, true);
            assert_eq!(decoder.candidate_stamp(), 0);
        }
    }

    #[test]
    fn approach_keeps_only_the_original_first_turn_past_legacy_expiry() {
        let mut decoder = start(city(-65, 1058), city(-65, 1058), 39);
        drive(&mut decoder, LAST, 0., vec![city(-65, 1058)]);
        drive(&mut decoder, 2000, 16., vec![city(-58, 1226)]);
        continue_driving(&mut decoder, 42_500, 16., true);
        // A distant turn can still be in the legacy queue when the first turn ages out.
        drive(&mut decoder, 42_750, 16., vec![city(65, 1998)]);
        continue_driving(&mut decoder, FIRST + 45_000, 20., false);
        assert_eq!(decoder.candidate_stamp(), FIRST * MS);
        assert!(decoder.approach_evidence(0).is_none());
        assert_eq!(drive(&mut decoder, FIRST + 45_001, 20., vec![]), None);
        assert_eq!(decoder.candidate_stamp(), 2000 * MS);
        continue_driving(&mut decoder, 54_000, 20., false);
        assert_eq!(decoder.candidate_stamp(), 42_750 * MS);
        assert!(decoder.approach_evidence(1).is_none());
        let evidence = decoder.approach_evidence(0).unwrap();
        assert_eq!(evidence.side, 1);
        assert_eq!(evidence.first_seen, FIRST * MS);
        assert_eq!(evidence.last_seen, LAST * MS);
        assert_eq!(evidence.initial_distance, 1058);
        assert_eq!(evidence.selection_stamp, 42_500 * MS);
        assert!((1. ..=CITY_MAX_DISTANCE).contains(&evidence.distance));
        continue_driving(&mut decoder, 65_000, 20., false);
        assert!(matches!(
            decoder.approach.progress,
            ApproachProgress::Rejected
        ));
        assert!(decoder.approach_evidence(0).is_none());
    }

    #[test]
    fn approach_needs_matching_far_observations_and_a_later_selection() {
        for (first, repeat, delay) in [
            (city(-65, 1058), city(-65, 1058), 0),
            (city(-65, 1058), city(-65, 1058), 49),
            (city(-65, 1058), city(-65, 1073), 87),
            (city(-65, 1058), city(-51, 1058), 87),
            (city(-65, 1058), city(65, 1058), 87),
            (city(-65, 450), city(-65, 450), 87),
            (city(-65, 1501), city(-65, 1501), 87),
            (city(-31, 1058), city(-31, 1058), 87),
        ] {
            let mut decoder = start(first, repeat, delay);
            continue_driving(&mut decoder, 55_000, 16., true);
            assert!(decoder.approach_evidence(0).is_none());
        }

        let mut decoder = start(city(-65, 1058), city(-65, 1058), LAST - FIRST);
        continue_driving(&mut decoder, FIRST + 9999, 16., true);
        continue_driving(&mut decoder, 55_000, 16., false);
        assert!(decoder.approach_evidence(0).is_none());
    }

    #[test]
    fn approach_age_window_starts_at_last_observation_expiry_and_ends_at_first_plus_360s() {
        let mut decoder = start(city(-65, 1058), city(-65, 1058), LAST - FIRST);
        continue_driving(&mut decoder, LAST + 45_000, 20., true);
        assert_eq!(decoder.candidate_stamp(), 0);
        assert!(decoder.approach_evidence(0).is_none());
        continue_driving(&mut decoder, LAST + 45_001, 20., true);
        assert!(decoder.approach_evidence(0).is_some());
        continue_driving(&mut decoder, FIRST + 360_000, 0., true);
        assert!(decoder.approach_evidence(0).is_some());
        continue_driving(&mut decoder, FIRST + 360_001, 0., true);
        assert!(decoder.approach_evidence(0).is_none());
    }

    #[test]
    fn a_branch_before_or_near_the_first_turn_permanently_disqualifies_the_approach() {
        for (branch, before_first) in [
            (city(-65, 425), true),
            (city(65, 980), false),
            (city(-65, 1110), false),
            (city(120, 810), true),
            (city(-120, 1080), false),
            (frame(0x4BF, 0x49 << 24 | PATH | 900), true),
            (frame(0x4BF, 1 << 24 | PATH | 1100), false),
        ] {
            let mut decoder = SelectedTurn::default();
            decoder.set_approach_route(Route::Active(1100 * MS));
            drive(&mut decoder, 1100, 0., vec![frame(0x4B9, ACTIVE)]);
            let branch_time = if before_first { 1400 } else { 1800 };
            let mut frames = [
                (FIRST, city(-65, 1058)),
                (LAST, city(-65, 1058)),
                (branch_time, branch),
            ];
            frames.sort_by_key(|(at, _)| *at);
            for (at, frame) in frames {
                drive(&mut decoder, at, 0., vec![frame]);
            }
            continue_driving(&mut decoder, 55_000, 16., true);
            assert!(decoder.approach_evidence(0).is_none());
        }
    }

    #[test]
    fn same_epoch_cannot_rearm_after_invalidity_path_change_or_selection_expiry() {
        for interruption in [
            vec![frame(0x4B4, 8191), frame(0x4B4, 1)],
            vec![frame(0x4A3, 2), frame(0x4A3, 0)],
            vec![frame(0x4BF, 0xA9 << 24 | PATH | 1058)],
            vec![frame(0x4B9, (9 << 13) | 1 << 22)],
        ] {
            let mut decoder = start(city(-65, 1058), city(-65, 1058), LAST - FIRST);
            drive(&mut decoder, 1800, 0., interruption);
            drive(&mut decoder, 1850, 0., vec![frame(0x4B9, ACTIVE)]);
            drive(&mut decoder, 1900, 0., vec![city(-65, 1058)]);
            drive(&mut decoder, 2000, 0., vec![city(-65, 1058)]);
            continue_driving(&mut decoder, 55_000, 16., true);
            assert!(decoder.approach_evidence(0).is_none());
        }

        let mut decoder = start(city(-65, 1058), city(-65, 1058), LAST - FIRST);
        continue_driving(&mut decoder, 361_101, 0., false);
        drive(&mut decoder, 361_300, 0., vec![frame(0x4B9, ACTIVE)]);
        drive(&mut decoder, 361_400, 0., vec![city(-65, 1058)]);
        drive(&mut decoder, 361_500, 0., vec![city(-65, 1058)]);
        continue_driving(&mut decoder, 415_000, 16., true);
        assert!(decoder.approach_evidence(0).is_none());
    }

    #[test]
    fn repeated_distant_followups_survive_45_seconds_only_on_the_same_live_selection() {
        for offset in [451, 866, 2000] {
            let mut d = start(city(63, 187), city(63, 187), 80);
            drive(&mut d, 1800, 0., vec![city(52, offset)]);
            drive(&mut d, 1890, 0., vec![city(52, offset)]);
            // An early stop exercises the old 45 s wall-clock cutoff even at 451 m.
            continue_driving(&mut d, 48_000, 0., false);
            assert_eq!(d.points.len(), 2);
            let target_ms = 48_000 + u64::from(offset - 300) * 50;
            continue_driving(&mut d, target_ms - 1, 20., false);
            assert_ne!(d.offered.map(|p| p.stamp), Some(1800 * MS));
            // The 20 m guard for the previous turn takes priority.
            let at = target_ms.max(58_400);
            continue_driving(&mut d, at, 20., false);
            assert_eq!(d.candidate_stamp(), 1800 * MS);
            assert!(d.buffered_followup());
            assert_eq!(drive(&mut d, at + 1, 20., vec![]), Some(2));
            assert!(d.approach_evidence(0).is_none());
        }
    }

    #[test]
    fn a_single_predecessor_cannot_extend_an_early_direct_offer() {
        let mut d = SelectedTurn::default();
        d.set_approach_route(Route::Active(1100 * MS));
        drive(&mut d, 1100, 0., vec![frame(0x4B9, ACTIVE)]);
        drive(&mut d, 1300, 0., vec![city(63, 187)]);
        drive(&mut d, 1500, 0., vec![city(52, 866)]);
        drive(&mut d, 1600, 0., vec![city(52, 866)]);
        continue_driving(&mut d, 30_000, 20., true);
        assert_eq!(drive(&mut d, 30_100, 0., vec![]), Some(2));
        continue_driving(&mut d, 47_000, 0., true);
        assert_eq!(drive(&mut d, 47_100, 0., vec![]), None);
    }

    #[test]
    fn third_buffered_turn_requires_an_unbroken_chain_and_keeps_its_own_timestamp() {
        let mut d = start(city(63, 187), city(63, 187), 80);
        for (at, offset) in [(1800, 866), (2000, 1410)] {
            drive(&mut d, at, 0., vec![city(52, offset)]);
            drive(&mut d, at + 90, 0., vec![city(52, offset)]);
        }
        continue_driving(&mut d, 62_090, 10., false);
        assert_eq!(drive(&mut d, 62_100, 10., vec![]), Some(2));
        assert_eq!(d.candidate_stamp(), 1800 * MS);
        continue_driving(&mut d, 113_090, 10., false);
        assert_eq!(drive(&mut d, 113_100, 10., vec![]), Some(2));
        assert_eq!(d.candidate_stamp(), 2000 * MS);
    }

    #[test]
    fn stale_ambiguous_invalid_or_reselected_866m_turns_never_promote() {
        for veto in [
            vec![city(-52, 866)],
            vec![city(60, 905)],
            vec![frame(0x4BF, 0xA9 << 24 | PATH | 866)],
            vec![frame(0x4B9, PATH | 2 << 22)],
            vec![frame(0x4B9, 9 << 13 | 1 << 22)],
            vec![frame(0x4B4, 8191), frame(0x4B4, 1)],
            vec![frame(0x4A3, 2), frame(0x4A3, 0)],
        ] {
            let mut d = start(city(63, 187), city(63, 187), 80);
            drive(&mut d, 1800, 0., vec![city(52, 866)]);
            drive(&mut d, 1890, 0., vec![city(52, 866)]);
            drive(&mut d, 2100, 0., veto);
            continue_driving(&mut d, 62_000, 10., true);
            assert_eq!(drive(&mut d, 62_100, 10., vec![]), None);
        }
    }
}
