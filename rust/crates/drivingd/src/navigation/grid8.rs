//! 04c3bc80 map_client.MapInput and NavigationInputTracker for NOO v8.
//! This profile has its own command encoding. Neither NavModelCommand nor
//! other graphs' subscribers and vectors change when the peer switches.
use super::*;
use openpilot_mapsd::route::{RouteSelection, MAX_ROUTE_POINTS};
use openpilot_messaging::{
    parallax::{Guidance, NooValidity},
    state::State,
};
use openpilot_modeld::navigation::{valhalla_type, MAX_NAVIGATION_DISTANCE_M};

#[derive(Default)]
pub struct Grid8Navigation {
    subscriber: Option<SubMaster>,
    demand_at: f64,
    route: Route,
}

pub struct Input {
    pub route_id: u64,
    pub command: [f32; NAVIGATION_LEN],
    pub changed_ns: u64,
    guidance: Guidance,
}

const SERVICES: [&str; 3] = ["navInstructionCarrot", "navRoute", "carrotMan"];

impl Grid8Navigation {
    pub fn update(&mut self, enabled: bool, speed: f32) -> Option<Input> {
        if !enabled {
            if self.subscriber.is_some() {
                *self = Self::default();
            }
            return None;
        }
        let sub = match &mut self.subscriber {
            Some(sub) => sub,
            None => self
                .subscriber
                .insert(SubMaster::for_runtime(&SERVICES, SubscriberOptions::default()).ok()?),
        };
        if sub.update(Duration::ZERO).is_err() {
            self.route = Route::default();
            return None;
        }
        let now = crate::clock::monotonic();
        if now - self.demand_at >= 1. {
            self.demand_at = now;
            let _ = std::fs::write(DEMAND_PATH, b"1");
        }
        self.route.read(&sub.state, now, speed)
    }

    /// Inference can span a cancellation or route change. Poll without
    /// advancing the turn tracker twice for the same camera frame.
    pub fn recheck(&mut self, input: &Input, rendered_ns: u64) -> Option<NooValidity> {
        let sub = self.subscriber.as_mut()?;
        if sub.update(Duration::ZERO).is_err() {
            self.route = Route::default();
            return None;
        }
        self.route
            .recheck(&sub.state, crate::clock::monotonic(), input, rendered_ns)
    }
}

#[derive(Default)]
struct Route {
    selection: RouteSelection,
    id: u64,
    owner: u64,
    changed_ns: u64,
    tracker: Tracker,
}

impl Route {
    fn observe(&mut self, state: &State, now: f64) -> Option<Guidance> {
        let route = state.topic("navRoute").ok()?;
        if route.updated {
            let event::NavRoute(Ok(r)) = route.event().ok()?.which().ok()? else {
                *self = Self::default();
                return None;
            };
            if !route.valid
                || route.log_mono_time == 0
                || route.log_mono_time < self.changed_ns
                || route.log_mono_time > (now * 1e9).round() as u64
                || !r.has_coordinates()
            {
                *self = Self::default();
                return None;
            }
            let points = r
                .get_coordinates()
                .ok()?
                .iter()
                .take(MAX_ROUTE_POINTS + 1)
                .map(|p| [f64::from(p.get_longitude()), f64::from(p.get_latitude())])
                .collect::<Vec<_>>();
            // Only navd's empty heartbeat may coexist with an external
            // route. An explicit withdrawal from the owner always clears it.
            let owner = r.get_carrot_route_owner();
            let heartbeat =
                owner == 0 && self.owner != 0 && r.get_carrot_route_id() == 0 && points.is_empty();
            if !heartbeat && (owner == u64::MAX || points.is_empty()) {
                *self = Self::default();
                return None;
            }
            if !heartbeat && self.owner != owner {
                *self = Self {
                    owner,
                    ..Self::default()
                };
            }
            if let Some((id, selected)) = self.selection.update(r.get_carrot_route_id(), &points) {
                self.id = if selected.is_empty() { 0 } else { id };
                self.changed_ns = route.log_mono_time;
                self.tracker = Tracker::default();
            }
        }
        let nav = state.topic("navInstructionCarrot").ok()?;
        if nav.log_mono_time < self.changed_ns || self.id == 0 {
            self.tracker = Tracker::default();
            return None;
        }
        let guidance = Guidance::read(state, now).filter(|g| g.owner == self.owner);
        if guidance.is_none() {
            *self = Self::default();
        }
        guidance
    }

    fn recheck(
        &mut self,
        state: &State,
        now: f64,
        input: &Input,
        rendered_ns: u64,
    ) -> Option<NooValidity> {
        let live = self.observe(state, now)?;
        let ns = (now * 1e9).round() as u64;
        let expires_ns = input
            .guidance
            .expires_ns
            .min(rendered_ns.checked_add(500_000_000)?);
        (self.changed_ns == input.changed_ns
            && self.id == input.route_id
            && live.key == input.guidance.key
            && live.instruction_ns >= input.guidance.instruction_ns
            && (self.changed_ns..=ns).contains(&rendered_ns)
            && ns < expires_ns)
            .then_some(NooValidity {
                key: live.key,
                expires_ns,
            })
    }

    fn read(&mut self, state: &State, now: f64, speed: f32) -> Option<Input> {
        let guidance = self.observe(state, now)?;
        let nav = state.topic("navInstructionCarrot").ok()?;
        let age = now - nav.receive_time;
        let event::NavInstructionCarrot(Ok(ni)) = nav.event().ok()?.which().ok()? else {
            return None;
        };
        let steps = ni.get_all_maneuvers().ok()?;
        if steps.is_empty() || !speed.is_finite() || speed < 0. {
            self.tracker = Tracker::default();
            return None;
        }
        let maneuvers = steps.iter().map(|step| Maneuver {
            distance: step.get_distance(),
            kind: step
                .get_type()
                .ok()
                .and_then(|t| t.to_str().ok())
                .unwrap_or(""),
            modifier: step
                .get_modifier()
                .ok()
                .and_then(|t| t.to_str().ok())
                .unwrap_or(""),
        });
        Some(Input {
            route_id: self.id,
            command: self.tracker.update(
                maneuvers,
                arrival_modifier(ni),
                now,
                age,
                f64::from(speed),
            ),
            changed_ns: self.changed_ns,
            guidance,
        })
    }
}

/// The turn the instruction itself still reports at 0 m. Carrot counts the
/// first maneuver past zero using odometry while this one stays at 0.
fn arrival_modifier(ni: nav_instruction::Reader<'_>) -> Option<&str> {
    (ni.get_maneuver_distance() == 0. && ni.get_maneuver_type().ok()?.to_str() == Ok("turn"))
        .then(|| ni.get_maneuver_modifier().ok()?.to_str().ok())
        .flatten()
}

#[derive(Default)]
struct Tracker {
    last: Option<f64>,
    approach: Option<(usize, f64)>,
    arrival: Option<Arrival>,
}

struct Arrival {
    command: usize,
    start: f64,
    moving: f64,
    distance: f64,
}

impl Tracker {
    fn update<'a>(
        &mut self,
        mut steps: impl Iterator<Item = Maneuver<'a>>,
        arrival_modifier: Option<&str>,
        now: f64,
        age: f64,
        speed: f64,
    ) -> [f32; NAVIGATION_LEN] {
        if self
            .last
            .is_some_and(|prev| !(0. ..2.).contains(&(now - prev)))
        {
            *self = Self::default();
        }
        let dt = now - self.last.replace(now).unwrap_or(now);
        let traveled = speed * age;
        let primary = steps.next().and_then(|m| {
            let cmd = valhalla_type(m.kind, m.modifier)?;
            let raw = f64::from(m.distance);
            let city = matches!(cmd, 10 | 11 | 14 | 15);
            let signed = raw.is_finite()
                && raw < 0.
                && city
                && m.kind == "turn"
                && Some(m.modifier) == arrival_modifier;
            let ahead = 0. ..=f64::from(MAX_NAVIGATION_DISTANCE_M) + traveled;
            (signed || (cmd > 6 && ahead.contains(&raw))).then_some((cmd, raw, city, signed))
        });
        let upcoming = || navigation_input(steps.filter(|m| m.distance > 0.), traveled as f32);
        let Some((cmd, raw, city, signed)) = primary else {
            *self = Self::default();
            return upcoming();
        };
        if self.approach.is_none_or(|(c, _)| c != cmd)
            && self.arrival.as_ref().is_none_or(|a| a.command != cmd)
        {
            self.approach = None;
            self.arrival = None;
        }
        let mut command = [0.; NAVIGATION_LEN];
        command[cmd] = 1.;
        // Even if the car crossed zero since receipt, a positive distance
        // confirms the approach for subsequent 0 m reports.
        if raw > 0. {
            self.approach = (raw <= 60.).then_some((cmd, now));
        }
        if raw > 0. && raw >= traveled {
            if raw > 2. {
                self.arrival = None;
            }
            command[46] = ((raw - traveled) / 100.) as f32;
            return command;
        }
        let next = upcoming();
        let approached = self.approach.is_some_and(|(c, t)| {
            c == cmd
                && ((0. ..=5.).contains(&(now - t))
                    || self.arrival.as_ref().is_some_and(|a| a.command == cmd))
        });
        if !approached || (!city && next.iter().any(|&x| x != 0.)) {
            self.arrival = None;
            return next;
        }
        // Zero by itself is not a turn. A real countdown may briefly remain
        // at zero while crossing, but cannot be held indefinitely at speed.
        let moving = if speed >= 0.5 { dt } else { 0. };
        if self.arrival.as_ref().is_none_or(|a| a.command != cmd) {
            self.arrival = Some(Arrival {
                command: cmd,
                start: now,
                moving,
                distance: (traveled - raw).max(0.),
            });
        } else if let Some(a) = &mut self.arrival {
            a.moving += moving;
            a.distance += speed * moving;
        }
        if let Some(a) = self.arrival.as_mut().filter(|_| signed) {
            // A packet gap can skip metres. Never lose that distance, even
            // if a subsequent report steps back towards zero.
            a.distance = a.distance.max(traveled - raw);
        }
        // A high-speed straight pass-through never keeps a city turn.
        if city && speed > 60. / 3.6 {
            *self = Self::default();
            return next;
        }
        // Jetlink discards this vector unless the current map also matches.
        let (distance, seconds) = if matches!(cmd, 10 | 11) {
            (20., 4.)
        } else {
            (35., 6.)
        };
        if self.arrival.as_ref().is_some_and(|a| {
            a.distance <= distance && a.moving <= seconds && (0. ..=60.).contains(&(now - a.start))
        }) {
            return command;
        }
        if signed {
            *self = Self::default();
        }
        next
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(now: f64, fill: impl FnOnce(event::Builder<'_>)) -> Vec<u8> {
        let mut msg = capnp::message::Builder::new_default();
        let mut root = msg.init_root::<event::Builder>();
        root.set_log_mono_time((now * 1e9).round() as u64);
        root.set_valid(true);
        fill(root);
        capnp::serialize::write_message_to_words(&msg)
    }

    fn identity(session: &str) -> u64 {
        openpilot_messaging::parallax::route_owner("naver_v1", session).unwrap()
    }

    fn carrot(now: f64, session: &str) -> Vec<u8> {
        packet(now, |e| {
            let mut c = e.init_carrot_man();
            c.set_external_route_active(!session.is_empty());
            c.set_navi_owner("naver_v1");
            c.set_navi_session_id(session);
            c.set_navi_lifecycle("guiding");
            c.set_navi_control_allowed(true);
        })
    }

    fn nav(now: f64, session: &str, side: &str) -> Vec<u8> {
        packet(now, |e| {
            let mut n = e.init_nav_instruction_carrot();
            if !session.is_empty() {
                n.set_carrot_route_owner(identity(session));
            }
            let mut list = n.init_all_maneuvers(1);
            let mut step = list.reborrow().get(0);
            step.set_type("turn");
            step.set_modifier(side);
            step.set_distance(40.);
        })
    }

    fn path(now: f64, session: &str, end: Option<f32>) -> Vec<u8> {
        packet(now, |e| {
            let mut r = e.init_nav_route();
            if !session.is_empty() {
                r.set_carrot_route_owner(identity(session));
            }
            let mut pts = r.init_coordinates(if end.is_some() { 2 } else { 0 });
            if let Some(end) = end {
                for (i, lon) in [(0, 127.), (1, end)] {
                    let mut p = pts.reborrow().get(i);
                    p.set_longitude(lon);
                    p.set_latitude(37.);
                }
            }
        })
    }

    fn start(session: &str) -> (State, Route, Input) {
        let mut state = State::new(&SERVICES, Default::default()).unwrap();
        let mut route = Route::default();
        state
            .update(
                10.,
                &[
                    carrot(10., session),
                    path(10., session, Some(127.01)),
                    nav(10., session, "right"),
                ],
            )
            .unwrap();
        let input = route.read(&state, 10., 10.).unwrap();
        (state, route, input)
    }

    #[test]
    fn zero_id_geometry_matches_mapsd_and_replacement_waits_for_new_guidance() {
        let (mut state, mut route, first) = start("A");
        let expected = RouteSelection::default()
            .update(0, &[[127., 37.], [f64::from(127.01_f32), 37.]])
            .unwrap()
            .0;
        assert_eq!(first.route_id, expected);
        assert_eq!(first.command[10], 1.);
        assert_eq!(first.guidance.expires_ns, 12_000_000_000);
        state.update(10.1, &[path(10.1, "", None)]).unwrap();
        assert_eq!(route.read(&state, 10.1, 10.).unwrap().route_id, expected);
        state
            .update(10.2, &[path(10.2, "A", Some(127.02))])
            .unwrap();
        assert!(route.read(&state, 10.2, 10.).is_none());
        state
            .update(10.3, &[carrot(10.3, "A"), nav(10.3, "A", "right")])
            .unwrap();
        assert_ne!(route.read(&state, 10.3, 10.).unwrap().route_id, expected);
        state.update(12.3, &[carrot(12.3, "A")]).unwrap();
        assert!(route.read(&state, 12.3, 10.).is_none());
    }

    #[test]
    fn owner_switch_with_an_empty_route_or_late_geometry_cannot_reuse_a_previous_map() {
        for replacement in [
            path(10.01, "B", None),
            path(10.01, "A", Some(127.01)),
            path(10.01, "", None),
        ] {
            let (mut state, mut route, first) = start("A");
            state
                .update(
                    10.01,
                    &[replacement, carrot(10.01, "B"), nav(10.01, "B", "right")],
                )
                .unwrap();
            assert!(route
                .recheck(&state, 10.01, &first, 10_000_000_000)
                .is_none());
            assert!(route.read(&state, 10.01, 10.).is_none());
            state
                .update(
                    10.02,
                    &[path(10.02, "B", Some(127.01)), nav(10.02, "B", "right")],
                )
                .unwrap();
            let second = route.read(&state, 10.02, 10.).unwrap();
            assert_eq!(first.route_id, second.route_id);
            assert_ne!(first.changed_ns, second.changed_ns);
            assert!(route
                .recheck(&state, 10.03, &second, 10_000_000_000)
                .is_none());
            assert!(route
                .recheck(&state, 10.03, &second, 10_020_000_000)
                .is_some());
        }
    }

    #[test]
    fn recheck_rejects_cancellation_withdrawal_and_changed_guidance_in_flight() {
        for msg in [
            path(10.01, "A", None),
            nav(10.01, "B", "right"),
            nav(10.01, "A", "left"),
            path(10.01, "A", Some(127.02)),
            packet(10.01, |e| {
                e.init_nav_instruction_carrot();
            }),
            packet(10.01, |e| {
                let mut c = e.init_carrot_man();
                c.set_external_route_active(true);
                c.set_navi_owner("naver_v1");
                c.set_navi_session_id("A");
                c.set_navi_lifecycle("guiding");
                c.set_navi_control_allowed(true);
                c.set_navi_safety_rejection("off_route");
            }),
        ] {
            let (mut state, mut route, first) = start("A");
            state.update(10.01, &[msg]).unwrap();
            assert!(route
                .recheck(&state, 10.01, &first, 10_000_000_000)
                .is_none());
        }
    }

    #[test]
    fn mapbox_and_external_readouts_expire_at_the_earlier_of_map_and_instruction() {
        for session in ["", "A"] {
            let (mut state, mut route, first) = start(session);
            state.update(10.49, &[carrot(10.49, session)]).unwrap();
            let ok = route
                .recheck(&state, 10.49, &first, 10_000_000_000)
                .unwrap();
            assert_eq!(ok.expires_ns, 10_500_000_000);
            assert!(ok.current(&state, 10.499));
            assert!(!ok.current(&state, 10.5));
            assert!(route
                .recheck(&state, 10.5, &first, 10_000_000_000)
                .is_none());
            state.update(11.99, &[carrot(11.99, session)]).unwrap();
            let ok = route
                .recheck(&state, 11.99, &first, 11_950_000_000)
                .unwrap();
            assert_eq!(ok.expires_ns, 12_000_000_000);
            assert!(!ok.current(&state, 12.));
        }
    }

    #[test]
    fn zero_requires_an_approach_and_expires_after_crossing() {
        let mut tracker = Tracker::default();
        let mut run = |t, distance, speed| {
            tracker.update(
                [Maneuver {
                    distance,
                    kind: "turn",
                    modifier: "right",
                }]
                .into_iter(),
                None,
                t,
                0.,
                speed,
            )
        };
        assert_eq!(run(1., 0., 10.)[10], 0.);
        assert_eq!(run(1.1, 10., 10.)[46], 0.1);
        assert_eq!(run(1.2, 0., 10.)[10], 1.);
        assert_eq!(run(2.2, 0., 10.)[10], 1.);
        assert_eq!(run(3.3, 0., 10.)[10], 0.);
        assert_eq!(run(4., 2., 10.)[10], 1.);
        assert_eq!(run(4.1, 0., 18.)[10], 0.);
        assert_eq!(run(6.2, 0., 10.)[10], 0.);
    }

    fn turn(modifier: &str, distance: f32) -> Maneuver<'_> {
        Maneuver {
            distance,
            kind: "turn",
            modifier,
        }
    }

    #[test]
    fn signed_city_arrivals_keep_the_current_turn_within_the_existing_limits() {
        for (side, cmd, next, next_cmd, limit) in [
            ("left", 15, "right", 10, 35.),
            ("right", 10, "left", 15, 20.),
        ] {
            let mut tracker = Tracker::default();
            let mut report = |t, distance| {
                let steps = [turn(side, distance), turn(next, 80.)];
                tracker.update(steps.into_iter(), Some(side), t, 0.0125, 8.)
            };
            assert_eq!(report(1., -0.1)[next_cmd], 1.); // no approach yet
            assert_eq!(report(1.05, 0.3)[cmd], 1.);
            let crossing = report(1.1, -0.07);
            assert_eq!((crossing[cmd], crossing[46]), (1., 0.));
            assert_eq!(report(2.1, -15.26)[cmd], 1.);
            assert_eq!(report(3.1, -limit)[next_cmd], 1.);
            assert_eq!(report(3.15, -0.2)[next_cmd], 1.);
        }
    }

    #[test]
    fn a_negative_distance_cannot_start_or_revive_a_turn() {
        for (modifier, speed, now) in [
            (None, 8., 1.05),
            (Some("right"), 8., 1.05),
            (Some("left"), 18., 1.05),
            (Some("left"), 8., 7.),
        ] {
            let mut tracker = Tracker::default();
            let mut report = |distance, modifier, now, speed| {
                tracker.update(
                    [turn("left", distance)].into_iter(),
                    modifier,
                    now,
                    0.,
                    speed,
                )
            };
            assert_eq!(report(0.3, None, 1., 8.)[15], 1.);
            assert_eq!(report(-0.1, modifier, now, speed), [0.; NAVIGATION_LEN]);
            let later = report(-0.1, Some("left"), now + 0.05, 8.);
            assert_eq!(later, [0.; NAVIGATION_LEN]);
        }
    }

    #[test]
    fn a_turn_counted_past_zero_stays_current_until_the_next_guidance_point() {
        // carrot-man's odometry takes the first step below zero; the raw
        // instruction distance stays at 0 until the app announces the next one.
        let report = |now, raw, distance| {
            packet(now, |e| {
                let mut n = e.init_nav_instruction_carrot();
                n.set_carrot_route_owner(identity("A"));
                n.set_maneuver_type("turn");
                n.set_maneuver_modifier("right");
                n.set_maneuver_distance(raw);
                let mut list = n.init_all_maneuvers(2);
                for (i, side, distance) in [(0, "right", distance), (1, "left", 90.)] {
                    let mut step = list.reborrow().get(i);
                    step.set_type("turn");
                    step.set_modifier(side);
                    step.set_distance(distance);
                }
            })
        };
        let (mut state, mut route, _) = start("A");
        for (now, raw, distance, cmd) in [
            (10.2, 5., 1.2, 10),
            (10.4, 0., -0.4, 10),
            (11.4, 0., -8.4, 10),
            (11.6, 30., -10., 15), // no longer the same arrival
            (11.8, 0., -11.6, 15),
        ] {
            state
                .update(now, &[carrot(now, "A"), report(now, raw, distance)])
                .unwrap();
            let command = route.read(&state, now, 8.).unwrap().command;
            assert_eq!(command[cmd], 1., "{now} {distance}");
        }
    }
}
