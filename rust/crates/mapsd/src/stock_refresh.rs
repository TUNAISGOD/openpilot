//! Model route ownership is keyed by the OEM observation, not the fact
//! that both the old and new routes happen to be stock routes.
use super::{
    car_state, output, Candidate, ControlPath, Motion, NavigationPosition, Position, Turn,
    MIN_SPEED,
};
use openpilot_navd::stock_turn::{DISTANCE_TOLERANCE, MIN_DISTANCE};
use std::path::Path;

/// A published control path remains bound to both the route epoch and the
/// selected path. Display geometry and display distances never grant a match.
pub(super) struct Tracking {
    pub(super) path: ControlPath,
    pub(super) motion: Motion,
    selection: u64,
    last_stock: f64,
    aligned: bool,
    course_at: f64,
    waiting_since: Option<f64>,
    pub(super) junction: Option<(Candidate, f64)>,
}

fn in_window(candidate: Candidate, distance: f64) -> bool {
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
        Some(Self {
            path,
            motion,
            course_at: now,
            selection: car
                .get_vehicle_navi_display_route()
                .get_display_start_mono_time(),
            last_stock: candidate.distance,
            aligned: in_window(candidate, distance),
            waiting_since: None,
            junction: Some((candidate, distance)),
        })
    }

    pub(super) fn renderable(&self) -> bool {
        self.aligned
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
        let mut heading_held = false;
        let motion = if let Some(m) = motion {
            self.course_at = now;
            m
        } else if let Some(fix) = vehicle.filter(|f| {
            locked
                && self.path.near_turn()
                && turn.city
                && f.speed >= MIN_SPEED
                && !f.bearing.is_finite()
                && (0. ..=2.).contains(&(now - self.course_at))
                && (0. ..=1.5).contains(&(now - f.fix_time))
        }) {
            // GPS can briefly lose course mid-corner. Never reuse coordinates,
            // extend the course deadline, initiate a match or publish a speed.
            heading_held = true;
            Motion {
                pose: Position {
                    longitude: fix.longitude,
                    latitude: fix.latitude,
                    bearing: self.motion.pose.bearing,
                },
                speed: fix.speed,
            }
        } else {
            return false;
        };
        let Some(distance) = self.path.advance(motion, now) else {
            return false;
        };
        if same.is_some_and(|c| (distance - c.distance).abs() > DISTANCE_TOLERANCE) {
            return false;
        }
        if !self.path.passed() {
            if let Some(c) = same {
                // The GPS projection can lead the odometer as the car cuts
                // the corner. Keep only an already aligned model inside the
                // junction tolerance. Never use this exception to acquire it.
                self.aligned = in_window(c, distance)
                    || (self.aligned && turn.city && distance <= DISTANCE_TOLERANCE);
                self.last_stock = c.distance;
            } else if self.last_stock > 5. || now - *self.waiting_since.get_or_insert(now) > 3. {
                // The OEM countdown can reach zero just before the mapped apex.
                // A withheld live candidate (lane/driver veto) is not passage.
                return false;
            }
        }
        self.motion = motion;
        self.junction = same
            .filter(|_| !heading_held && !self.path.passed() && distance >= MIN_DISTANCE)
            .map(|c| (c, distance));
        true
    }
}

#[derive(Default)]
pub(super) struct Refresh {
    lookup: Option<(Turn, f64)>,
    junction: Option<(Turn, bool, f64)>,
    active: Option<Turn>,
    // Keep the last successful owner through transient rendering failures.
    published: Option<Turn>,
    withdrawn: bool,
}

impl Refresh {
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

    #[test]
    fn corner_course_loss_is_bounded_and_after_passage_only_a_new_turn_can_supply_speed() {
        let (msg, mut tracked) = tracked_city();
        let car = msg.get_root_as_reader::<car_state::Reader>().unwrap();
        let candidate = tracked.junction.unwrap().0;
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
