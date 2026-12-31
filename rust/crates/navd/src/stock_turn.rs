//! The OEM candidate is the authority for a local junction match.
use crate::position::NavigationPosition;
use openpilot_cereal::{
    car_capnp::car_state::{self, GearShifter},
    custom_capnp::noo_aux,
    log_capnp::event,
};

pub const DISTANCE_TOLERANCE: f64 = 30.;
/// Only a confirmed city approach may put the map point this far before the OEM point.
pub const CITY_TRACKING_WINDOW: f64 = DISTANCE_TOLERANCE + 10.;
pub const CITY_MAX_DISTANCE: f64 = 300.;
pub const RAMP_MAX_DISTANCE: f64 = 450.;
pub const MIN_DISTANCE: f64 = 1.;
pub const MIN_SPEED: f64 = 3.;
pub const CITY_AGE_NS: u64 = 360_000_000_000;
pub const RAMP_AGE_NS: u64 = 150_000_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Turn {
    pub epoch: u64,
    pub stamp: u64,
    pub side: u8,
    pub city: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Candidate {
    pub turn: Turn,
    pub distance: f64,
}

/// Model geometry has its own validity bit. Event.valid describes the
/// optional signal head, which is absent on several deployed models.
pub fn lane_evidence(event: event::Reader<'_>, now_ns: u64) -> Option<noo_aux::Reader<'_>> {
    let event::NooAux(Ok(lanes)) = event.which().ok()? else {
        return None;
    };
    (lanes.get_lane_valid() && now_ns.checked_sub(event.get_log_mono_time())? <= 250_000_000)
        .then_some(lanes)
}

// Use the physical point for the whole countdown. A map match is evidence
// of the exit, but switching odometers when the driver takes over causes jumps.
pub fn fork_distance(
    car: car_state::Reader<'_>,
    now: u64,
    lanes: Option<noo_aux::Reader<'_>>,
    matched: Option<(Turn, f64)>,
) -> Option<f64> {
    let side = car.get_vehicle_navi_junction_side();
    let distance = f64::from(car.get_vehicle_navi_fork_distance());
    if !car.get_can_valid()
        || car.get_can_timeout()
        || car.get_gear_shifter() != Ok(GearShifter::Drive)
        || !car.get_vehicle_navi_curve_road_allowed()
        || car.get_vehicle_navi_junction_type() != 1
        || !matches!(side, 1 | 2)
        || !(0. ..=600.).contains(&distance)
    {
        return None;
    }
    if car.get_vehicle_navi_fork_on_ramp()
        || matched.is_some_and(|(turn, metres)| {
            !turn.city && turn.side == side && (1. ..=600.).contains(&metres)
        })
    {
        return Some(distance);
    }

    // Frwinfo and the control point can disappear in the final metres.
    // A selected, same-side display point and live lane evidence are still
    // required on the mainline. This branch never returns a speed candidate.
    let lanes = lanes?;
    let route = car.get_vehicle_navi_display_route();
    let epoch = route.get_display_start_mono_time();
    let first = route.get_display_turn_mono_time();
    let last = route.get_display_turn_last_mono_time();
    let preview = f64::from(route.get_display_turn_distance());
    if !car.get_vehicle_navi_curve_route_active()
        || car.get_vehicle_navi_curve_route_state() != 1
        || route.get_status() != 2
        || route.get_start_mono_time() == 0
        || route.get_display_status() != 2
        || epoch < route.get_start_mono_time()
        || first < epoch
        || last < first
        || now.checked_sub(last)? > RAMP_AGE_NS
        || route.get_display_city_turn()
        || route.get_display_turn_side() != side
        || !(1. ..=2_000.).contains(&preview)
        || (preview - distance).abs() > 3.
    {
        return None;
    }
    // At <1 m card retires the control point and caps the preview at 1 m.
    // Only the independently measured, unpassed HUD point can show entry.
    if distance >= 1.
        && (!route.get_turn_connectable()
            || route.get_city_turn()
            || route.get_turn_side() != side
            || route.get_turn_mono_time() < epoch
            || now.checked_sub(route.get_turn_mono_time())? > RAMP_AGE_NS
            || f64::from(route.get_turn_distance()) != distance)
    {
        return None;
    }
    let confirmed = side == 2 && !car.get_left_blinker() && lanes.get_exit_signal_epoch() == epoch;
    let ambiguous = lanes.get_map_lane_count() > 1
        && lanes.get_leftmost_confirmed()
        && lanes.get_rightmost_confirmed();
    let signalling = !ambiguous
        && car.get_left_blinker() != car.get_right_blinker()
        && if side == 1 {
            car.get_left_blinker() && lanes.get_leftmost_confirmed()
        } else {
            car.get_right_blinker() && lanes.get_rightmost_confirmed()
        };
    (confirmed || signalling).then_some(distance)
}

/// A stopped car can lose its GPS course while retaining fresh coordinates.
/// Keep only the bearing, never the old position or a different path's course.
#[derive(Default)]
pub struct CityCourse(Option<(u64, NavigationPosition)>);

pub const STOP_COURSE_AGE: f64 = 180.;

impl CityCourse {
    pub fn update(
        &mut self,
        epoch: u64,
        now: f64,
        fix: Option<NavigationPosition>,
    ) -> Option<NavigationPosition> {
        let previous = self.0.take();
        if epoch == 0 {
            return None;
        }
        let mut fix =
            fix.filter(|p| p.fix_time > 0. && (0. ..=2.).contains(&(now - p.fix_time)))?;
        if (MIN_SPEED..=90.).contains(&fix.speed) && (0. ..=360.).contains(&fix.bearing) {
            self.0 = Some((epoch, fix));
        } else if (0. ..MIN_SPEED).contains(&fix.speed) {
            let (path, last) = previous?;
            let east = (fix.longitude - last.longitude) * last.latitude.to_radians().cos();
            let distance = 111_195. * east.hypot(fix.latitude - last.latitude);
            if path != epoch
                || fix.fix_time < last.fix_time
                || !(0. ..=STOP_COURSE_AGE).contains(&(now - last.fix_time))
                || !(0. ..=25.).contains(&distance)
            {
                return None;
            }
            fix.bearing = last.bearing;
            self.0 = previous;
        } else {
            return None;
        }
        Some(fix)
    }
}

/// A directional point can follow its taper. A larger gap is accepted only
/// when card separately published that nose as the control target, on the
/// selected path. Never compute a control distance from the display preview.
fn ramp_agrees(car: car_state::Reader<'_>) -> bool {
    let route = car.get_vehicle_navi_display_route();
    let nose = f64::from(route.get_turn_distance());
    let zone = f64::from(car.get_vehicle_navi_junction_distance());
    let point = f64::from(route.get_display_turn_distance());
    if !(0. ..=600.).contains(&zone) || !(MIN_DISTANCE..=2_000.).contains(&point) {
        return false;
    }
    if route.get_turn_distance() == car.get_vehicle_navi_junction_distance() {
        return (point - zone).abs() <= DISTANCE_TOLERANCE;
    }
    // The two decoders integrate distance on different clocks. Require
    // agreement to within 3 m and a bounded, forward-only taper lead.
    route.get_turn_connectable()
        && route.get_turn_side() == car.get_vehicle_navi_junction_side()
        && route.get_display_turn_side() == route.get_turn_side()
        && (0. ..=150.).contains(&(nose - zone))
        && (point - nose).abs() <= 3.
}

/// Also diagnose a withheld turn when the zone contradicts the selected stub.
pub fn ramp_distance_conflict(car: car_state::Reader<'_>) -> bool {
    let route = car.get_vehicle_navi_display_route();
    let point = f64::from(route.get_display_turn_distance());
    let zone = f64::from(car.get_vehicle_navi_junction_distance());
    route.get_display_status() == 2
        && !route.get_display_city_turn()
        && point >= MIN_DISTANCE
        && car.get_vehicle_navi_junction_type() == 1
        && matches!(car.get_vehicle_navi_junction_side(), 1 | 2)
        && (point - zone).abs() > DISTANCE_TOLERANCE
        && !ramp_agrees(car)
}

impl Turn {
    pub fn max_distance(self) -> f64 {
        if self.city {
            CITY_MAX_DISTANCE
        } else {
            RAMP_MAX_DISTANCE
        }
    }
}

impl Candidate {
    pub fn read(car: car_state::Reader<'_>, now_ns: u64) -> Option<Self> {
        let route = car.get_vehicle_navi_display_route();
        let turn = Turn {
            epoch: route.get_start_mono_time(),
            stamp: route.get_turn_mono_time(),
            side: route.get_turn_side(),
            city: route.get_city_turn(),
        };
        let distance = f64::from(route.get_turn_distance());
        let selected = route.get_display_start_mono_time();
        if !car.get_can_valid()
            || car.get_can_timeout()
            || car.get_gear_shifter() != Ok(GearShifter::Drive)
            || route.get_status() != 2
            || turn.epoch == 0
            || turn.stamp <= turn.epoch
            || (route.get_display_status() != 0
                && (route.get_display_status() != 2
                    || selected < turn.epoch
                    || turn.stamp < selected))
            || now_ns
                .checked_sub(turn.stamp)
                .is_none_or(|age| age > if turn.city { CITY_AGE_NS } else { RAMP_AGE_NS })
            || !matches!(turn.side, 1 | 2)
            || !(MIN_DISTANCE..=turn.max_distance()).contains(&distance)
        {
            return None;
        }
        if turn.city {
            // This value is already filtered by SelectedTurn for ambiguity,
            // current road class, valid position data and an upcoming point.
            if turn.side != car.get_vehicle_navi_map_turn_side() {
                return None;
            }
        } else if !car.get_vehicle_navi_curve_route_active()
            || car.get_vehicle_navi_curve_route_state() != 1
            || !car.get_vehicle_navi_curve_road_allowed()
            || !matches!(car.get_vehicle_navi_frw_info(), 1..=4)
            || car.get_vehicle_navi_junction_type() != 1
            || car.get_vehicle_navi_junction_side() != turn.side
            // Recheck older carState producers as well. The taper and the
            // directional point can have different first-observation stamps.
            || !ramp_agrees(car)
            || route.get_display_status() != 2
            || route.get_display_city_turn()
            || route.get_display_turn_side() != turn.side
            || route.get_display_turn_mono_time() < selected
            || route.get_display_turn_last_mono_time() < route.get_display_turn_mono_time()
            || now_ns
                .checked_sub(route.get_display_turn_last_mono_time())
                .is_none_or(|age| age > RAMP_AGE_NS)
        {
            return None;
        }
        Some(Self { turn, distance })
    }

    pub fn allows_map(
        self,
        car: car_state::Reader<'_>,
        lanes: Option<noo_aux::Reader<'_>>,
    ) -> bool {
        if self.turn.city {
            return if self.turn.side == 1 {
                !car.get_right_blinker()
            } else {
                !car.get_left_blinker()
            };
        }
        let epoch = car
            .get_vehicle_navi_display_route()
            .get_display_start_mono_time();
        self.turn.side == 2
            && !car.get_left_blinker()
            && !car.get_brake_pressed()
            && !car.get_gas_pressed()
            && epoch != 0
            && lanes.is_some_and(|lane| lane.get_exit_signal_epoch() == epoch)
    }

    pub fn allows_speed(
        self,
        car: car_state::Reader<'_>,
        lanes: Option<noo_aux::Reader<'_>>,
    ) -> bool {
        if car.get_gas_pressed() || car.get_brake_pressed() || !self.allows_map(car, lanes) {
            return false;
        }
        if let Some(lanes) = lanes.filter(|l| self.turn.city && l.get_map_lane_count() >= 2) {
            return if self.turn.side == 1 {
                !lanes.get_rightmost_confirmed() || car.get_left_blinker()
            } else {
                !lanes.get_leftmost_confirmed() || car.get_right_blinker()
            };
        }
        true
    }

    /// Correct the matched map distance with the latest decrement in the
    /// same stock candidate. Both distances are to fixed points on approach.
    pub fn remaining(self, turn: Turn, map_distance: f64, stock_distance: f64) -> Option<f64> {
        self.remaining_with_lead(turn, map_distance, stock_distance, false)
    }

    /// Only mapsd can attest to the same unambiguous branch and its approach
    /// history. A new lookup or an older publisher has no such evidence.
    pub fn remaining_with_lead(
        self,
        turn: Turn,
        map_distance: f64,
        stock_distance: f64,
        proven_city_lead: bool,
    ) -> Option<f64> {
        let lead = stock_distance - map_distance;
        let distance = self.distance - lead;
        let extended = proven_city_lead
            && turn.city
            && self.distance <= stock_distance
            && stock_distance <= CITY_MAX_DISTANCE
            && map_distance >= MIN_DISTANCE
            && (0. ..=CITY_TRACKING_WINDOW).contains(&lead);
        (self.turn == turn
            && (lead.abs() <= DISTANCE_TOLERANCE || extended)
            && distance >= MIN_DISTANCE)
            .then_some(distance)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_route_only_accepts_a_fresh_non_ambiguous_stock_turn() {
        let mut message = capnp::message::Builder::new_default();
        let mut car = message.init_root::<car_state::Builder>();
        car.set_can_valid(true);
        car.set_gear_shifter(GearShifter::Drive);
        let mut display = car.reborrow().init_vehicle_navi_display_route();
        display.set_status(2);
        display.set_start_mono_time(100);
        assert!(Candidate::read(car.reborrow_as_reader(), 300).is_none());

        let mut display = car.reborrow().get_vehicle_navi_display_route();
        display.set_turn_side(2);
        display.set_city_turn(true);
        display.set_turn_distance(80.);
        display.set_turn_mono_time(100);
        car.set_vehicle_navi_map_turn_side(2);
        assert!(Candidate::read(car.reborrow_as_reader(), 300).is_none());
        car.reborrow()
            .get_vehicle_navi_display_route()
            .set_turn_mono_time(101);
        let candidate = Candidate::read(car.reborrow_as_reader(), 300).unwrap();
        assert_eq!(candidate.remaining(candidate.turn, 50., 80.), Some(50.));
        assert_eq!(candidate.remaining(candidate.turn, 49.9, 80.), None);
        assert_eq!(
            candidate.remaining(
                Turn {
                    side: 1,
                    ..candidate.turn
                },
                50.,
                80.
            ),
            None
        );
        assert!(Candidate::read(car.reborrow_as_reader(), CITY_AGE_NS + 102).is_none());
        for status in [3, 1] {
            car.reborrow()
                .get_vehicle_navi_display_route()
                .set_status(status);
            assert!(Candidate::read(car.reborrow_as_reader(), 300).is_none());
        }
    }

    #[test]
    fn only_a_proven_city_lead_extends_the_published_distance_in_one_direction() {
        let mut candidate = Candidate {
            turn: Turn {
                epoch: 1,
                stamp: 2,
                side: 2,
                city: true,
            },
            distance: 95.,
        };
        let turn = candidate.turn;
        assert_eq!(candidate.remaining(turn, 69., 100.), None);
        for (map, proof, expected) in [
            (70., false, Some(65.)),
            (69., false, None),
            (69., true, Some(64.)),
            (60., true, Some(55.)),
            (59.99, true, None),
            (130., true, Some(125.)),
            (130.01, true, None),
            (f64::NAN, true, None),
        ] {
            assert_eq!(
                candidate.remaining_with_lead(turn, map, 100., proof),
                expected
            );
        }
        for other in [
            Turn { epoch: 3, ..turn },
            Turn { stamp: 4, ..turn },
            Turn { side: 1, ..turn },
        ] {
            assert!(candidate
                .remaining_with_lead(other, 69., 100., true)
                .is_none());
        }
        candidate.distance = 101.;
        assert!(candidate
            .remaining_with_lead(turn, 69., 100., true)
            .is_none());
        candidate.distance = 31.;
        assert!(candidate
            .remaining_with_lead(turn, 69., 100., true)
            .is_none());
        candidate.turn.city = false;
        candidate.distance = 95.;
        assert_eq!(
            candidate.remaining_with_lead(candidate.turn, 69., 100., true),
            None
        );
    }

    #[test]
    fn ramp_zone_cannot_relocate_the_directional_point_or_outlive_selection() {
        let mut message = capnp::message::Builder::new_default();
        let mut car = message.init_root::<car_state::Builder>();
        car.set_can_valid(true);
        car.set_gear_shifter(GearShifter::Drive);
        car.set_vehicle_navi_curve_route_active(true);
        car.set_vehicle_navi_curve_route_state(1);
        car.set_vehicle_navi_curve_road_allowed(true);
        car.set_vehicle_navi_frw_info(2);
        car.set_vehicle_navi_junction_type(1);
        car.set_vehicle_navi_junction_side(2);
        car.set_vehicle_navi_junction_distance(8.);
        car.set_right_blinker(true);
        let mut route = car.reborrow().init_vehicle_navi_display_route();
        route.set_status(2);
        route.set_start_mono_time(100);
        route.set_turn_side(2);
        route.set_turn_distance(8.);
        route.set_turn_mono_time(200);
        route.set_display_status(2);
        route.set_display_start_mono_time(100);
        route.set_display_turn_side(2);
        route.set_display_turn_mono_time(201);
        route.set_display_turn_last_mono_time(210);

        // Segment 103: an 8 m taper followed the 339 m right exit.
        for distance in [329.34, 38.01, f32::NAN, 0.] {
            car.reborrow()
                .get_vehicle_navi_display_route()
                .set_display_turn_distance(distance);
            assert!(Candidate::read(car.reborrow_as_reader(), 300).is_none());
        }
        car.reborrow()
            .get_vehicle_navi_display_route()
            .set_display_turn_distance(38.);
        let candidate = Candidate::read(car.reborrow_as_reader(), 200 + RAMP_AGE_NS).unwrap();
        assert_eq!(candidate.distance, 8.);
        assert_eq!(candidate.turn.stamp, 200);
        assert!(Candidate::read(car.reborrow_as_reader(), 201 + RAMP_AGE_NS).is_none());

        for status in [1, 3, 4] {
            car.reborrow()
                .get_vehicle_navi_display_route()
                .set_display_status(status);
            assert!(Candidate::read(car.reborrow_as_reader(), 300).is_none());
        }
        let mut route = car.reborrow().get_vehicle_navi_display_route();
        route.set_display_status(2);
        route.set_display_start_mono_time(201);
        assert!(Candidate::read(car.reborrow_as_reader(), 300).is_none());
        let mut route = car.reborrow().get_vehicle_navi_display_route();
        route.set_display_start_mono_time(100);
        route.set_display_turn_side(1);
        assert!(Candidate::read(car.reborrow_as_reader(), 300).is_none());
        car.reborrow()
            .get_vehicle_navi_display_route()
            .set_display_turn_side(2);
        car.set_vehicle_navi_junction_distance(7.);
        assert!(Candidate::read(car.reborrow_as_reader(), 300).is_none());
    }

    #[test]
    fn forward_taper_needs_a_matching_independent_nose() {
        let mut message = capnp::message::Builder::new_default();
        let mut car = message.init_root::<car_state::Builder>();
        car.set_can_valid(true);
        car.set_gear_shifter(GearShifter::Drive);
        car.set_vehicle_navi_curve_route_active(true);
        car.set_vehicle_navi_curve_route_state(1);
        car.set_vehicle_navi_curve_road_allowed(true);
        car.set_vehicle_navi_frw_info(2);
        car.set_vehicle_navi_junction_type(1);
        car.set_vehicle_navi_junction_side(2);
        for (zone, point, nose, valid) in [
            (573., 653., 653., true),
            (300., 445., 445., true),
            (0., 80., 80., true),
            // The HUD reaches entry, but the speed candidate stops at 1 m.
            (0., 1., 1., true),
            (0., 1., 0.999, true),
            (0., 1., 0., true),
            (8., 329., 329., false),
            (300., 260., 260., false),
            (200., 280., 200., false),
            (200., 280., 275., false),
            (200., 350., 351., false),
        ] {
            car.set_vehicle_navi_junction_distance(zone);
            let mut r = car.reborrow().init_vehicle_navi_display_route();
            r.set_status(2);
            r.set_start_mono_time(100);
            r.set_display_start_mono_time(100);
            r.set_display_status(2);
            r.set_turn_side(2);
            r.set_turn_distance(nose);
            r.set_turn_mono_time(200);
            r.set_display_turn_side(2);
            r.set_display_turn_distance(point);
            r.set_display_turn_mono_time(201);
            r.set_display_turn_last_mono_time(205);
            r.set_turn_connectable(true);
            assert_eq!(ramp_distance_conflict(car.reborrow_as_reader()), !valid);
            let candidate = Candidate::read(car.reborrow_as_reader(), 300);
            assert_eq!(
                candidate.map(|c| c.distance),
                (valid && (1. ..=450.).contains(&nose)).then_some(f64::from(nose))
            );
            car.reborrow()
                .get_vehicle_navi_display_route()
                .set_turn_connectable(false);
            assert!(Candidate::read(car.reborrow_as_reader(), 300).is_none());
        }
    }

    #[test]
    fn map_and_speed_have_distinct_driver_and_lane_guards() {
        let mut message = capnp::message::Builder::new_default();
        let mut car = message.init_root::<car_state::Builder>();
        car.reborrow()
            .init_vehicle_navi_display_route()
            .set_display_start_mono_time(1);
        let mut m = capnp::message::Builder::new_default();
        let mut e = m.init_root::<event::Builder>();
        e.set_log_mono_time(100);
        let mut lanes = e.reborrow().init_noo_aux();
        lanes.set_map_lane_count(3);
        lanes.set_lane_valid(true);
        lanes.set_exit_signal_epoch(1);
        lanes.set_leftmost_confirmed(true);
        assert!(lane_evidence(e.reborrow_as_reader(), 250_000_101).is_none());
        let evidence = lane_evidence(e.into_reader(), 101);
        let mut c = Candidate {
            turn: Turn {
                epoch: 1,
                stamp: 2,
                side: 2,
                city: false,
            },
            distance: 80.,
        };
        car.set_right_blinker(true);
        assert!(!c.allows_map(car.reborrow_as_reader(), None));
        assert!(c.allows_speed(car.reborrow_as_reader(), evidence));
        car.set_left_blinker(true);
        assert!(!c.allows_map(car.reborrow_as_reader(), evidence));
        car.set_left_blinker(false);
        car.set_right_blinker(false);
        assert!(c.allows_map(car.reborrow_as_reader(), evidence));
        car.reborrow()
            .get_vehicle_navi_display_route()
            .set_display_start_mono_time(2);
        assert!(!c.allows_map(car.reborrow_as_reader(), evidence));
        c.turn.city = true;
        assert!(c.allows_map(car.reborrow_as_reader(), evidence));
        assert!(!c.allows_speed(car.reborrow_as_reader(), evidence));
        car.set_right_blinker(true);
        assert!(c.allows_speed(car.reborrow_as_reader(), evidence));
        car.set_brake_pressed(true);
        assert!(c.allows_map(car.reborrow_as_reader(), evidence));
        assert!(!c.allows_speed(car.reborrow_as_reader(), evidence));
    }

    #[test]
    fn held_course_needs_fresh_coordinates_and_expires_on_epoch_change() {
        let mut course = CityCourse::default();
        let mut fix = NavigationPosition {
            speed: 8.,
            bearing: 75.,
            latitude: 37.,
            longitude: 127.,
            time: 1.,
            fix_time: 1.,
        };
        course.update(1, 1., Some(fix)).unwrap();
        fix.bearing = f64::NAN;
        fix.speed = 0.;
        for t in [2., 61., 67., 181.] {
            fix.fix_time = t;
            fix.longitude = 127.00001;
            let held = course.update(1, t, Some(fix)).unwrap();
            assert_eq!((held.bearing, held.longitude), (75., 127.00001));
        }
        assert!(course.update(1, 181.01, Some(fix)).is_none());
        fix.fix_time = 61.;
        fix.speed = 5.;
        fix.bearing = 42.;
        course.update(2, 61.5, Some(fix)).unwrap();
        fix.speed = 1.;
        assert!(course.update(3, 62., Some(fix)).is_none());
        for stale in [false, true] {
            fix.speed = 5.;
            fix.fix_time = 62.;
            fix.longitude = 127.;
            course.update(3, 62., Some(fix)).unwrap();
            fix.speed = 0.;
            if !stale {
                fix.longitude += 0.001;
                fix.fix_time = 65.;
            }
            assert!(course.update(3, 65., Some(fix)).is_none());
            fix.longitude = 127.;
            fix.fix_time = 66.;
            assert!(course.update(3, 66., Some(fix)).is_none());
        }
    }

    #[test]
    fn city_and_exit_windows_are_independent_and_do_not_replace_the_target_distance() {
        for (city, limit) in [(true, 300.), (false, 450.)] {
            let mut msg = capnp::message::Builder::new_default();
            let mut car = msg.init_root::<car_state::Builder>();
            car.set_can_valid(true);
            car.set_gear_shifter(GearShifter::Drive);
            car.set_vehicle_navi_map_turn_side(2);
            car.set_vehicle_navi_curve_route_active(true);
            car.set_vehicle_navi_curve_route_state(1);
            car.set_vehicle_navi_curve_road_allowed(true);
            car.set_vehicle_navi_frw_info(1);
            car.set_vehicle_navi_junction_type(1);
            car.set_vehicle_navi_junction_side(2);
            for (distance, accepted) in
                [(limit + 0.1, false), (limit, true), (1., true), (0., false)]
            {
                car.set_vehicle_navi_junction_distance(distance);
                let mut r = car.reborrow().init_vehicle_navi_display_route();
                r.set_status(2);
                r.set_display_status(2);
                r.set_start_mono_time(100);
                r.set_display_start_mono_time(110);
                r.set_turn_mono_time(120);
                r.set_turn_side(2);
                r.set_city_turn(city);
                r.set_turn_distance(distance);
                r.set_display_turn_side(2);
                r.set_display_turn_distance(distance);
                r.set_display_turn_mono_time(120);
                r.set_display_turn_last_mono_time(130);
                let c = Candidate::read(car.reborrow_as_reader(), 140);
                assert_eq!(c.is_some(), accepted);
                if let Some(c) = c {
                    assert_eq!(
                        c.remaining(c.turn, c.distance, c.distance),
                        Some(f64::from(distance))
                    );
                    if !city {
                        assert!(!c.allows_map(car.reborrow_as_reader(), None));
                    }
                }
            }
        }
    }
}
