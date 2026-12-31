//! Receive-only vehicle-position continuity; not an OEM satellite-fix flag.
use openpilot_can::dbc::Dbc;
use openpilot_cereal::car_capnp::car_state;
const TIMEOUT: f64 = 2.5;
// A 1 Hz fix may need several seconds of acceleration to span 5 m again.
// Never refresh the course timestamp from a stationary sample.
const STOP_COURSE_AGE: f64 = 180.;
const STOP_COURSE_TRAVEL: f64 = 25.;
pub const MESSAGE: &str = "VEHICLE_POSITION_374";

pub fn supported(dbc: &Dbc) -> bool {
    let Ok(message) = dbc.message(MESSAGE) else {
        return false;
    };
    message.address == 0x374
        && message.size == 8
        && [("LATITUDE", 0), ("LONGITUDE", 32)]
            .iter()
            .all(|(name, bit)| {
                message.signals.iter().any(|s| {
                    s.name == *name
                        && s.start_bit == *bit
                        && s.size == 32
                        && s.little_endian
                        && !s.signed
                        && s.factor == 1e-6
                        && s.offset == 0.
                })
            })
}
#[derive(Debug, Default)]
pub struct Fix {
    pub available: bool,
    pub valid: bool,
    pub latitude: f64,
    pub longitude: f64,
    pub sample_mono_time: u64,
    pub heading_deg: f64,
    pub heading_valid: bool,
    pub repeated_while_moving: bool,
}
impl Fix {
    pub fn write(&self, mut out: car_state::vehicle_gps::Builder<'_>) {
        out.set_available(self.available);
        out.set_valid(self.valid);
        out.set_latitude(self.latitude);
        out.set_longitude(self.longitude);
        out.set_sample_mono_time(self.sample_mono_time);
        out.set_heading_deg(self.heading_deg as f32);
        out.set_heading_valid(self.heading_valid);
        out.set_repeated_while_moving(self.repeated_while_moving);
    }
}
#[derive(Default)]
pub struct VehicleGps {
    stamp: u64,
    tick: u64,
    heading_stamp: u64,
    heading_point: [f64; 2],
    heading_travel: f64,
    stopped: bool,
    point: Option<[f64; 2]>,
    runs: u8,
    travel: f64,
    repeats: u8,
    repeated_while_moving: bool,
    frozen_travel: f64,
    heading: f64,
    accepted: bool,
    frozen: bool,
}
fn age(now: u64, then: u64) -> f64 {
    (now as i128 - then as i128) as f64 / 1e9
}
fn displacement(a: [f64; 2], b: [f64; 2]) -> (f64, f64) {
    let dy = (b[0] - a[0]).to_radians() * 6_371_000.;
    let dx = (b[1] - a[1]).to_radians() * 6_371_000. * ((a[0] + b[0]) / 2.).to_radians().cos();
    (dx.hypot(dy), dx.atan2(dy).to_degrees().rem_euclid(360.))
}
impl VehicleGps {
    pub fn update(
        &mut self,
        now: u64,
        stamp: u64,
        bus_timeout: bool,
        raw: &[u8],
        speed: f64,
        non_drive: bool,
    ) -> Fix {
        let dt = if self.tick > 0 {
            age(now, self.tick)
        } else {
            0.
        };
        self.tick = now;
        // vEgo can ring just below zero as the speed filter settles in D.
        let minimum = if non_drive { 0. } else { -0.05 };
        let speed_ok = speed.is_finite() && (minimum..=90.).contains(&speed);
        let speed = speed.max(0.);
        if !(0. ..=TIMEOUT).contains(&dt) || !speed_ok {
            self.runs = 0;
            self.accepted = false;
        }
        if speed_ok && (0. ..=TIMEOUT).contains(&dt) {
            self.travel += speed * dt;
            self.frozen_travel += speed * dt;
            self.heading_travel += speed * dt;
        }
        let fresh = stamp > 0 && (0. ..=TIMEOUT).contains(&age(now, stamp)) && !bus_timeout;
        if stamp != self.stamp {
            let elapsed = age(stamp, self.stamp);
            self.stamp = stamp;
            let point = if raw.len() == 8 {
                [
                    u32::from_le_bytes(raw[..4].try_into().unwrap()) as f64 / 1e6,
                    u32::from_le_bytes(raw[4..].try_into().unwrap()) as f64 / 1e6,
                ]
            } else {
                [0., 0.]
            };
            let layout = raw.len() == 8
                && point[0] > 0.
                && point[0] <= 85.05112878
                && point[1] > 0.
                && point[1] <= 180.;
            let (distance, course) = self
                .point
                .filter(|_| layout)
                .map_or((0., 0.), |old| displacement(old, point));
            let consistent = self.point.is_some()
                && (0.5..=TIMEOUT).contains(&elapsed)
                && distance <= (90. * elapsed).min(15. + 2. * self.travel);
            if layout && fresh && speed_ok {
                self.runs = if consistent {
                    (self.runs + 1).min(3)
                } else {
                    1
                };
                // The 1 Hz bus can sample the same receiver update twice.
                // Count distinct reports, not the intervening carState ticks.
                if self.point == Some(point) {
                    self.repeats = self.repeats.saturating_add(1);
                } else {
                    self.repeats = 0;
                    self.frozen_travel = 0.;
                }
                // Preserve the display across one repeat without feeding an
                // old position to the moving GPS projector as a new fix.
                self.repeated_while_moving = self.repeats == 1 && self.frozen_travel > 15.;
                self.frozen = self.repeats >= 2 && self.frozen_travel > 15.;
                if consistent && self.runs >= 3 && distance >= 5. && speed >= 2. && !non_drive {
                    self.heading = course;
                    self.heading_stamp = stamp;
                    self.heading_point = point;
                    self.heading_travel = 0.;
                    self.stopped = false;
                } else if consistent && (self.stopped || speed < 2.) {
                    let (offset, direction) = displacement(self.heading_point, point);
                    let delta = (direction - self.heading + 180.).rem_euclid(360.) - 180.;
                    if offset > STOP_COURSE_TRAVEL || (offset >= 5. && delta.abs() > 30.) {
                        self.heading_stamp = 0;
                    }
                } else if !consistent {
                    self.heading_stamp = 0;
                }
                self.point = Some(point);
                self.accepted = self.runs >= 3;
            } else {
                self.point = None;
                self.runs = 0;
                self.heading_stamp = 0;
                self.accepted = false;
            }
            self.travel = 0.;
        }
        let valid = fresh && self.accepted && speed_ok && !self.frozen;
        if !fresh {
            self.runs = 0;
            self.accepted = false;
        }
        // Keep the live point for the parked locator. Never carry a course
        // across a gear change, bad speed, sample gap or frozen receiver.
        let elapsed = age(now, self.heading_stamp);
        let recent = (0. ..=TIMEOUT).contains(&elapsed);
        // Allow two extra 1 Hz samples while braking to a stop. A rolling
        // corner must not arm the long departure hold on an old course.
        let stopping = speed < 2. && elapsed <= TIMEOUT + 2.;
        self.stopped |= speed < 0.5 && stopping;
        let holding = (stopping || (self.stopped && speed <= 7.))
            && self.heading_travel <= STOP_COURSE_TRAVEL
            && (0. ..=STOP_COURSE_AGE).contains(&elapsed);
        let heading_valid = valid && !non_drive && self.heading_stamp > 0 && (recent || holding);
        if !heading_valid {
            self.heading_stamp = 0;
            self.stopped = false;
        }
        let point = self.point.unwrap_or([0., 0.]);
        Fix {
            available: self.stamp > 0,
            valid,
            latitude: point[0],
            longitude: point[1],
            sample_mono_time: self.stamp,
            heading_deg: self.heading,
            heading_valid,
            repeated_while_moving: valid && self.repeated_while_moving,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dbc_profile_is_verified_by_layout_and_not_vehicle_name() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../opendbc_repo/opendbc/dbc/hyundai_canfd_generated.dbc");
        let source = std::fs::read_to_string(path).unwrap();
        assert!(supported(&Dbc::parse("any-car", &source).unwrap()));
        for source in [
            source.replace(
                "BO_ 884 VEHICLE_POSITION_374: 8",
                "BO_ 885 VEHICLE_POSITION_374: 8",
            ),
            source.replace(
                "SG_ LATITUDE : 0|32@1+ (0.000001,0)",
                "SG_ LATITUDE : 0|32@1- (0.000001,0)",
            ),
        ] {
            assert!(!supported(
                &Dbc::parse("HYUNDAI IONIQ 5 PE", &source).unwrap()
            ));
        }
    }
    fn bytes(lat: f64, lon: f64) -> Vec<u8> {
        [(lat * 1e6).round() as u32, (lon * 1e6).round() as u32]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect()
    }
    #[test]
    fn requires_three_consistent_samples_and_rejects_stale_and_frozen_positions() {
        let mut gps = VehicleGps::default();
        for second in 1..=3 {
            let fix = gps.update(
                second * 1_000_000_000,
                second * 1_000_000_000,
                false,
                &bytes(37. + second as f64 * 0.0001, 127.),
                10.,
                false,
            );
            assert_eq!(fix.valid, second == 3);
            assert_eq!(fix.heading_valid, second == 3);
        }
        let last = bytes(37.0003, 127.);
        assert!(
            !gps.update(6_000_000_001, 3_000_000_000, false, &last, 10., false)
                .valid
        );
        assert!(
            !gps.update(7_000_000_000, 7_000_000_000, false, &last, 10., false)
                .valid
        );
        assert!(
            !gps.update(8_000_000_000, 8_000_000_000, false, &last, 10., false)
                .valid
        );
    }
    fn sample(gps: &mut VehicleGps, t: u64, lat: f64, lon: f64, speed: f64) -> Fix {
        let stamp = t * 1_000_000_000;
        gps.update(stamp, stamp, false, &bytes(lat, lon), speed, false)
    }

    fn approaching_stop() -> VehicleGps {
        let mut gps = VehicleGps::default();
        for t in 1..=3 {
            let fix = sample(&mut gps, t, 37. + t as f64 * 0.0001, 127., 10.);
            assert_eq!(fix.heading_valid, t == 3);
        }
        gps
    }

    #[test]
    fn drive_filter_noise_and_a_66_second_light_do_not_erase_course() {
        let mut gps = approaching_stop();
        for t in 4..=69 {
            let fix = sample(&mut gps, t, 37.0003, 127., -0.00028);
            assert!(fix.valid && fix.heading_valid);
            assert_eq!((fix.latitude, fix.heading_deg), (37.0003, 0.));
        }
        assert_eq!(gps.frozen_travel, 0.);
        for (t, speed, lat) in [
            (70, 0.5, 37.0003),
            (71, 1.9, 37.00032),
            (72, 3., 37.00035),
            (73, 5.5, 37.00040),
        ] {
            let fix = sample(&mut gps, t, lat, 127., speed);
            assert!(fix.valid && fix.heading_valid);
        }
        assert_eq!(gps.heading_stamp, 73_000_000_000);
    }

    #[test]
    fn held_course_has_time_travel_and_direction_limits() {
        let mut gps = approaching_stop();
        for t in 4..=184 {
            let fix = sample(&mut gps, t, 37.0003, 127., 0.);
            assert_eq!(fix.heading_valid, t <= 183);
        }
        for (north, east, end) in [(0.000008, 0., 29), (0., 0.000015, 8)] {
            let mut gps = approaching_stop();
            assert!(sample(&mut gps, 4, 37.0003, 127., 0.).heading_valid);
            for t in 5..=end + 1 {
                let steps = (t - 4) as f64;
                let fix = sample(
                    &mut gps,
                    t,
                    37.0003 + steps * north,
                    127. + steps * east,
                    1.,
                );
                assert!(fix.valid);
                if t == end + 1 {
                    assert!(!fix.heading_valid);
                }
            }
        }
    }

    #[test]
    fn creeping_without_a_stop_does_not_arm_the_departure_hold() {
        let mut gps = approaching_stop();
        for t in 4..=9 {
            let fix = sample(&mut gps, t, 37.0003 + (t - 3) as f64 * 0.00001, 127., 1.);
            assert!(fix.valid);
            assert_eq!(fix.heading_valid, t <= 7);
        }
    }

    #[test]
    fn held_course_cannot_survive_faults_or_non_drive() {
        let last = bytes(37.0003, 127.);
        for speed in [-0.51, f64::NAN, 90.01] {
            let fix =
                approaching_stop().update(3_100_000_000, 3_000_000_000, false, &last, speed, false);
            assert!(!fix.valid && !fix.heading_valid);
        }
        let mut gps = approaching_stop();
        assert!(
            !gps.update(4_000_000_000, 4_000_000_000, false, &last, 0., true)
                .heading_valid
        );
        assert!(!sample(&mut gps, 5, 37.0003, 127., 0.).heading_valid);
        for (raw, timeout) in [(bytes(37.01, 127.), false), (last.clone(), true)] {
            let fix =
                approaching_stop().update(4_000_000_000, 4_000_000_000, timeout, &raw, 0., false);
            assert!(!fix.valid && !fix.heading_valid);
        }
        let mut gps = approaching_stop();
        for t in 4..=7 {
            let fix = sample(&mut gps, t, 37.0003, 127., 4.);
            assert_eq!(fix.valid, t < 7);
            if t == 7 {
                assert!(!fix.heading_valid);
            }
        }
    }

    #[test]
    fn one_repeated_highway_fix_keeps_course_until_the_next_position() {
        for kph in [60., 100., 120., 150.] {
            let speed = kph / 3.6;
            let mut gps = approaching_stop();
            let north = |metres: f64| bytes(37.0003 + (metres / 6_371_000.).to_degrees(), 127.);
            // The second receiver update spans two seconds of motion. Include
            // 5 m of position error without widening either displacement cap.
            let mut raw = north(0.);
            for tick in 301..=500 {
                if tick == 500 {
                    raw = north(2. * speed + 5.);
                }
                let fix = gps.update(
                    tick * 10_000_000,
                    tick / 100 * 1_000_000_000,
                    false,
                    &raw,
                    speed,
                    false,
                );
                assert!(fix.valid && fix.heading_valid, "{kph} km/h tick {tick}");
                assert_eq!(fix.repeated_while_moving, (400..500).contains(&tick));
                assert_eq!(
                    gps.heading_stamp,
                    if tick < 500 { 3 } else { 5 } * 1_000_000_000
                );
            }
            assert_eq!(gps.repeats, 0);
            assert_eq!(gps.frozen_travel, 0.);
        }
    }

    #[test]
    fn moving_receiver_freezes_on_second_repeat_and_recovers_on_real_motion() {
        let mut gps = approaching_stop();
        for t in 4..=6 {
            let fix = sample(&mut gps, t, 37.0003, 127., 30.);
            assert_eq!((fix.valid, fix.heading_valid), (t == 4, t == 4));
            assert_eq!(gps.frozen, t >= 5);
            assert_eq!(fix.repeated_while_moving, t == 4);
        }
        let fix = sample(&mut gps, 7, 37.00057, 127., 30.);
        assert!(fix.valid && fix.heading_valid);
        assert_eq!(gps.repeats, 0);
    }

    #[test]
    fn repeated_fix_does_not_expand_jump_limits_or_refresh_stale_course() {
        for (speed, jump) in [(20., 56.), (150. / 3.6, 91.)] {
            let mut gps = approaching_stop();
            assert!(sample(&mut gps, 4, 37.0003, 127., speed).valid);
            let fix = sample(&mut gps, 5, 37.0003 + jump / 111_195., 127., speed);
            assert!(!fix.valid && !fix.heading_valid);
        }
        let mut gps = approaching_stop();
        assert!(sample(&mut gps, 4, 37.0003, 127., 30.).heading_valid);
        let stalled = |gps: &mut VehicleGps, now| {
            gps.update(now, 4_000_000_000, false, &bytes(37.0003, 127.), 30., false)
        };
        let fix = stalled(&mut gps, 5_500_000_001);
        assert!(fix.valid && !fix.heading_valid);
        assert!(!stalled(&mut gps, 6_500_000_001).valid);
    }

    #[test]
    fn highway_motion_between_samples_is_not_a_frozen_coordinate() {
        let mut gps = VehicleGps::default();
        for second in 1..=4 {
            let fix = gps.update(
                second * 1_000_000_000,
                second * 1_000_000_000,
                false,
                &bytes(37. + second as f64 * 0.0003, 127.),
                33.,
                false,
            );
            assert_eq!(fix.valid, second >= 3);
        }
        let fix = gps.update(
            5_000_000_000,
            5_000_000_000,
            false,
            &bytes(37.0015, 127.),
            33.,
            true,
        );
        assert!(fix.valid);
        assert!(!fix.heading_valid);
    }
    #[test]
    fn invalid_speed_raw_length_jump_or_bus_timeout_cannot_produce_a_fix() {
        for (raw, speed, timeout) in [
            (bytes(37., 127.), f64::NAN, false),
            (vec![0; 7], 0., false),
            (bytes(37., 127.), 0., true),
            (bytes(0., 127.), 0., false),
        ] {
            let fix = VehicleGps::default().update(
                1_000_000_000,
                1_000_000_000,
                timeout,
                &raw,
                speed,
                false,
            );
            assert!(!fix.valid);
        }
    }
}
