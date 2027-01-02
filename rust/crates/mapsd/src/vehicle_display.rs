//! The checked 0x374 fix can locate the web map before it supplies a course.
//! Model tracking may reuse the fix, never the display's held pose or path.
use super::{
    car_state, display, display_target_from_car, Motion, NavigationPosition, Position, Target,
};
use car_state::GearShifter::{Drive, Park};
use openpilot_mapsd::renderer::LocationMarker;
use openpilot_navd::position::MAX_LATITUDE;

const FIX_AGE: f64 = 2.;
// Count from the original CAN observation, never the last screen refresh.
const BACKGROUND_AGE: f64 = 2.5;

#[derive(Default)]
pub(super) struct VehicleDisplay {
    scale: display::ViewScale,
    last: Option<(u64, f64, Position, f64)>,
    course: SlowCourse,
    city_course: super::CityCourse,
    // Reset with the display when an external route takes ownership.
    stopped_epoch: Option<u64>,
}

// Display only. Two successive short steps can establish a course when
// neither 1 Hz position update travels far enough on its own.
#[derive(Default)]
struct SlowCourse {
    previous: Option<NavigationPosition>,
    step: Option<(f64, f64)>,
    bearing: Option<f64>,
}

impl SlowCourse {
    fn update(&mut self, fix: Option<NavigationPosition>) -> Option<f64> {
        let Some(fix) = fix.filter(|f| (2. ..=6.).contains(&f.speed)) else {
            *self = Self::default();
            return None;
        };
        let Some(prev) = self.previous else {
            self.previous = Some(fix);
            return None;
        };
        let dt = fix.fix_time - prev.fix_time;
        if dt == 0. && prev.latitude == fix.latitude && prev.longitude == fix.longitude {
            return self.bearing;
        }
        self.previous = Some(fix);
        self.bearing = None;
        let east = (fix.longitude - prev.longitude) * fix.latitude.to_radians().cos() * 111_195.;
        let north = (fix.latitude - prev.latitude) * 111_195.;
        let distance = east.hypot(north);
        if !(0.65..=1.35).contains(&dt)
            || !(1.5..=6.).contains(&distance)
            || (distance - dt * (fix.speed + prev.speed) / 2.).abs() > 1.5
        {
            self.step = None;
            return None;
        }
        let (x, y) = self.step.replace((east, north))?;
        let separation =
            ((x.atan2(y) - east.atan2(north)).to_degrees() + 180.).rem_euclid(360.) - 180.;
        if separation.abs() <= 25. && (x + east).hypot(y + north) >= 5. {
            self.bearing = Some((x + east).atan2(y + north).to_degrees().rem_euclid(360.));
        }
        self.bearing
    }
}

pub(super) fn vehicle_fix(car: car_state::Reader<'_>, now: f64) -> Option<NavigationPosition> {
    let gps = car.get_vehicle_gps().ok()?;
    let stamp = gps.get_sample_mono_time() as f64 / 1e9;
    let latitude = gps.get_latitude();
    let longitude = gps.get_longitude();
    if !gps.get_available()
        || !gps.get_valid()
        || stamp <= 0.
        || !(0. ..FIX_AGE).contains(&(now - stamp))
        || !(latitude > 0. && latitude <= MAX_LATITUDE && longitude > 0. && longitude <= 180.)
    {
        return None;
    }
    let heading = f64::from(gps.get_heading_deg());
    Some(NavigationPosition {
        latitude,
        longitude,
        bearing: if gps.get_heading_valid() && (0. ..=360.).contains(&heading) {
            heading.rem_euclid(360.)
        } else {
            f64::NAN
        },
        speed: f64::from(car.get_v_ego()).abs(),
        time: stamp,
        fix_time: stamp,
    })
}

impl VehicleDisplay {
    pub(super) fn target(
        &mut self,
        car: car_state::Reader<'_>,
        fresh: bool,
        now: f64,
        fused: Option<&NavigationPosition>,
        from_vehicle: bool,
        lanes: Option<super::noo_aux::Reader<'_>>,
    ) -> Target {
        let nav = car.get_vehicle_navi_display_route();
        let status = nav.get_display_status();
        let epoch = nav.get_display_start_mono_time();
        let armed = self.stopped_epoch.take();
        let gear = car.get_gear_shifter();
        let speed = f64::from(car.get_v_ego());
        // P can report a small residual wheel speed while standstill is
        // asserted. This is a live point only, never a retained park anchor.
        let parked = gear == Ok(Park) && car.get_standstill() && speed.abs() < 0.5;
        let previous = self.last.take();
        if !parked && gear != Ok(Drive) {
            self.course = SlowCourse::default();
            self.city_course = super::CityCourse::default();
            return Target::Off;
        }
        if !fresh
            || !car.get_can_valid()
            || car.get_can_timeout()
            || !(0. ..=90.).contains(&speed.abs())
            || status == 3
            || (!parked && !matches!(status, 1 | 2 | 4))
        {
            self.course = SlowCourse::default();
            self.city_course = super::CityCourse::default();
            return display_target_from_car(car, false, now, None, &mut self.scale, lanes);
        }
        let mut vehicle = vehicle_fix(car, now);
        let until = nav.get_display_recheck_until_mono_time();
        if !parked
            && status == 2
            && epoch != 0
            && car.get_standstill()
            && (0.0..1.).contains(&speed)
            && !nav.get_display_continuity_lost()
        {
            if nav.get_display_city_turn()
                && nav.get_turn_connectable()
                && (1.0..=300.).contains(&nav.get_display_turn_distance())
            {
                self.stopped_epoch = Some(epoch);
            }
            if armed == Some(epoch)
                && until > 0
                && until >= (now * 1e9) as u64
                && nav.get_turn_mono_time() == 0
                && nav.get_status() == 2
            {
                self.stopped_epoch = Some(epoch);
                return Target::Status {
                    epoch,
                    reason: "route_recheck",
                };
            }
        }
        let raw_course = vehicle.is_some_and(|fix| fix.bearing.is_finite());
        let slow = self
            .course
            .update(vehicle.filter(|_| !parked && !car.get_standstill() && speed >= 2.));
        if let (Some(fix), Some(course)) = (&mut vehicle, slow) {
            if !fix.bearing.is_finite() {
                fix.bearing = course;
            }
        }
        // Keep an already fused, moving fix. A stale carrotMan copy must
        // not bring a vehicle sample rejected by card back to life.
        let fused = fused.filter(|f| {
            !parked
                && (!from_vehicle
                    || vehicle.is_some_and(|v| (v.fix_time - f.fix_time).abs() < 1e-6))
                && (0. ..FIX_AGE).contains(&(now - f.fix_time))
                && f.latitude.abs() <= MAX_LATITUDE
                && f.longitude.abs() <= 180.
                && (f.latitude != 0. || f.longitude != 0.)
                && (0. ..=90.).contains(&f.speed)
        });
        let active = !parked && status == 2 && epoch != 0;
        let expired = !parked && status == 1 && epoch != 0 && nav.get_display_continuity_lost();
        if !active && !expired && fused.is_none() && vehicle.is_none() {
            return display_target_from_car(car, fresh, now, None, &mut self.scale, lanes);
        }
        // Card already bounds the age of the checked vehicle course, including
        // at a stop. A generic fused GPS course needs evidence of motion.
        let heading_from_vehicle = vehicle.as_ref().filter(|f| f.bearing.is_finite());
        let heading_from_fused = fused.filter(|f| {
            // Active guidance uses Hold at a stop, preserving the already
            // checked frame. A locator alone cannot derive a stationary course.
            let moving =
                !car.get_standstill() && speed >= super::MIN_SPEED && f.speed >= super::MIN_SPEED;
            (moving || active) && f.bearing.is_finite() && (!from_vehicle || raw_course)
        });
        let headed = if active || expired || from_vehicle {
            heading_from_fused.or(heading_from_vehicle)
        } else {
            heading_from_vehicle.or(heading_from_fused)
        };
        let held = self.city_course.update(
            if active { epoch } else { 0 },
            now,
            headed.or(vehicle.as_ref()).or(fused).copied(),
        );
        let headed = headed.or_else(|| {
            held.as_ref().filter(|_| {
                nav.get_display_city_turn()
                    || (active && car.get_standstill() && !nav.get_display_continuity_lost())
            })
        });
        let fix = headed.or(vehicle.as_ref()).or(fused);
        let Some(fix) = fix else {
            if let Some((old, stamp, pose, view)) = previous.filter(|(old, stamp, ..)| {
                active && *old == epoch && (0. ..BACKGROUND_AGE).contains(&(now - stamp))
            }) {
                self.last = Some((old, stamp, pose, view));
                return Target::Area {
                    epoch,
                    pose,
                    view,
                    marker: LocationMarker::Last,
                    awaiting_route: false,
                };
            }
            return Target::Status {
                epoch,
                reason: "position",
            };
        };
        let bearing = headed
            .filter(|_| !parked)
            .map(|f| f.bearing.rem_euclid(360.));
        if let Some(bearing) = bearing.filter(|_| active) {
            let fix = NavigationPosition { bearing, ..*fix };
            let target =
                display_target_from_car(car, fresh, now, Some(&fix), &mut self.scale, lanes);
            if let Target::Active {
                motion,
                view,
                turn,
                continuity_lost,
                ..
            } = target
            {
                if from_vehicle || heading_from_fused.is_none() {
                    // The projected vehicle position can already be one second
                    // beyond a repeated fix. Keep the previous display pose for
                    // this report without refreshing its time or matching again.
                    if car
                        .get_vehicle_gps()
                        .is_ok_and(|g| g.get_repeated_while_moving())
                    {
                        if let Some((_, _, pose, _)) = previous.filter(|(old, stamp, ..)| {
                            *old == epoch && (0. ..BACKGROUND_AGE).contains(&(now - stamp))
                        }) {
                            self.last = previous;
                            return Target::Hold {
                                epoch,
                                motion: Motion { pose, speed: 0. },
                                turn,
                                view,
                                continuity_lost,
                            };
                        }
                    }
                    self.last = Some((epoch, fix.fix_time, motion.pose, view));
                }
            }
            return target;
        }
        if let Some(bearing) = bearing.filter(|_| {
            expired
                && !car.get_standstill()
                && speed >= super::MIN_SPEED
                && fix.speed >= super::MIN_SPEED
        }) {
            return Target::Active {
                epoch,
                motion: Motion {
                    pose: Position {
                        longitude: fix.longitude,
                        latitude: fix.latitude,
                        bearing,
                    },
                    speed: fix.speed,
                },
                turn: None,
                merge: None,
                view: self.scale.update(now, speed, None),
                horizon: 0.,
                continuity_lost: true,
                selection_expired: true,
            };
        }
        // A locator can follow the checked course with no route to draw.
        // A position without that evidence is shown with a north-up dot.
        Target::Area {
            epoch: if parked { 0 } else { epoch },
            awaiting_route: !parked && nav.get_status() == 2 && status == 1,
            pose: Position {
                longitude: fix.longitude,
                latitude: fix.latitude,
                bearing: bearing.unwrap_or(0.),
            },
            view: self.scale.update(now, speed.abs(), None),
            marker: if bearing.is_some() {
                LocationMarker::Arrow
            } else {
                LocationMarker::Dot
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use capnp::message::{Builder, HeapAllocator};

    fn sample() -> Builder<HeapAllocator> {
        let mut message = Builder::new_default();
        let mut car = message.init_root::<car_state::Builder>();
        car.set_gear_shifter(Drive);
        car.set_v_ego(20.);
        car.set_can_valid(true);
        let mut nav = car.reborrow().init_vehicle_navi_display_route();
        nav.set_display_status(2);
        nav.set_display_start_mono_time(1);
        let mut gps = car.init_vehicle_gps();
        gps.set_available(true);
        gps.set_valid(true);
        gps.set_sample_mono_time(10_000_000_000);
        gps.set_latitude(37.);
        gps.set_longitude(127.);
        gps.set_heading_valid(true);
        gps.set_heading_deg(90.);
        message
    }

    #[test]
    fn stopped_recheck_is_only_a_notice_and_cannot_rearm_after_departure() {
        let mut message = sample();
        let mut car = message.get_root::<car_state::Builder>().unwrap();
        let mut display = VehicleDisplay::default();
        car.set_standstill(true);
        car.set_v_ego(0.);
        let mut nav = car.reborrow().get_vehicle_navi_display_route();
        nav.set_status(2);
        nav.set_display_city_turn(true);
        nav.set_display_turn_distance(72.);
        nav.set_display_turn_side(1);
        nav.set_turn_connectable(true);
        display.target(car.reborrow_as_reader(), true, 10., None, false, None);
        let mut nav = car.reborrow().get_vehicle_navi_display_route();
        nav.set_turn_connectable(false);
        nav.set_display_turn_distance(609.);
        nav.set_display_recheck_until_mono_time(12_000_000_000);
        let waiting = |target| {
            matches!(
                target,
                Target::Status {
                    epoch: 1,
                    reason: "route_recheck"
                }
            )
        };
        assert!(waiting(display.target(
            car.reborrow_as_reader(),
            true,
            10.1,
            None,
            false,
            None
        )));
        car.set_standstill(false);
        assert!(!waiting(display.target(
            car.reborrow_as_reader(),
            true,
            10.2,
            None,
            false,
            None
        )));
        car.set_standstill(true);
        assert!(!waiting(display.target(
            car.reborrow_as_reader(),
            true,
            10.3,
            None,
            false,
            None
        )));
    }

    #[test]
    fn one_repeated_report_freezes_only_the_same_live_display_pose() {
        let mut message = sample();
        let mut car = message.get_root::<car_state::Builder>().unwrap();
        let mut display = VehicleDisplay::default();
        let mut projected = vehicle_fix(car.reborrow_as_reader(), 10.9).unwrap();
        projected.longitude += 0.0002;
        let first = display.target(
            car.reborrow_as_reader(),
            true,
            10.9,
            Some(&projected),
            true,
            None,
        );
        let Target::Active { motion, .. } = first else {
            panic!()
        };
        let mut gps = car.reborrow().get_vehicle_gps().unwrap();
        gps.set_sample_mono_time(11_000_000_000);
        gps.set_repeated_while_moving(true);
        for now in [11.1, 11.9, 12.001, 12.019] {
            assert!(matches!(
                display.target(car.reborrow_as_reader(), true, now, None, false, None),
                Target::Hold { motion: held, .. } if held.pose == motion.pose && held.speed == 0.
            ));
            assert_eq!(display.last.unwrap().1, 10.);
        }
        car.reborrow()
            .get_vehicle_navi_display_route()
            .set_display_start_mono_time(2);
        assert!(matches!(
            display.target(car.reborrow_as_reader(), true, 12.02, None, false, None),
            Target::Active { epoch: 2, motion, .. } if motion.pose.longitude == 127.
        ));
        let mut gps = car.reborrow().get_vehicle_gps().unwrap();
        gps.set_sample_mono_time(12_000_000_000);
        gps.set_repeated_while_moving(false);
        gps.set_longitude(127.0004);
        assert!(matches!(
            display.target(car.into_reader(), true, 12.1, None, false, None),
            Target::Active { motion, .. } if motion.pose.longitude == 127.0004
        ));
    }

    #[test]
    fn repeated_pose_expires_from_the_original_observation() {
        let mut message = sample();
        let mut car = message.get_root::<car_state::Builder>().unwrap();
        let mut display = VehicleDisplay::default();
        display.target(car.reborrow_as_reader(), true, 10.9, None, false, None);
        let mut gps = car.reborrow().get_vehicle_gps().unwrap();
        gps.set_sample_mono_time(11_000_000_000);
        gps.set_repeated_while_moving(true);
        assert!(matches!(
            display.target(car.reborrow_as_reader(), true, 12.499, None, false, None),
            Target::Hold { .. }
        ));
        assert_eq!(display.last.unwrap().1, 10.);
        assert!(!matches!(
            display.target(car.into_reader(), true, 12.5, None, false, None),
            Target::Hold { .. }
        ));
    }

    #[test]
    fn stopped_blinker_only_opposes_a_retained_direction() {
        for side in [1, 2] {
            let mut message = sample();
            let mut car = message.get_root::<car_state::Builder>().unwrap();
            car.set_standstill(true);
            car.set_v_ego(0.);
            car.set_left_blinker(side == 2);
            car.set_right_blinker(side == 1);
            let mut route = car.reborrow().get_vehicle_navi_display_route();
            route.set_display_turn_mono_time(2);
            route.set_display_turn_last_mono_time(3);
            route.set_display_turn_side(side);
            route.set_display_turn_distance(240.);
            route.set_turn_connectable(true);
            for city in [false, true] {
                car.reborrow()
                    .get_vehicle_navi_display_route()
                    .set_display_city_turn(city);
                let target = VehicleDisplay::default().target(
                    car.reborrow_as_reader(),
                    true,
                    10.1,
                    None,
                    false,
                    None,
                );
                assert!(matches!(target, Target::Hold { turn, continuity_lost, .. }
                    if turn.is_some() == city && continuity_lost == city));
            }
        }
    }

    #[test]
    fn mainline_stubs_need_the_selected_fork_and_independent_exit_evidence() {
        use openpilot_cereal::custom_capnp::noo_aux;
        for side in [1, 2] {
            let mut message = sample();
            let mut car = message.get_root::<car_state::Builder>().unwrap();
            car.set_vehicle_navi_curve_road_allowed(true);
            car.set_vehicle_navi_curve_route_active(true);
            car.set_vehicle_navi_curve_route_state(1);
            let mut route = car.reborrow().get_vehicle_navi_display_route();
            route.set_status(2);
            route.set_start_mono_time(1);
            route.set_display_start_mono_time(2);
            route.set_display_turn_mono_time(3);
            route.set_display_turn_last_mono_time(4);
            route.set_display_turn_side(side);
            route.set_display_turn_distance(800.);
            route.set_turn_connectable(true);
            let mut aux = capnp::message::Builder::new_default();
            let mut lane = aux.init_root::<noo_aux::Builder>();
            lane.set_map_lane_count(3);
            lane.set_lane_valid(true);
            lane.set_exit_signal_epoch(2);
            let shown = |car: car_state::Reader<'_>, lanes: Option<noo_aux::Reader<'_>>| {
                match VehicleDisplay::default().target(car, true, 10.1, None, false, lanes) {
                    Target::Active { turn, .. } | Target::Hold { turn, .. } => turn.is_some(),
                    _ => panic!("expected live vehicle guidance"),
                }
            };
            // A retired 1 m tail must not bring a rejected stub back.
            let mut route = car.reborrow().get_vehicle_navi_display_route();
            route.set_turn_connectable(false);
            route.set_display_turn_distance(1.);
            assert!(!shown(car.reborrow_as_reader(), None));
            let mut route = car.reborrow().get_vehicle_navi_display_route();
            route.set_turn_connectable(true);
            route.set_display_turn_distance(800.);
            // s54: no junction yet, followed by a directionless taper.
            assert!(!shown(
                car.reborrow_as_reader(),
                Some(lane.reborrow_as_reader())
            ));
            car.set_vehicle_navi_junction_type(1);
            car.set_vehicle_navi_junction_distance(519.);
            assert!(!shown(
                car.reborrow_as_reader(),
                Some(lane.reborrow_as_reader())
            ));
            car.set_vehicle_navi_junction_side(side);
            car.set_vehicle_navi_fork_distance(240.);
            let mut route = car.reborrow().get_vehicle_navi_display_route();
            route.set_display_turn_distance(240.);
            route.set_turn_mono_time(3);
            route.set_turn_side(side);
            route.set_turn_distance(240.);
            // s103: even two directional decoders describe the same road,
            // not an instruction to leave the mainline.
            assert!(!shown(car.reborrow_as_reader(), None));
            assert_eq!(
                shown(car.reborrow_as_reader(), Some(lane.reborrow_as_reader())),
                side == 2
            );
            lane.set_exit_signal_epoch(1);
            assert!(!shown(
                car.reborrow_as_reader(),
                Some(lane.reborrow_as_reader())
            ));
            car.set_left_blinker(side == 1);
            car.set_right_blinker(side == 2);
            lane.set_leftmost_confirmed(side == 1);
            lane.set_rightmost_confirmed(side == 2);
            assert!(shown(
                car.reborrow_as_reader(),
                Some(lane.reborrow_as_reader())
            ));
            car.set_standstill(true);
            car.set_v_ego(0.);
            car.set_left_blinker(true);
            car.set_right_blinker(true);
            assert!(!shown(
                car.reborrow_as_reader(),
                Some(lane.reborrow_as_reader())
            ));
            car.set_left_blinker(false);
            car.set_right_blinker(false);
            car.set_vehicle_navi_fork_on_ramp(true);
            assert!(shown(car.reborrow_as_reader(), None));
            car.set_vehicle_navi_fork_distance(244.);
            assert!(!shown(car.reborrow_as_reader(), None));
            car.reborrow()
                .get_vehicle_navi_display_route()
                .set_display_city_turn(true);
            assert!(shown(car.into_reader(), None));
        }
    }

    #[test]
    fn a_selected_straight_road_holds_course_only_on_fresh_drive_stops() {
        for veto in 0..5 {
            let mut m = sample();
            let mut car = m.get_root::<car_state::Builder>().unwrap();
            let mut display = VehicleDisplay::default();
            assert!(matches!(
                display.target(car.reborrow_as_reader(), true, 10., None, false, None),
                Target::Active { .. }
            ));
            car.set_standstill(true);
            car.set_v_ego(-0.00028);
            car.reborrow()
                .get_vehicle_gps()
                .unwrap()
                .set_heading_valid(false);
            for t in 11..=76 {
                car.reborrow()
                    .get_vehicle_gps()
                    .unwrap()
                    .set_sample_mono_time(t * 1_000_000_000);
                assert!(
                    matches!(display.target(car.reborrow_as_reader(), true, t as f64, None, false, None), Target::Hold { motion, .. } if motion.pose.bearing == 90.)
                );
            }
            match veto {
                0 => car.set_gear_shifter(Park),
                1 => car.set_gear_shifter(car_state::GearShifter::Reverse),
                2 => car
                    .reborrow()
                    .get_vehicle_navi_display_route()
                    .set_display_status(3),
                3 => car
                    .reborrow()
                    .get_vehicle_navi_display_route()
                    .set_display_start_mono_time(2),
                _ => car.reborrow().get_vehicle_gps().unwrap().set_valid(false),
            }
            assert!(!matches!(
                display.target(car.into_reader(), true, 76.1, None, false, None),
                Target::Hold { .. } | Target::Active { .. }
            ));
        }
    }

    #[test]
    fn route_wait_is_only_for_active_oem_guidance_without_a_selection() {
        let mut m = sample();
        let mut car = m.get_root::<car_state::Builder>().unwrap();
        let mut display = VehicleDisplay::default();
        for (status, waiting) in [(2, true), (1, false)] {
            let mut nav = car.reborrow().get_vehicle_navi_display_route();
            nav.set_status(status);
            nav.set_display_status(1);
            nav.set_display_start_mono_time(0);
            let target = display.target(car.reborrow_as_reader(), true, 10.1, None, false, None);
            assert!(
                matches!(target, Target::Area { awaiting_route, marker: LocationMarker::Arrow, .. } if awaiting_route == waiting)
            );
        }
    }

    #[test]
    fn cold_park_and_unheaded_departure_show_a_north_up_dot() {
        let mut m = sample();
        let mut car = m.get_root::<car_state::Builder>().unwrap();
        car.set_gear_shifter(Park);
        car.set_standstill(true);
        car.set_v_ego(0.);
        car.reborrow()
            .get_vehicle_gps()
            .unwrap()
            .set_heading_valid(false);
        let mut display = VehicleDisplay::default();
        for status in [1, 2, 4] {
            car.reborrow()
                .get_vehicle_navi_display_route()
                .set_display_status(status);
            assert!(
                matches!(display.target(car.reborrow_as_reader(), true, 10.1, None, false, None),
                Target::Area { marker: LocationMarker::Dot, pose, .. }
                if pose.bearing == 0. && pose.latitude == 37. && pose.longitude == 127.)
            );
        }
        car.set_gear_shifter(Drive);
        car.set_standstill(false);
        car.set_v_ego(1.);
        car.reborrow()
            .get_vehicle_navi_display_route()
            .set_display_status(2);
        assert!(matches!(
            display.target(car.reborrow_as_reader(), true, 10.2, None, false, None),
            Target::Area {
                marker: LocationMarker::Dot,
                ..
            }
        ));
        car.set_gear_shifter(car_state::GearShifter::Reverse);
        assert!(matches!(
            display.target(car.into_reader(), true, 10.3, None, false, None),
            Target::Off
        ));
    }

    #[test]
    fn park_speed_noise_cannot_turn_a_live_point_into_an_anchor() {
        let mut m = sample();
        let mut car = m.get_root::<car_state::Builder>().unwrap();
        car.set_gear_shifter(Park);
        car.set_standstill(true);
        car.set_v_ego(0.13);
        let mut display = VehicleDisplay::default();
        assert!(matches!(
            display.target(car.reborrow_as_reader(), true, 10.1, None, false, None),
            Target::Area {
                marker: LocationMarker::Dot,
                ..
            }
        ));
        car.set_standstill(false);
        assert!(matches!(
            display.target(car.reborrow_as_reader(), true, 10.2, None, false, None),
            Target::Off
        ));
        car.set_standstill(true);
        car.set_v_ego(0.5);
        assert!(matches!(
            display.target(car.reborrow_as_reader(), true, 10.3, None, false, None),
            Target::Off
        ));
        car.set_v_ego(0.);
        assert!(matches!(
            display.target(car.into_reader(), true, 12., None, false, None),
            Target::Off
        ));
    }

    #[test]
    fn checked_course_drives_the_locator_without_guidance() {
        let mut message = sample();
        let mut car = message.get_root::<car_state::Builder>().unwrap();
        let mut display = VehicleDisplay::default();
        for status in [1, 4] {
            car.reborrow()
                .get_vehicle_navi_display_route()
                .set_display_status(status);
            for (speed, course, expected) in [(12., 359., 359.), (2., 1., 1.), (0., 360., 0.)] {
                car.set_v_ego(speed);
                car.set_standstill(speed == 0.);
                car.reborrow()
                    .get_vehicle_gps()
                    .unwrap()
                    .set_heading_deg(course);
                assert!(matches!(
                    display.target(car.reborrow_as_reader(), true, 10.1, None, false, None),
                    Target::Area { marker: LocationMarker::Arrow, pose, .. }
                    if pose.bearing == expected
                ));
            }
        }
        car.reborrow()
            .get_vehicle_gps()
            .unwrap()
            .set_heading_valid(false);
        assert!(matches!(
            display.target(car.into_reader(), true, 10.2, None, false, None),
            Target::Area { marker: LocationMarker::Dot, pose, .. } if pose.bearing == 0.
        ));
    }

    #[test]
    fn short_consistent_steps_orient_the_screen_but_never_bridge_a_gap_or_turn() {
        let mut course = SlowCourse::default();
        let point = |time, east, north| {
            Some(NavigationPosition {
                latitude: 37. + north / 111_195.,
                longitude: 127. + east / (111_195. * 37_f64.to_radians().cos()),
                bearing: f64::NAN,
                speed: 3.,
                time,
                fix_time: time,
            })
        };
        assert_eq!(course.update(point(1., 0., 0.)), None);
        assert_eq!(course.update(point(2., 3., 0.)), None);
        let mut repeated = point(2., 3., 0.).unwrap();
        repeated.speed = 5.8;
        assert_eq!(course.update(Some(repeated)), None);
        assert_eq!(course.previous.unwrap().speed, 3.);
        assert!((course.update(point(3., 6., 0.)).unwrap() - 90.).abs() < 0.01);
        assert_eq!(course.update(point(4., 6., 3.)), None);
        assert_eq!(course.update(point(6., 6., 6.)), None);
        assert_eq!(course.update(point(7., 6., 9.)), None);
        assert_eq!(course.update(None), None);
        assert_eq!(course.update(point(8., 6., 12.)), None);
        assert_eq!(course.update(point(9., 6., 50.)), None);
        assert_eq!(course.update(point(10., 6., 53.)), None);
    }

    #[test]
    fn a_low_speed_fused_heading_holds_active_guidance_without_orienting_an_idle_locator() {
        let mut message = sample();
        let mut car = message.get_root::<car_state::Builder>().unwrap();
        car.set_v_ego(1.);
        car.reborrow()
            .get_vehicle_gps()
            .unwrap()
            .set_heading_valid(false);
        let fix = NavigationPosition {
            latitude: 37.001,
            longitude: 127.001,
            bearing: 90.,
            speed: 1.,
            time: 10.,
            fix_time: 10.,
        };
        let mut display = VehicleDisplay::default();
        assert!(matches!(
            display.target(
                car.reborrow_as_reader(),
                true,
                10.1,
                Some(&fix),
                false,
                None
            ),
            Target::Hold { .. }
        ));
        car.reborrow()
            .get_vehicle_navi_display_route()
            .set_display_status(1);
        assert!(matches!(
            display.target(car.reborrow_as_reader(), true, 10.1, Some(&fix), false, None),
            Target::Area { marker: LocationMarker::Dot, pose, .. } if pose.bearing == 0.
        ));
        car.reborrow()
            .get_vehicle_navi_display_route()
            .set_display_status(2);
        car.set_v_ego(12.);
        let fix = NavigationPosition { speed: 12., ..fix };
        assert!(matches!(
            display.target(car.reborrow_as_reader(), true, 10.1, Some(&fix), true, None),
            Target::Area {
                marker: LocationMarker::Dot,
                ..
            }
        ));
        assert!(matches!(
            display.target(car.reborrow_as_reader(), true, 10.1, Some(&fix), false, None),
            Target::Active { motion, .. } if motion.pose.bearing == 90.
        ));
        car.reborrow().get_vehicle_gps().unwrap().set_valid(false);
        car.reborrow()
            .get_vehicle_navi_display_route()
            .set_display_status(4);
        assert!(matches!(
            display.target(car.into_reader(), true, 10.2, Some(&fix), false, None),
            Target::Area { marker: LocationMarker::Arrow, pose, .. } if pose.bearing == 90.
        ));
    }

    #[test]
    fn idle_locator_uses_the_interpolated_vehicle_pose_only_for_the_same_fix() {
        let mut message = sample();
        let mut car = message.get_root::<car_state::Builder>().unwrap();
        car.reborrow()
            .get_vehicle_navi_display_route()
            .set_display_status(1);
        let mut display = VehicleDisplay::default();
        for (fix_time, expected) in [(10., 127.00005), (9., 127.)] {
            let fused = NavigationPosition {
                latitude: 37.,
                longitude: 127.00005,
                bearing: 90.,
                speed: 20.,
                time: 10.2,
                fix_time,
            };
            assert!(matches!(
                display.target(car.reborrow_as_reader(), true, 10.2, Some(&fused), true, None),
                Target::Area { marker: LocationMarker::Arrow, pose, .. }
                    if pose.longitude == expected
            ));
        }
    }

    #[test]
    fn tunnel_fallback_and_recovery_do_not_project_a_second_time() {
        let m = sample();
        let car = m.get_root_as_reader::<car_state::Reader>().unwrap();
        let mut display = VehicleDisplay::default();
        let fused = NavigationPosition {
            latitude: 37.001,
            longitude: 127.001,
            bearing: 93.,
            time: 10.2,
            fix_time: 10.,
            speed: 20.,
        };
        for (input, vehicle_source, expected) in [
            (Some(&fused), false, 93.),
            (None, false, 90.),
            (Some(&fused), true, 93.),
            (Some(&fused), false, 93.),
        ] {
            let target = display.target(car, true, 10.2, input, vehicle_source, None);
            assert!(matches!(target, Target::Active { motion, .. }
                if motion.pose.bearing == expected
                && motion.pose.latitude == input.map_or(37., |f| f.latitude)));
        }
    }

    #[test]
    fn expired_selection_uses_fresh_position_without_reusing_the_turn_or_heading() {
        let mut message = sample();
        let mut car = message.get_root::<car_state::Builder>().unwrap();
        car.reborrow().get_vehicle_gps().unwrap().set_valid(false);
        let mut nav = car.reborrow().get_vehicle_navi_display_route();
        nav.set_display_status(1);
        nav.set_display_continuity_lost(true);
        nav.set_display_turn_side(2);
        nav.set_display_turn_distance(300.);
        let fused = NavigationPosition {
            latitude: 37.,
            longitude: 127.,
            bearing: 93.,
            time: 10.,
            fix_time: 10.,
            speed: 20.,
        };
        let mut display = VehicleDisplay::default();
        let target = display.target(
            car.reborrow_as_reader(),
            true,
            10.1,
            Some(&fused),
            false,
            None,
        );
        assert!(matches!(
            target,
            Target::Active {
                epoch: 1,
                selection_expired: true,
                turn: None,
                merge: None,
                ..
            }
        ));
        let mut nav = car.reborrow().get_vehicle_navi_display_route();
        nav.set_display_start_mono_time(0);
        nav.set_display_continuity_lost(false);
        assert!(matches!(
            display.target(car.reborrow_as_reader(), true, 10.2, Some(&fused), false, None),
            Target::Area { marker: LocationMarker::Arrow, pose, .. } if pose.bearing == 93.
        ));
        assert!(matches!(
            display.target(car.into_reader(), true, 12., Some(&fused), false, None),
            Target::Status {
                reason: "route",
                ..
            }
        ));
    }

    #[test]
    fn frozen_vehicle_rejects_its_echo_and_expires_from_original_observation() {
        let mut m = sample();
        let mut car = m.get_root::<car_state::Builder>().unwrap();
        let mut display = VehicleDisplay::default();
        let cached = vehicle_fix(car.reborrow_as_reader(), 10.1).unwrap();
        assert!(matches!(
            display.target(car.reborrow_as_reader(), true, 10.1, None, false, None),
            Target::Active { .. }
        ));
        car.reborrow().get_vehicle_gps().unwrap().set_valid(false);
        for now in [11., 11.9, 12.499] {
            assert!(matches!(
                display.target(
                    car.reborrow_as_reader(),
                    true,
                    now,
                    Some(&cached),
                    true,
                    None
                ),
                Target::Area {
                    marker: LocationMarker::Last,
                    ..
                }
            ));
        }
        assert!(matches!(
            display.target(car.reborrow_as_reader(), true, 12.5, None, false, None),
            Target::Status {
                reason: "position",
                ..
            }
        ));
        let mut gps = car.reborrow().get_vehicle_gps().unwrap();
        gps.set_valid(true);
        gps.set_sample_mono_time(13_000_000_000);
        assert!(matches!(
            display.target(car.into_reader(), true, 13.1, None, false, None),
            Target::Active { .. }
        ));
    }

    #[test]
    fn no_background_across_epochs_invalid_can_or_stale_topics() {
        for (epoch, can_valid, fresh, status) in [
            (2, true, true, 2),
            (1, false, true, 2),
            (1, true, false, 2),
            (1, true, true, 3),
        ] {
            let mut m = sample();
            let mut car = m.get_root::<car_state::Builder>().unwrap();
            let mut display = VehicleDisplay::default();
            display.target(car.reborrow_as_reader(), true, 10.1, None, false, None);
            car.set_can_valid(can_valid);
            let mut nav = car.reborrow().get_vehicle_navi_display_route();
            nav.set_display_start_mono_time(epoch);
            nav.set_display_status(status);
            if epoch == 2 {
                car.reborrow().get_vehicle_gps().unwrap().set_valid(false);
            }
            assert!(matches!(
                display.target(car.into_reader(), fresh, 11., None, false, None),
                Target::Status { .. }
            ));
        }
    }

    #[test]
    fn timestamps_bounds_and_direction_are_checked_separately() {
        let mut m = sample();
        let mut car = m.get_root::<car_state::Builder>().unwrap();
        for now in [9.9, 12., 99.] {
            assert!(vehicle_fix(car.reborrow_as_reader(), now).is_none());
        }
        for latitude in [f64::NAN, 0., 86.] {
            car.reborrow()
                .get_vehicle_gps()
                .unwrap()
                .set_latitude(latitude);
            assert!(vehicle_fix(car.reborrow_as_reader(), 10.).is_none());
        }
        let mut gps = car.reborrow().get_vehicle_gps().unwrap();
        gps.set_latitude(37.);
        gps.set_heading_deg(f32::NAN);
        assert!(vehicle_fix(car.reborrow_as_reader(), 10.)
            .unwrap()
            .bearing
            .is_nan());
        car.reborrow()
            .get_vehicle_gps()
            .unwrap()
            .set_available(false);
        assert!(vehicle_fix(car.into_reader(), 10.).is_none());
    }
}
