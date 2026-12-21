//! The OEM candidate is the authority for a local junction match.
use openpilot_cereal::car_capnp::car_state::{self, GearShifter};

pub const DISTANCE_TOLERANCE: f64 = 30.;
pub const MAX_DISTANCE: f64 = 225.;
pub const MIN_DISTANCE: f64 = 1.;
pub const MIN_SPEED: f64 = 3.;
const MAX_AGE_NS: u64 = 45_000_000_000;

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

/// Compare the selected 4BF point with the raw zone, even when card has
/// already withheld the turn. The preview must never supply a control distance.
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
            || !now_ns
                .checked_sub(turn.stamp)
                .is_some_and(|age| age <= MAX_AGE_NS)
            || !matches!(turn.side, 1 | 2)
            || !(MIN_DISTANCE..=MAX_DISTANCE).contains(&distance)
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
            || car.get_vehicle_navi_junction_distance() != route.get_turn_distance()
            || route.get_display_status() != 2
            || route.get_display_city_turn()
            || route.get_display_turn_side() != turn.side
            || route.get_display_turn_mono_time() < selected
            || route.get_display_turn_last_mono_time() < route.get_display_turn_mono_time()
            || !now_ns
                .checked_sub(route.get_display_turn_last_mono_time())
                .is_some_and(|age| age <= MAX_AGE_NS)
            || !(1. ..=2_000.).contains(&route.get_display_turn_distance())
            || ramp_distance_conflict(car)
        {
            return None;
        }
        Some(Self { turn, distance })
    }

    pub fn driver_allows(self, driver: [bool; 2], atc: [bool; 2]) -> bool {
        let index = usize::from(self.turn.side - 1);
        !driver[1 - index] && (self.turn.city || driver[index] || (atc[index] && !atc[1 - index]))
    }

    /// Correct the matched map distance with the latest decrement in the
    /// same stock candidate. Both distances are to fixed points on approach.
    pub fn remaining(self, turn: Turn, map_distance: f64, stock_distance: f64) -> Option<f64> {
        let offset = map_distance - stock_distance;
        let distance = self.distance + offset;
        (self.turn == turn && offset.abs() <= DISTANCE_TOLERANCE && distance >= MIN_DISTANCE)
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
        assert!(Candidate::read(car.reborrow_as_reader(), 46_000_000_000).is_none());
        for status in [3, 1] {
            car.reborrow()
                .get_vehicle_navi_display_route()
                .set_status(status);
            assert!(Candidate::read(car.reborrow_as_reader(), 300).is_none());
        }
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
        let candidate = Candidate::read(car.reborrow_as_reader(), 200 + MAX_AGE_NS).unwrap();
        assert_eq!(candidate.distance, 8.);
        assert_eq!(candidate.turn.stamp, 200);
        assert!(Candidate::read(car.reborrow_as_reader(), 201 + MAX_AGE_NS).is_none());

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
    fn ramp_requires_a_matching_single_blinker() {
        let candidate = Candidate {
            turn: Turn {
                epoch: 1,
                stamp: 2,
                side: 2,
                city: false,
            },
            distance: 80.,
        };
        assert!(!candidate.driver_allows([false, false], [false, false]));
        assert!(!candidate.driver_allows([true, false], [false, true]));
        assert!(!candidate.driver_allows([true, true], [false, true]));
        assert!(candidate.driver_allows([false, true], [false, false]));
        assert!(candidate.driver_allows([false, false], [false, true]));
    }
}
