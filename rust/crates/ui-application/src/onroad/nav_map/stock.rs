//! The stock frame owns visibility, position and continuity. Only its final
//! screen rotation may use livePose; keep both interpolation endpoints raw.
use super::{heading, messages, Pose, RouteFrame, ROUTE_EVERY};
use openpilot_cereal::car_capnp::car_state::{GearShifter, Reader};
use openpilot_messaging::state::State;

#[cfg(test)]
mod tests;

#[derive(Default)]
pub(super) struct Camera {
    // Last visible epoch, raw position with displayed bearing, and render time.
    last: Option<(u64, Pose, f64)>,
    follow: Option<(Pose, Pose, f64)>,
    initial_dot: bool,
    heading: heading::StockHeading,
    pose_times: (u64, u64),
    fix_time: u64,
}

fn event_time(state: &State, service: &str, now: f64) -> Option<u64> {
    let topic = state.topic(service).ok()?;
    let stamp = topic.log_mono_time;
    (topic.fresh(now, heading::INPUT_AGE)
        && stamp > 0
        && (0. ..=heading::INPUT_AGE).contains(&(now - stamp as f64 / 1e9)))
    .then_some(stamp)
}

impl Camera {
    pub(super) fn reset(&mut self) {
        self.last = None;
        self.follow = None;
        self.initial_dot = false;
        self.heading.reset();
        self.pose_times = (0, 0);
        self.fix_time = 0;
    }

    fn yaw(&mut self, state: &State, now: f64) -> Option<(f64, f64)> {
        let published = event_time(state, "livePose", now)?;
        let pose = messages::live_pose(state).ok()?;
        let measured = pose.get_timestamp();
        let angular = pose.get_angular_velocity_device().ok()?;
        // A redraw may see the same event. A re-published old measurement
        // must not advance the integrator.
        if !pose.get_inputs_o_k()
            || !pose.get_sensors_o_k()
            || !angular.get_valid()
            || measured == 0
            || measured > published
            || !(0. ..=heading::INPUT_AGE).contains(&(now - measured as f64 / 1e9))
            || ((published, measured) != self.pose_times
                && (published <= self.pose_times.0 || measured <= self.pose_times.1))
        {
            return None;
        }
        self.pose_times = (published, measured);
        // Device Z points down, so a right turn increases compass bearing.
        Some((
            published as f64 / 1e9,
            f64::from(angular.get_z()).to_degrees(),
        ))
    }

    fn course(&mut self, car: Reader<'_>, raw: f64, now: f64) -> Option<f64> {
        // A RouteFrame can also contain a north-up dot, a derived low-speed
        // course or a device fix. Require the checked vehicle heading itself.
        let gps = car.get_vehicle_gps().ok()?;
        let stamp = gps.get_sample_mono_time();
        let course = f64::from(gps.get_heading_deg());
        if !gps.get_available()
            || !gps.get_valid()
            || gps.get_repeated_while_moving()
            || !gps.get_heading_valid()
            || stamp == 0
            || stamp < self.fix_time
            || !(0. ..2.).contains(&(now - stamp as f64 / 1e9))
            || !(gps.get_latitude() > 0. && gps.get_latitude() < 85.)
            || !(gps.get_longitude() > 0. && gps.get_longitude() <= 180.)
            || !(0. ..=360.).contains(&course)
            || !(0. ..=360.).contains(&raw)
            || heading::difference(raw, course).abs() > 0.01
        {
            return None;
        }
        self.fix_time = stamp;
        Some(raw)
    }

    fn interpolate(&mut self, frame: &RouteFrame, to: Pose, now: f64) -> Pose {
        if matches!(
            frame.status.as_str(),
            "location" | "last_fix" | "route_wait"
        ) && frame.points.is_empty()
        {
            self.follow = None;
            return to;
        }
        let (from, previous, at) = self.follow.unwrap_or((to, to, now));
        // Repeated stationary coordinates also reach this timeout. It ends
        // interpolation only, not a continuously rendered IMU heading.
        if !(0. ..0.75).contains(&(now - at)) {
            self.follow = Some((to, to, now));
            return to;
        }
        let current = from.blend(previous, (now - at) / ROUTE_EVERY);
        if self.follow.is_none() || to != previous {
            self.follow = Some((current, to, now));
        }
        current
    }

    pub(super) fn pose(&mut self, frame: &RouteFrame, state: &State, now: f64) -> Option<Pose> {
        let camera = frame.camera.filter(|&[lon, lat, bearing]| {
            lon.abs() <= 180. && lat.abs() < 85. && bearing.is_finite() && (lon != 0. || lat != 0.)
        });
        let Some([longitude, latitude, bearing]) = camera else {
            self.reset();
            return None;
        };
        if !frame.valid_until.is_finite() || now >= frame.valid_until {
            // Locator frames live for 1 s, are published every ~0.8 s and
            // polled every 0.25 s. Hide an expired camera, but tolerate one
            // short refresh gap. Keep the last *visible* time for the guard.
            self.follow = None;
            self.heading.interrupt();
            return None;
        }
        let to = Pose {
            longitude,
            latitude,
            bearing,
            speed: 0.,
        };
        if let Some((epoch, previous, at)) = self.last {
            let meters = ((previous.longitude - longitude) * latitude.to_radians().cos())
                .hypot(previous.latitude - latitude)
                * 111_320.;
            if epoch != frame.epoch || !(0. ..0.75).contains(&(now - at)) || meters >= 45. {
                self.reset();
            }
        }
        let mut pose = self.interpolate(frame, to, now);
        let moving = event_time(state, "carState", now)
            .zip(messages::car_state(state).ok())
            .filter(|(_, car)| {
                let nav = car.get_vehicle_navi_display_route();
                frame.observed_at <= now
                    && nav.get_display_start_mono_time() == frame.epoch
                    && matches!(nav.get_display_status(), 1 | 2 | 4)
                    && car.get_can_valid()
                    && !car.get_can_timeout()
                    && car.get_gear_shifter() == Ok(GearShifter::Drive)
                    && !car.get_standstill()
            });
        // A last fix freezes rotation, but a moving car can still turn during
        // the hold. Keep motion so the usual yaw outage expires the anchor.
        let held = frame.status == "last_fix";
        let motion = moving.map(|(stamp, car)| (stamp as f64 / 1e9, f64::from(car.get_v_ego())));
        let (course, yaw) = if let Some((_, car)) = moving.filter(|_| !held) {
            (self.course(car, bearing, now), self.yaw(state, now))
        } else {
            (None, None)
        };
        let dot = frame.points.is_empty()
            && matches!(frame.status.as_str(), "location" | "route_wait")
            && bearing == 0.
            && course.is_none();
        if self.initial_dot {
            if let Some(course) = course {
                self.heading.first_course(course);
            }
        }
        self.initial_dot = dot && (self.last.is_none() || self.initial_dot);
        if held || (dot && self.fix_time != 0) {
            // Neither the held camera nor a north-up dot supplies a new course.
            if let Some((_, previous, _)) = self.last {
                pose.bearing = previous.bearing;
            }
        }
        pose.bearing = self.heading.update(now, pose.bearing, course, motion, yaw);
        self.last = Some((
            frame.epoch,
            Pose {
                bearing: pose.bearing,
                ..to
            },
            now,
        ));
        Some(pose)
    }
}
