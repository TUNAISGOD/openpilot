//! Model route ownership is keyed by the OEM observation, not the fact
//! that both the old and new routes happen to be stock routes.
use super::{
    car_state, output, Candidate, ControlPath, Motion, NavigationPosition, Position, Turn,
    MIN_SPEED,
};
use openpilot_mapsd::stock_route::{ControlRoute, DisplayPath};
use openpilot_navd::stock_turn::{CITY_TRACKING_WINDOW, DISTANCE_TOLERANCE, MIN_DISTANCE};
use std::path::Path;

// A 1 Hz vehicle fix can correct the extrapolated position by ~8 m.
// Only a continuous, already aligned approach may use the wider window.
const FIX_CORRECTION: f64 = 10.;

struct CityLead {
    start: f64,
    offset: f64,
    nearest: f64,
}

enum LeadUpdate {
    Continue,
    Converged,
    Jump,
}

impl CityLead {
    fn follow(&mut self, offset: f64, distance: f64) -> LeadUpdate {
        let correction = offset - self.offset;
        if distance - self.nearest > FIX_CORRECTION
            || (correction.abs() > FIX_CORRECTION && offset.abs() >= self.offset)
        {
            return LeadUpdate::Jump;
        }
        // A fix can remove a real bias in a single sample. Drop the extra
        // allowance and recheck ordinary alignment on this very sample.
        if offset <= 0. || correction.abs() > FIX_CORRECTION {
            return LeadUpdate::Converged;
        }
        self.offset = offset;
        self.nearest = self.nearest.min(distance);
        LeadUpdate::Continue
    }
}

#[derive(Clone, Copy)]
pub(super) struct Junction {
    pub(super) candidate: Candidate,
    pub(super) distance: f64,
    pub(super) proven_city_lead: bool,
}

/// A published control path remains bound to both the route epoch and the
/// selected path. Display geometry and display distances never grant a match.
pub(super) struct Tracking {
    pub(super) path: ControlPath,
    pub(super) motion: Motion,
    selection: u64,
    last_stock: f64,
    stock_at: f64,
    city_lead: Option<CityLead>,
    suspended: bool,
    aligned: bool,
    course_at: f64,
    vehicle_only: bool,
    waiting_since: Option<f64>,
    pub(super) junction: Option<Junction>,
}

pub(super) fn in_window(candidate: Candidate, distance: f64) -> bool {
    let window = if candidate.turn.city {
        (candidate.distance * 0.10).clamp(10., 22.)
    } else {
        (candidate.distance * 0.20).clamp(15., 30.)
    };
    (candidate.distance - distance).abs() <= window
}

impl Tracking {
    pub(super) fn new(
        mut path: ControlPath,
        candidate: Candidate,
        motion: Motion,
        car: car_state::Reader<'_>,
        now: f64,
    ) -> Option<Self> {
        let distance = path.advance(motion, now)?;
        let aligned = in_window(candidate, distance);
        // A lead just below 10 m can grow on the next fix. Require 10 m of
        // actual approach below, independently of the size of the first bias.
        let city_lead = (candidate.turn.city && aligned && candidate.distance > distance)
            .then_some(CityLead {
                start: candidate.distance,
                offset: candidate.distance - distance,
                nearest: distance,
            });
        Some(Self {
            path,
            motion,
            course_at: now,
            vehicle_only: false,
            selection: car
                .get_vehicle_navi_display_route()
                .get_display_start_mono_time(),
            last_stock: candidate.distance,
            stock_at: now,
            city_lead,
            aligned,
            suspended: false,
            waiting_since: None,
            junction: Some(Junction {
                candidate,
                distance,
                proven_city_lead: false,
            }),
        })
    }

    pub(super) fn renderable(&self) -> bool {
        self.aligned && !self.suspended
    }

    pub(super) fn locked(&self) -> bool {
        self.path.passed() || (self.path.near_turn() && self.renderable())
    }

    pub(super) fn can_replace(&self, old: &Self) -> bool {
        self.renderable()
            && if self.path.turn == old.path.turn {
                self.path.extends_ramp(&old.path)
            } else {
                old.path.passed()
            }
    }

    pub(super) fn follow(
        &mut self,
        car: car_state::Reader<'_>,
        candidate: Option<Candidate>,
        motion: Option<Motion>,
        vehicle: Option<NavigationPosition>,
        now: f64,
    ) -> bool {
        let route = car.get_vehicle_navi_display_route();
        let turn = self.path.turn;
        let same = candidate.filter(|c| c.turn == turn);
        let locked = self.locked();
        let opposite = if turn.side == 1 {
            car.get_right_blinker()
        } else {
            car.get_left_blinker()
        };
        if !car.get_can_valid()
            || car.get_can_timeout()
            || car.get_gear_shifter() != Ok(car_state::GearShifter::Drive)
            || route.get_status() != 2
            || route.get_start_mono_time() != turn.epoch
            || ((now * 1e9) as u64)
                .checked_sub(turn.stamp)
                .is_none_or(|age| {
                    age > if turn.city {
                        openpilot_navd::stock_turn::CITY_AGE_NS
                    } else {
                        openpilot_navd::stock_turn::RAMP_AGE_NS
                    }
                })
            || route.get_display_start_mono_time() != self.selection
            || (route.get_display_status() != 2
                && !(route.get_display_status() == 0 && same.is_some()))
            || (same.is_none()
                && !self.path.passed()
                && (!locked
                    || route.get_turn_mono_time() == turn.stamp
                    || (route.get_display_turn_mono_time() == turn.stamp
                        && !route.get_turn_connectable()
                        && route.get_display_turn_distance() > 2.)))
            || opposite
            || (!turn.city
                && (car.get_gas_pressed()
                    || car.get_brake_pressed()
                    || !car.get_vehicle_navi_curve_route_active()
                    || car.get_vehicle_navi_curve_route_state() != 1
                    || !car.get_vehicle_navi_curve_road_allowed()))
        {
            return false;
        }
        let elapsed = now - self.course_at;
        if let Some(c) = same {
            // A gap in the fused pose must not lengthen the allowed step
            // between two successive OEM observations.
            let moved = self.last_stock - c.distance;
            let speed = self.motion.speed.max(f64::from(car.get_v_ego()));
            if turn.city && !(0. ..=speed * (now - self.stock_at) + 2.).contains(&moved) {
                return false;
            }
            self.last_stock = c.distance;
            self.stock_at = now;
        }
        let proven_lead = self.aligned
            && same.is_some()
            && self
                .city_lead
                .as_ref()
                .is_some_and(|lead| lead.start - self.last_stock >= 10.);
        let motion = if let Some(m) = motion {
            self.course_at = now;
            self.vehicle_only = false;
            m
        } else if let Some(fix) = vehicle.filter(|f| {
            locked
                && self.path.near_turn()
                && turn.city
                && f.speed >= MIN_SPEED
                // carState can recover one frame before the fused position.
                // Only bridge an existing course hold on a brand-new fix.
                && (!f.bearing.is_finite()
                    || (self.vehicle_only && proven_lead && f.fix_time > self.course_at && now - f.fix_time <= 0.1))
                && (0. ..=2.).contains(&elapsed)
                && (0. ..=1.5).contains(&(now - f.fix_time))
        }) {
            // GPS can briefly lose course mid-corner. Never reuse coordinates,
            // extend the course deadline, initiate a match or publish a speed.
            self.vehicle_only = true;
            Motion {
                pose: Position {
                    longitude: fix.longitude,
                    latitude: fix.latitude,
                    bearing: if fix.bearing.is_finite() {
                        fix.bearing
                    } else {
                        self.motion.pose.bearing
                    },
                },
                speed: fix.speed,
            }
        } else if proven_lead && !locked
            && (0. ..=1.).contains(&elapsed)
        {
            // Keep the original polyline for a brief fix gap. Publish neither
            // geometry nor a junction, and never move the recovery deadline.
            self.suspended = true;
            self.junction = None;
            return true;
        } else {
            return false;
        };
        self.suspended = false;
        let Some(distance) = self.path.advance(motion, now) else {
            return false;
        };
        let mut continuing = false;
        if let Some(c) = same {
            let offset = c.distance - distance;
            if let Some(lead) = &mut self.city_lead {
                match lead.follow(offset, distance) {
                    LeadUpdate::Continue => {}
                    LeadUpdate::Converged => self.city_lead = None,
                    LeadUpdate::Jump => return false,
                }
            }
            // Require a strict initial match, then at least 10 m of the
            // same countdown before surviving a shrinking window. Never
            // transfer this exception to a new turn, path or opposite bias.
            continuing = proven_lead && self.city_lead.is_some() && offset <= CITY_TRACKING_WINDOW;
            if !(offset.abs() <= DISTANCE_TOLERANCE || continuing) {
                return false;
            }
            if !self.path.passed() {
                self.aligned = in_window(c, distance)
                    || continuing
                    || (self.aligned && turn.city && distance <= DISTANCE_TOLERANCE);
            }
        } else if !self.path.passed()
            && (self.last_stock > 5. || now - *self.waiting_since.get_or_insert(now) > 3.)
        {
            // The OEM countdown can reach zero just before the mapped apex.
            // A withheld live candidate (lane/driver veto) is not passage.
            return false;
        }
        self.motion = motion;
        self.junction = same
            .filter(|_| {
                !self.vehicle_only
                    && !self.path.passed()
                    && !car.get_standstill()
                    && motion.speed >= MIN_SPEED
                    && distance >= MIN_DISTANCE
            })
            .map(|candidate| Junction {
                candidate,
                distance,
                proven_city_lead: continuing,
            });
        true
    }
}

// Pin both the junction and its first outgoing edge across a loss of
// position. A fresh lookup may start on another segment of the approach.
#[derive(Clone, Copy)]
struct CityBranch {
    turn: Turn,
    selection: u64,
    edge: [[f64; 2]; 2],
}

impl CityBranch {
    fn read(path: &DisplayPath, turn: Turn, selection: u64) -> Option<Self> {
        let at = path.turn?;
        let index = path.points.iter().position(|&p| p == at)?;
        Some(Self {
            turn,
            selection,
            edge: [at, *path.points.get(index + 1)?],
        })
    }

    fn permits(self, next: Self) -> bool {
        self.turn.epoch != next.turn.epoch
            || self.turn.stamp != next.turn.stamp
            || (self.turn == next.turn
                && self.selection == next.selection
                && self
                    .edge
                    .iter()
                    .zip(next.edge)
                    .all(|(a, b)| (a[0] - b[0]).hypot(a[1] - b[1]) < 1e-6))
    }
}

#[derive(Default)]
pub(super) struct Refresh {
    city_branch: Option<CityBranch>,
    lookup: Option<(Turn, f64)>,
    junction: Option<(Turn, bool, f64)>,
    active: Option<Turn>,
    // Keep the last successful owner through transient rendering failures.
    published: Option<Turn>,
    withdrawn: bool,
}

impl Refresh {
    pub(super) fn acquire(
        &mut self,
        route: ControlRoute,
        candidate: Candidate,
        motion: Motion,
        car: car_state::Reader<'_>,
        now: f64,
    ) -> Option<Tracking> {
        let branch = if candidate.turn.city {
            let next = CityBranch::read(
                &route.path,
                candidate.turn,
                car.get_vehicle_navi_display_route()
                    .get_display_start_mono_time(),
            )?;
            if self.city_branch.is_some_and(|old| !old.permits(next)) {
                return None;
            }
            Some(next)
        } else {
            None
        };
        let path = ControlPath::from_route(route, motion, candidate)?;
        let tracking = Tracking::new(path, candidate, motion, car, now)?;
        if branch.is_some() {
            self.city_branch = branch;
        }
        Some(tracking)
    }

    pub(super) fn reset_match(&mut self) {
        self.lookup = None;
        self.junction = None;
    }

    pub(super) fn lost_match(&mut self, turn: Turn) {
        self.junction = None;
        // A rematch of this owner can publish immediately. An independent
        // lookup for the next turn still has its own 2 Hz budget.
        if self.lookup.is_some_and(|(last, _)| last == turn) {
            self.lookup = None;
        }
    }

    // Keep the 2 Hz mapRenderState cadence, with immediate cancellation
    // on passage, a driver veto, or a different owner.
    pub(super) fn junction_due(&mut self, turn: Turn, valid: bool, now: f64) -> bool {
        if self
            .junction
            .is_some_and(|(old, active, due)| old == turn && valid == active && now < due)
        {
            return false;
        }
        self.junction = Some((turn, valid, now + 0.5));
        true
    }

    pub(super) fn lookup_due(&mut self, turn: Turn, now: f64) -> bool {
        if self
            .lookup
            .is_some_and(|(old, next)| old == turn && now < next)
        {
            return false;
        }
        self.lookup = Some((turn, now + 0.5));
        true
    }

    pub(super) fn withdraw(&mut self, offered: Option<Turn>, out: &Path) -> bool {
        if self.published.is_none() || self.published == offered {
            return false;
        }
        self.published = None;
        self.withdrawn = true;
        self.active = None;
        if let Err(error) = output::withdraw(out) {
            eprintln!("mapsd: withdraw stock map: {error}");
        }
        true
    }

    pub(super) fn publish(&mut self, out: &Path, map: &output::Map) -> std::io::Result<()> {
        // A polling reader can miss the initial withdrawal. Keep the marker
        // through tile errors, slow renders and retries until a map is live.
        if !map.valid && self.published.is_some() && self.published != self.active {
            self.published = None;
            self.withdrawn = true;
        }
        if self.withdrawn && !map.valid {
            return output::withdraw(out);
        }
        output::write(out, map)?;
        if map.valid {
            self.published = self.active;
            self.withdrawn = false;
        }
        Ok(())
    }

    pub(super) fn update(&mut self, active: Option<Turn>) -> bool {
        let changed = self.active != active;
        self.active = active;
        changed
    }
}

// Diagnostics only. In particular, display selection and preview distance
// must never grant the model a turn or a speed target.
pub(super) fn waiting_reason(
    car: Option<car_state::Reader<'_>>,
    moving: bool,
    now: f64,
) -> &'static str {
    let Some(car) = car else { return "route" };
    let route = car.get_vehicle_navi_display_route();
    match route.get_status() {
        3 => return "stock_recalculating",
        2 => (),
        _ => return "route",
    }
    if let Some(candidate) = Candidate::read(car, (now * 1e9) as u64) {
        let opposite = if candidate.turn.side == 1 {
            car.get_right_blinker()
        } else {
            car.get_left_blinker()
        };
        return if car.get_brake_pressed() || car.get_gas_pressed() {
            "stock_pedal"
        } else if opposite {
            "stock_opposite"
        } else if !moving {
            "stock_position"
        } else if !candidate.turn.city {
            "stock_exit_pending"
        } else {
            "stock_match_pending"
        };
    }
    let interrupted =
        route.get_display_continuity_lost() && route.get_display_start_mono_time() != 0;
    match route.get_display_status() {
        1 if interrupted => "stock_selection_expired",
        1 => "stock_wait_selection",
        4 => "stock_position",
        2 if openpilot_navd::stock_turn::ramp_distance_conflict(car) => "stock_distance_conflict",
        2 if interrupted && route.get_display_turn_mono_time() == 0 => "stock_reacquiring",
        2 if route.get_display_turn_distance()
            > if route.get_display_city_turn() {
                openpilot_navd::stock_turn::CITY_MAX_DISTANCE
            } else {
                openpilot_navd::stock_turn::RAMP_MAX_DISTANCE
            } as f32 =>
        {
            "stock_outside_window"
        }
        _ => "stock_wait_turn",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reroute_replaces_the_model_map_even_when_both_turns_have_the_same_side() {
        let file = std::env::temp_dir().join(format!("mapsd-route-{}.map", std::process::id()));
        let a = Turn {
            epoch: 1,
            stamp: 2,
            city: true,
            side: 1,
        };
        let b = Turn {
            epoch: 3,
            stamp: 4,
            ..a
        };
        let c = Turn {
            stamp: 5,
            side: 2,
            ..b
        };
        let mut refresh = Refresh::default();
        assert!(refresh.lookup_due(a, 10.));
        assert!(refresh.update(Some(a)));
        let mut map = output::Map {
            rendered_ns: 10_000_000_000,
            valid: true,
            route_id: 0,
            image: vec![42; output::MAP_BYTES],
        };
        refresh.publish(&file, &map).unwrap();
        assert!(!refresh.lookup_due(a, 10.1));
        assert!(!refresh.withdraw(Some(a), &file));
        assert!(output::live(&file, 10_100_000_000));
        assert!(refresh.withdraw(Some(b), &file));
        assert!(!output::live(&file, 10_100_000_000));
        assert!(output::read(&file).unwrap().image.iter().all(|&px| px == 0));
        assert!(refresh.lookup_due(b, 10.1));
        assert!(refresh.update(Some(b)));
        // The new route matched immediately, but its tile fetch and then
        // its first render failed before the badge polled the file.
        map.valid = false;
        map.image.fill(0);
        map.rendered_ns += 100_000_000;
        refresh.publish(&file, &map).unwrap();
        map.rendered_ns += 100_000_000;
        refresh.publish(&file, &map).unwrap();
        let withdrawn = output::read(&file).unwrap();
        assert!(!withdrawn.valid);
        assert_eq!((withdrawn.rendered_ns, withdrawn.route_id), (0, 0));
        map.valid = true;
        map.image.fill(42);
        refresh.publish(&file, &map).unwrap();
        assert!(output::live(&file, 10_200_000_000));
        // Ordinary gaps within a single turn retain the existing badge hold.
        map.valid = false;
        map.image.fill(0);
        refresh.publish(&file, &map).unwrap();
        assert_eq!(output::read(&file).unwrap().rendered_ns, map.rendered_ns);
        assert!(refresh.update(None));
        assert!(refresh.withdraw(None, &file));
        assert!(!refresh.withdraw(None, &file));
        assert!(!refresh.lookup_due(b, 10.3));
        assert!(refresh.lookup_due(c, 10.3));
        assert!(!output::live(&file, 10_300_000_000));
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn diagnostics_distinguish_a_withheld_exit_from_selection_loss_and_recovery() {
        let mut msg = capnp::message::Builder::new_default();
        let mut car = msg.init_root::<car_state::Builder>();
        car.set_can_valid(true);
        car.set_gear_shifter(car_state::GearShifter::Drive);
        car.set_vehicle_navi_junction_type(1);
        car.set_vehicle_navi_junction_side(2);
        car.set_vehicle_navi_junction_distance(8.);
        for (status, display, distance, stamp, interrupted, expected) in [
            (2, 2, 329.34, 2, false, "stock_distance_conflict"),
            (2, 1, 0., 0, true, "stock_selection_expired"),
            (2, 2, 0., 0, true, "stock_reacquiring"),
            (3, 3, 0., 0, true, "stock_recalculating"),
        ] {
            let mut nav = car.reborrow().init_vehicle_navi_display_route();
            nav.set_status(status);
            nav.set_start_mono_time(1);
            nav.set_display_status(display);
            nav.set_display_start_mono_time(1);
            nav.set_display_continuity_lost(interrupted);
            nav.set_display_turn_side(if stamp > 0 { 2 } else { 0 });
            nav.set_display_turn_distance(distance);
            nav.set_display_turn_mono_time(stamp);
            assert_eq!(
                waiting_reason(Some(car.reborrow_as_reader()), true, 1.),
                expected
            );
            assert!(Candidate::read(car.reborrow_as_reader(), 1_000_000_000).is_none());
        }
    }

    #[test]
    fn morning_sequence_distinguishes_expiry_from_recalculation_and_no_guidance() {
        let mut msg = capnp::message::Builder::new_default();
        let mut car = msg.init_root::<car_state::Builder>();
        car.set_can_valid(true);
        car.set_gear_shifter(car_state::GearShifter::Drive);
        for (status, display, distance, reason) in [
            (2, 2, 926., "stock_outside_window"),
            (2, 1, 0., "stock_wait_selection"),
            (3, 3, 0., "stock_recalculating"),
            (1, 1, 0., "route"),
            (2, 2, 0., "stock_wait_turn"),
        ] {
            let mut nav = car.reborrow().init_vehicle_navi_display_route();
            nav.set_status(status);
            nav.set_display_status(display);
            nav.set_display_turn_distance(distance);
            assert_eq!(
                waiting_reason(Some(car.reborrow_as_reader()), true, 1.),
                reason
            );
            assert!(Candidate::read(car.reborrow_as_reader(), 1_000_000_000).is_none());
        }
    }

    fn tracked_city() -> (
        capnp::message::Builder<capnp::message::HeapAllocator>,
        Tracking,
    ) {
        let mut msg = capnp::message::Builder::new_default();
        let mut car = msg.init_root::<car_state::Builder>();
        car.set_can_valid(true);
        car.set_gear_shifter(car_state::GearShifter::Drive);
        let mut r = car.reborrow().init_vehicle_navi_display_route();
        r.set_status(2);
        r.set_display_status(2);
        r.set_start_mono_time(100);
        r.set_display_start_mono_time(110);
        let c = Candidate {
            turn: Turn {
                epoch: 100,
                stamp: 120,
                side: 2,
                city: true,
            },
            distance: 6.,
        };
        let m = Motion {
            pose: Position {
                latitude: -6. / 111195.,
                longitude: 0.,
                bearing: 0.,
            },
            speed: 4.,
        };
        let path = ControlPath::new(
            openpilot_mapsd::stock_route::DisplayPath {
                points: vec![[0., -0.001], [0., 0.], [0.001, 0.]],
                turn: Some([0., 0.]),
            },
            m,
            c,
        )
        .unwrap();
        let tracked = Tracking::new(path, c, m, car.into_reader(), 1.).unwrap();
        (msg, tracked)
    }

    fn city_motion(distance: f64) -> Motion {
        Motion {
            pose: Position {
                latitude: -distance / 111195.,
                longitude: 0.,
                bearing: 0.,
            },
            speed: 13.,
        }
    }

    fn approach(car: car_state::Reader<'_>, city: bool, stock: f64, map: f64) -> Tracking {
        let c = Candidate {
            turn: Turn {
                epoch: 100,
                stamp: 120,
                side: 2,
                city,
            },
            distance: stock,
        };
        let m = city_motion(map);
        let path = ControlPath::new(
            DisplayPath {
                points: vec![[0., -0.004], [0., 0.], [0.001, 0.]],
                turn: Some([0., 0.]),
            },
            m,
            c,
        )
        .unwrap();
        Tracking::new(path, c, m, car, 1.).unwrap()
    }

    #[test]
    fn confirmed_city_approach_survives_shrinking_window_and_fix_corrections() {
        let (msg, _) = tracked_city();
        let car = msg.get_root_as_reader::<car_state::Reader>().unwrap();
        let mut s06 = approach(car, true, 216.1, 197.5);
        for i in 1..=15 {
            let stock = 216.1 - 10. * f64::from(i);
            let bias = if i == 3 {
                11.6
            } else if i < 10 {
                18.6
            } else {
                23.5
            };
            let c = Candidate {
                turn: s06.path.turn,
                distance: stock,
            };
            assert!(s06.follow(
                car,
                Some(c),
                Some(city_motion(stock - bias)),
                None,
                1. + f64::from(i)
            ));
            assert!(s06.renderable() && s06.junction.is_some());
        }
        let mut s07 = approach(car, true, 299.5, 283.9);
        for (i, (stock, map)) in [
            (287., 269.),
            (275., 253.8),
            (268.9, 245.),
            (256., 231.),
            (243., 218.),
            (230., 205.),
            (217., 193.),
            (204.7, 176.8),
            (198.3, 167.9),
            (187.6, 166.8),
        ]
        .into_iter()
        .enumerate()
        {
            let c = Candidate {
                turn: s07.path.turn,
                distance: stock,
            };
            assert!(s07.follow(car, Some(c), Some(city_motion(map)), None, 2. + i as f64));
            assert!(s07.renderable());
            let j = s07.junction.unwrap();
            assert!(j.proven_city_lead);
            assert!(c
                .remaining_with_lead(c.turn, j.distance, c.distance, j.proven_city_lead)
                .is_some());
        }
        // No geometry or speed on missing fixes. The same validated path
        // can resume immediately without a second choice of junction.
        let c = Candidate {
            turn: s07.path.turn,
            distance: 181.,
        };
        assert!(s07.follow(car, Some(c), None, None, 11.5));
        assert!(!s07.renderable() && s07.junction.is_none());
        assert!(s07.follow(
            car,
            Some(Candidate {
                distance: 175.,
                ..c
            }),
            Some(city_motion(149.)),
            None,
            12.
        ));
        assert!(s07.renderable() && s07.junction.is_some());
    }

    #[test]
    fn gps_convergence_withdraws_only_the_extra_allowance() {
        let (msg, _) = tracked_city();
        let car = msg.get_root_as_reader::<car_state::Reader>().unwrap();
        for (initial, corrected) in [(10.5, 0.), (10.5, -0.5), (18., 7.5)] {
            let mut tr = approach(car, true, 220., 220. - initial);
            let mut c = tr.junction.unwrap().candidate;
            c.distance = 208.;
            assert!(tr.follow(car, Some(c), Some(city_motion(208. - initial)), None, 2.));
            assert!(tr.junction.unwrap().proven_city_lead);
            c.distance = 196.;
            let motion = city_motion(196. - corrected);
            // Use the projected distance for an exact zero despite earth-radius rounding.
            if corrected == 0. {
                c.distance = tr.path.distance(motion).unwrap();
            }
            assert!(tr.follow(car, Some(c), Some(motion), None, 3.));
            assert!(tr.renderable() && tr.city_lead.is_none());
            assert!(!tr.junction.unwrap().proven_city_lead);
            c.distance = 184.;
            assert!(tr.follow(car, Some(c), Some(city_motion(184.)), None, 4.));
            assert!(tr.renderable() && tr.junction.is_some());
            c.distance = 172.;
            assert!(!tr.follow(car, Some(c), Some(city_motion(141.)), None, 5.));
        }
    }

    #[test]
    fn city_lead_needs_real_approach_even_when_the_first_fix_is_just_below_ten_metres() {
        let (msg, _) = tracked_city();
        let car = msg.get_root_as_reader::<car_state::Reader>().unwrap();
        let mut tr = approach(car, true, 240., 230.5);
        let mut c = tr.junction.unwrap().candidate;
        assert!(!tr.junction.unwrap().proven_city_lead);
        for (i, (stock, bias)) in [(235., 15.), (230., 21.), (220., 29.), (210., 36.)]
            .into_iter()
            .enumerate()
        {
            c.distance = stock;
            assert!(tr.follow(
                car,
                Some(c),
                Some(city_motion(stock - bias)),
                None,
                2. + i as f64
            ));
            assert!(tr.renderable());
            assert_eq!(tr.junction.unwrap().proven_city_lead, stock <= 230.);
        }
        c.distance = 200.;
        assert!(!tr.follow(car, Some(c), Some(city_motion(159.9)), None, 6.));
        let mut tr = approach(car, true, 240., 218.5);
        c.distance = 231.;
        assert!(!tr.follow(car, Some(c), Some(city_motion(200.)), None, 2.));
        let mut tr = approach(car, true, 240., 241.);
        assert!(tr.city_lead.is_none());
        c.distance = 228.;
        assert!(!tr.follow(car, Some(c), Some(city_motion(197.)), None, 2.));
    }

    #[test]
    fn s07_city_lead_keeps_the_map_and_junction_together_at_fifty_kph() {
        let (msg, _) = tracked_city();
        let car = msg.get_root_as_reader::<car_state::Reader>().unwrap();
        let mut tr = approach(car, true, 168., 153.);
        let mut c = tr.junction.unwrap().candidate;
        let speed = 50. / 3.6;
        for i in 1..=80 {
            let bias = [15., 23., 31., 34., 37., 32., 35., 31.][(i - 1) / 10];
            let t = i as f64 * 0.1;
            c.distance = 168. - speed * t;
            let m = Motion {
                speed,
                ..city_motion(c.distance - bias)
            };
            assert!(tr.follow(car, Some(c), Some(m), None, 1. + t));
            assert!(tr.renderable());
            let j = tr.junction.unwrap();
            let d = c
                .remaining_with_lead(
                    j.candidate.turn,
                    j.distance,
                    j.candidate.distance,
                    j.proven_city_lead,
                )
                .unwrap();
            assert!((d - (c.distance - bias)).abs() < 0.01);
        }
    }

    #[test]
    fn lead_cannot_authorize_acquisition_ramps_jumps_or_recalculation() {
        let (mut msg, _) = tracked_city();
        let mut builder = msg.get_root::<car_state::Builder>().unwrap();
        builder.set_vehicle_navi_curve_route_active(true);
        builder.set_vehicle_navi_curve_route_state(1);
        builder.set_vehicle_navi_curve_road_allowed(true);
        let car = builder.reborrow_as_reader();
        assert!(!approach(car, true, 200., 175.).renderable());
        for (city, stock, map) in [
            (true, 288., 268.),  // OEM reversal
            (true, 248., 228.),  // impossible countdown step
            (true, 275., 240.),  // discontinuous projection
            (true, 275., 280.),  // map reversal
            (false, 275., 244.), // highway tolerance remains 30 m
        ] {
            let mut tr = approach(car, city, 299., 283.);
            let c = Candidate {
                turn: tr.path.turn,
                distance: 287.,
            };
            assert!(tr.follow(car, Some(c), Some(city_motion(266.)), None, 2.));
            assert!(!tr.follow(
                car,
                Some(Candidate {
                    distance: stock,
                    ..c
                }),
                Some(city_motion(map)),
                None,
                3.
            ));
        }
        let mut tr = approach(car, true, 299., 283.);
        let c = tr.junction.unwrap().candidate;
        assert!(!tr.follow(car, Some(c), None, None, 1.5));
        let mut tr = approach(car, true, 299., 283.);
        let c = Candidate {
            distance: 287.,
            ..c
        };
        assert!(tr.follow(car, Some(c), Some(city_motion(271.)), None, 2.));
        assert!(tr.follow(car, Some(c), None, None, 2.5));
        assert!(!tr.follow(car, Some(c), None, None, 3.1));
        for bad in [282., 276.] {
            let mut tr = approach(car, true, 299., 283.);
            let mut c = tr.junction.unwrap().candidate;
            c.distance = 287.;
            assert!(tr.follow(car, Some(c), Some(city_motion(271.)), None, 2.));
            c.distance = 281.;
            assert!(tr.follow(car, Some(c), None, None, 2.5));
            c.distance = bad;
            assert!(!tr.follow(car, Some(c), None, None, 2.51));
        }
        for reason in 0..4 {
            let (mut msg, _) = tracked_city();
            let mut car = msg.get_root::<car_state::Builder>().unwrap();
            let mut tr = approach(car.reborrow_as_reader(), true, 299., 283.);
            let mut c = tr.junction.unwrap().candidate;
            match reason {
                0 => car
                    .reborrow()
                    .get_vehicle_navi_display_route()
                    .set_status(3),
                1 => car
                    .reborrow()
                    .get_vehicle_navi_display_route()
                    .set_display_start_mono_time(111),
                2 => car.set_left_blinker(true),
                _ => c.turn.side = 1,
            }
            assert!(!tr.follow(
                car.into_reader(),
                Some(c),
                Some(city_motion(283.)),
                None,
                1.1
            ));
        }
    }

    #[test]
    fn same_city_observation_can_only_rematch_the_original_outgoing_edge() {
        let (_, tr) = tracked_city();
        let turn = tr.path.turn;
        let branch = |at, exit| {
            CityBranch::read(
                &DisplayPath {
                    points: vec![[0., -0.001], [0., at], [0.001, exit]],
                    turn: Some([0., at]),
                },
                turn,
                110,
            )
            .unwrap()
        };
        let old = branch(0., 0.);
        assert!(old.permits(branch(0., 0.)));
        for offset in [-0.0002, 0.0002] {
            assert!(!old.permits(branch(offset, offset)));
            assert!(!old.permits(branch(0., offset)));
        }
        assert!(!old.permits(CityBranch {
            selection: 111,
            ..old
        }));
        assert!(old.permits(CityBranch {
            turn: Turn { stamp: 220, ..turn },
            ..branch(0.0002, 0.0002)
        }));
    }

    #[test]
    fn recovered_vehicle_course_bridges_only_an_existing_hold_without_speed() {
        let (msg, mut ordinary) = tracked_city();
        let car = msg.get_root_as_reader::<car_state::Reader>().unwrap();
        let mut tr = approach(car, true, 140., 128.);
        let mut c = tr.junction.unwrap().candidate;
        for i in 1..=10 {
            c.distance -= 12.;
            assert!(tr.follow(
                car,
                Some(c),
                Some(city_motion(c.distance - 12.)),
                None,
                1. + f64::from(i)
            ));
        }
        c.distance = 15.;
        let fix = NavigationPosition {
            latitude: -3. / 111195.,
            longitude: 0.,
            bearing: f64::NAN,
            speed: 4.,
            time: 11.5,
            fix_time: 11.5,
        };
        assert!(tr.follow(car, Some(c), None, Some(fix), 11.5));
        let recovered = NavigationPosition {
            bearing: 0.,
            fix_time: 12.5,
            time: 12.5,
            ..fix
        };
        assert!(tr.follow(car, Some(c), None, Some(recovered), 12.51));
        assert!(tr.renderable() && tr.junction.is_none());
        assert!(!tr.follow(car, Some(c), None, Some(recovered), 12.62));
        let c = ordinary.junction.unwrap().candidate;
        assert!(ordinary.follow(
            car,
            Some(c),
            None,
            Some(NavigationPosition {
                time: 1.5,
                fix_time: 1.5,
                ..fix
            }),
            1.5
        ));
        assert!(!ordinary.follow(
            car,
            Some(c),
            None,
            Some(NavigationPosition {
                time: 2.5,
                fix_time: 2.5,
                ..recovered
            }),
            2.51
        ));
    }

    #[test]
    fn corner_course_loss_is_bounded_and_after_passage_only_a_new_turn_can_supply_speed() {
        let (msg, mut tracked) = tracked_city();
        let car = msg.get_root_as_reader::<car_state::Reader>().unwrap();
        let candidate = tracked.junction.unwrap().candidate;
        let fix = NavigationPosition {
            latitude: -2. / 111195.,
            longitude: 0.,
            bearing: f64::NAN,
            speed: 4.,
            time: 1.4,
            fix_time: 1.4,
        };
        assert!(tracked.follow(car, Some(candidate), None, Some(fix), 1.5));
        assert!(tracked.junction.is_none());
        let mut m = tracked.motion;
        m.pose = Position {
            longitude: 5. / 111195.,
            latitude: 0.,
            bearing: 65.,
        };
        assert!(tracked.follow(car, Some(candidate), Some(m), None, 2.));
        assert!(tracked.path.passed() && tracked.junction.is_none());
        let next = Candidate {
            turn: Turn {
                stamp: 200,
                ..candidate.turn
            },
            distance: 180.,
        };
        assert!(tracked.follow(car, Some(next), Some(m), None, 2.2));
        assert!(tracked.junction.is_none() && tracked.renderable());
        assert!(tracked.follow(
            car,
            None,
            None,
            Some(NavigationPosition {
                fix_time: 3.5,
                longitude: 7. / 111195.,
                latitude: 0.,
                ..fix
            }),
            3.6
        ));
        assert!(tracked.path.passed() && tracked.junction.is_none());
        assert!(!tracked.follow(
            car,
            None,
            None,
            Some(NavigationPosition {
                fix_time: 4.5,
                longitude: 10. / 111195.,
                latitude: 0.,
                ..fix
            }),
            4.6
        ));
    }

    #[test]
    fn post_turn_route_cancellation_gear_change_and_expired_selection_withdraw_immediately() {
        for abort in 0..7 {
            let (mut msg, mut tracked) = tracked_city();
            let mut car = msg.get_root::<car_state::Builder>().unwrap();
            let mut m = tracked.motion;
            m.pose = Position {
                longitude: 5. / 111195.,
                latitude: 0.,
                bearing: 90.,
            };
            assert!(tracked.follow(car.reborrow_as_reader(), None, Some(m), None, 1.2));
            match abort {
                0 => car
                    .reborrow()
                    .get_vehicle_navi_display_route()
                    .set_status(1),
                1 => car
                    .reborrow()
                    .get_vehicle_navi_display_route()
                    .set_status(3),
                2 => car.set_gear_shifter(car_state::GearShifter::Park),
                3 => car.set_gear_shifter(car_state::GearShifter::Reverse),
                4 => car
                    .reborrow()
                    .get_vehicle_navi_display_route()
                    .set_display_start_mono_time(111),
                5 => car.set_can_timeout(true),
                _ => car.set_left_blinker(true),
            }
            assert!(!tracked.follow(car.into_reader(), None, Some(m), None, 1.3));
        }
    }

    #[test]
    fn an_unpassed_turn_keeps_ownership_until_the_mapped_turn_is_passed() {
        let (msg, mut old) = tracked_city();
        let car = msg.get_root_as_reader::<car_state::Reader>().unwrap();
        let (_, mut next) = tracked_city();
        next.path.turn.stamp += 1;
        let mut motion = old.motion;
        motion.pose.latitude = -4. / 111195.;
        let current = Candidate {
            turn: old.path.turn,
            distance: 4.,
        };
        let upcoming = Candidate {
            turn: next.path.turn,
            distance: 180.,
        };
        assert!(old.follow(car, Some(current), Some(motion), None, 1.1));
        assert!(old.follow(car, Some(upcoming), Some(motion), None, 1.2));
        assert!(old.renderable() && !old.path.passed());
        assert!(!next.can_replace(&old));
        motion.pose.latitude = 0.;
        motion.pose.longitude = 5. / 111195.;
        motion.pose.bearing = 90.;
        assert!(old.follow(car, Some(upcoming), Some(motion), None, 1.5));
        assert!(next.can_replace(&old));
    }

    #[test]
    fn failed_tracking_does_not_delay_a_new_junction_publication() {
        let (msg, mut old) = tracked_city();
        let mut refresh = Refresh::default();
        let turn = old.path.turn;
        assert!(refresh.lookup_due(turn, 1.));
        assert!(refresh.junction_due(turn, true, 1.));
        let car = msg.get_root_as_reader::<car_state::Reader>().unwrap();
        assert!(!old.follow(car, None, None, None, 1.1));
        refresh.lost_match(turn);
        assert!(refresh.lookup_due(turn, 1.2));
        assert!(refresh.junction_due(turn, true, 1.2));
        let next = Turn {
            stamp: turn.stamp + 1,
            ..turn
        };
        assert!(refresh.lookup_due(next, 1.3));
        refresh.lost_match(turn);
        assert!(!refresh.lookup_due(next, 1.4));
    }

    #[test]
    fn a_confirmed_city_or_exit_keeps_geometry_but_no_speed_through_a_light() {
        for city in [true, false] {
            let (mut msg, _) = tracked_city();
            let mut car = msg.get_root::<car_state::Builder>().unwrap();
            car.set_vehicle_navi_curve_route_active(true);
            car.set_vehicle_navi_curve_route_state(1);
            car.set_vehicle_navi_curve_road_allowed(true);
            let mut path = approach(car.reborrow_as_reader(), city, 61., 61.);
            let mut candidate = path.junction.unwrap().candidate;
            car.set_standstill(true);
            car.set_v_ego(-0.00028);
            for t in 2..=67 {
                let motion = Motion {
                    speed: 0.,
                    ..city_motion(61.)
                };
                assert!(path.follow(
                    car.reborrow_as_reader(),
                    Some(candidate),
                    Some(motion),
                    None,
                    t as f64
                ));
                assert!(path.renderable() && path.junction.is_none());
            }
            car.set_standstill(false);
            for (t, speed) in [(68., 0.5), (69., 1.9), (70., 3.5)] {
                car.set_v_ego(speed as f32);
                candidate.distance -= speed;
                let motion = Motion {
                    speed,
                    ..city_motion(candidate.distance)
                };
                assert!(path.follow(
                    car.reborrow_as_reader(),
                    Some(candidate),
                    Some(motion),
                    None,
                    t
                ));
                assert!(path.renderable());
                assert_eq!(path.junction.is_some(), speed >= MIN_SPEED);
            }
            car.set_left_blinker(true);
            assert!(!path.follow(
                car.into_reader(),
                Some(candidate),
                Some(city_motion(55.)),
                None,
                70.1
            ));
        }
    }

    #[test]
    fn active_to_hold_clears_speed_immediately_and_valid_handover_does_not_withdraw() {
        let a = Turn {
            epoch: 1,
            stamp: 2,
            city: true,
            side: 2,
        };
        let b = Turn { stamp: 3, ..a };
        let mut refresh = Refresh::default();
        assert!(refresh.junction_due(a, true, 1.));
        assert!(!refresh.junction_due(a, true, 1.1));
        assert!(refresh.junction_due(a, false, 1.15));
        assert!(!refresh.junction_due(a, false, 1.2));
        assert!(refresh.junction_due(b, true, 1.3));
        let file = std::env::temp_dir().join(format!("mapsd-handover-{}.map", std::process::id()));
        let mut map = output::Map {
            rendered_ns: 1_000_000_000,
            valid: true,
            route_id: 0,
            image: vec![20; output::MAP_BYTES],
        };
        refresh.update(Some(a));
        refresh.publish(&file, &map).unwrap();
        assert!(!refresh.withdraw(Some(a), &file));
        refresh.update(Some(b));
        assert!(output::live(&file, 1_100_000_000));
        map.rendered_ns += 100_000_000;
        refresh.publish(&file, &map).unwrap();
        assert!(!refresh.withdraw(Some(b), &file));
        assert!(output::live(&file, 1_150_000_000));
        // A failed handover cannot leave either the prior map or a badge hold.
        refresh.update(Some(a));
        map.valid = false;
        refresh.publish(&file, &map).unwrap();
        assert_eq!(output::read(&file).unwrap().rendered_ns, 0);
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn rejected_live_turn_cannot_fall_back_to_a_corner_hold() {
        let (mut msg, mut tracked) = tracked_city();
        let mut car = msg.get_root::<car_state::Builder>().unwrap();
        let mut r = car.reborrow().get_vehicle_navi_display_route();
        r.set_display_turn_mono_time(tracked.path.turn.stamp);
        r.set_display_turn_distance(5.);
        r.set_turn_connectable(false);
        let mut m = tracked.motion;
        m.pose.longitude = 1. / 111195.;
        m.pose.latitude = 0.;
        m.pose.bearing = 45.;
        assert!(!tracked.follow(car.into_reader(), None, Some(m), None, 1.1));
    }
}
