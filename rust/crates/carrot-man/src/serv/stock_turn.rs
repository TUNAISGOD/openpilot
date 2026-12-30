use super::{settings::Settings, speed::current_speed, CarState};
use openpilot_navd::stock_turn::{Turn, CITY_TRACKING_WINDOW, DISTANCE_TOLERANCE, MIN_DISTANCE};

const COMFORT_DECEL: f64 = 1.0;
const MIN_MARGIN: f64 = 8.;
const MAX_TICK_GAP: f64 = 0.25;
// Below desire's pocket-lane window. Stock guidance supplies no lane choice.
const TURN_DISTANCE: f64 = 30.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Block {
    RouteOff,
    External,
    Inactive,
    Invalid,
    Driver,
    // A distant accelerator input suppresses this tick without retiring it.
    Accelerating,
    Stale,
    NoRoute,
    NoTurn(u64),
    NonCity,
    NoMatch,
    Passed,
}

impl Block {
    fn code(self, speed: bool) -> &'static str {
        match self {
            Self::Driver if speed => "driver_speed",
            Self::Invalid if speed => "invalid_speed",
            Self::Inactive if speed => "inactive_speed",
            Self::Driver | Self::Accelerating => "driver",
            Self::Invalid => "invalid",
            Self::Inactive => "inactive",
            Self::RouteOff => "route_off",
            Self::External => "external",
            Self::Stale => "stale",
            Self::NoRoute => "no_route",
            Self::NoTurn(_) => "no_turn",
            Self::NonCity => "non_city",
            Self::NoMatch => "no_match",
            Self::Passed => "passed",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Junction {
    pub turn: Turn,
    pub distance: f64,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Matched {
    pub junction: Junction,
    pub turn_block: Option<Block>,
}

pub(crate) type Observation = Result<Matched, Block>;

#[derive(Clone, Copy, Debug)]
struct Approach {
    junction: Junction,
    now: f64,
    odometer: f64,
    requested: bool,
}

impl Approach {
    fn remaining(self, now: f64, odometer: f64, speed: f64) -> Result<f64, Block> {
        let elapsed = now - self.now;
        if !(0. ..=MAX_TICK_GAP).contains(&elapsed) {
            return Err(Block::Stale);
        }
        let moved = odometer - self.odometer;
        // Allow 2 m of sampling skew between carState and selfdriveState.
        // An odometer reset or discontinuity cannot prove passage.
        if !(0. ..=speed * elapsed + 2.).contains(&moved) {
            return Err(Block::Invalid);
        }
        Ok(self.junction.distance - moved)
    }
}

#[derive(Clone, Debug, Default)]
pub struct Profile {
    last: Option<(Turn, f64, f64)>,
    approach: Option<Approach>,
    // The current active approach can outlive a short map gap, but never
    // an inactive tick. The longer-lived started key is for gas only.
    active_city: Option<Turn>,
    // Unlike last (cap smoothing), this survives an inactive tick or map gap.
    started: Option<Turn>,
    ramp: Option<Turn>,
    retired: Option<(Turn, Block)>,
    steering_cancelled: Option<Turn>,
    settings: Option<(u8, f64, f64)>,
    pub(super) passed_after_turn: bool,
    pub(super) pass_epoch: Option<u64>,
}

fn cluster_ratio(ratio: f64) -> f64 {
    if (0.5..=1.2).contains(&ratio) {
        ratio
    } else {
        1.
    }
}

fn braking_start(ego: f64, target: f64, margin: f64, decel: f64) -> f64 {
    (ego.powi(2) - target.powi(2)).max(0.) / (2. * decel) + margin
}

impl super::CarrotServ {
    pub(crate) fn tracking_stock_city(&self, turn: Turn) -> bool {
        self.stock_turn.active_city == Some(turn)
    }

    pub(crate) fn distant_stock_gas(
        &self,
        candidate: openpilot_navd::stock_turn::Candidate,
        ego: f64,
        ratio: f64,
    ) -> bool {
        // The 100 Hz edge may have no live map. Even the closest admissible
        // speed match must still be outside both turn and braking ranges.
        self.stock_turn.distant(
            &self.settings,
            candidate.turn,
            candidate.distance - CITY_TRACKING_WINDOW,
            ego,
            ratio,
        )
    }

    /// A driver edge can arrive while the map match is briefly withdrawn.
    /// Remember only the OEM candidate present on the edge itself.
    pub(crate) fn cancel_stock_turn(&mut self, turn: Turn, steering_only: bool) {
        if steering_only {
            self.stock_turn.steering_cancelled = Some(turn);
        } else {
            // The edge identifies its own candidate. Do not overwrite it
            // with the previous tick's approach when observing Driver.
            self.stock_turn.approach = None;
            self.stock_turn.active_city = None;
            self.stock_turn.ramp = None;
            self.stock_turn.retired = Some((turn, Block::Driver));
        }
    }
}

impl Profile {
    fn distant(
        &self,
        settings: &Settings,
        turn: Turn,
        distance: f64,
        ego: f64,
        ratio: f64,
    ) -> bool {
        let target = settings.stock_atc_turn_speed * cluster_ratio(ratio) / 3.6;
        let margin = (target * settings.stock_atc_turn_end).max(MIN_MARGIN);
        let start = braking_start(
            ego,
            target,
            margin,
            settings.deceleration.min(COMFORT_DECEL),
        );
        turn.city
            && matches!(settings.stock_atc_mode, 1..=3)
            && self.started != Some(turn)
            && self.retired.is_none_or(|(t, _)| t != turn)
            && (1. ..=145.).contains(&settings.stock_atc_turn_speed)
            && settings.stock_atc_turn_end.is_finite()
            && settings.deceleration.is_finite()
            && settings.deceleration > 0.
            && ego.is_finite()
            && ego >= 0.
            && distance > start.max(TURN_DISTANCE)
    }

    fn check_ramp(&mut self, turn: Turn, driver: bool) -> Result<(), Block> {
        if driver {
            self.retired = Some((turn, Block::Driver));
        }
        if let Some((_, reason)) = self.retired.filter(|(retired, _)| *retired == turn) {
            return Err(reason);
        }
        Ok(())
    }

    fn pass(&mut self, old: Approach, steering_allowed: bool) -> Observation {
        self.retired = Some((old.junction.turn, Block::Passed));
        self.passed_after_turn = old.requested && steering_allowed;
        self.pass_epoch = self.passed_after_turn.then_some(old.junction.turn.epoch);
        Err(Block::Passed)
    }

    /// An odometer advances a live OEM/Mapbox pair through map jitter. It
    /// cannot supply a missing match or start a turn. Only a previously
    /// requested turn on the same route can signal a normal crossing.
    pub(super) fn observe(
        &mut self,
        settings: &Settings,
        car: Option<&CarState>,
        observed: Observation,
        now: f64,
        odometer: f64,
    ) -> Observation {
        use Block::*;
        self.passed_after_turn = false;
        let mut pass_epoch = self.pass_epoch.take();
        let mut previous = self.approach.take();
        let previous_ramp = self.ramp.take();
        let mode = settings.stock_atc_mode;
        let steering = matches!(mode, 1 | 2);
        let config = (mode != 0).then_some((
            mode,
            settings.stock_atc_turn_speed,
            settings.stock_atc_turn_end,
        ));
        if !settings.vehicle_route_drive
            || self.settings != config
            || !matches!(observed, Err(NoMatch | Stale | Accelerating))
        {
            self.active_city = None;
        }
        if self.settings != config {
            self.settings = config;
            pass_epoch = None;
            previous = None;
            if self.last.is_some_and(|(t, _, _)| t.city) {
                self.last = None;
            }
        }
        if !settings.vehicle_route_drive {
            return Err(RouteOff);
        }
        // A Driver observation carries no junction. Use the last matched
        // ramp even before its speed cap starts, never the city passage logic.
        let current = observed.ok().map(|m| m.junction.turn);
        if let Some(turn) = current.or(previous_ramp).filter(|turn| !turn.city) {
            self.check_ramp(
                turn,
                matches!(observed, Err(Driver))
                    || car.is_some_and(|c| c.gas_pressed || c.brake_pressed),
            )?;
            self.ramp = current;
            return observed;
        }
        if mode == 0 {
            return observed;
        }
        if let Err(reason) = observed {
            if !matches!(reason, NoTurn(_)) {
                if let Some(old) = previous.filter(|_| reason == Driver) {
                    self.retired = Some((old.junction.turn, Driver));
                }
                return Err(reason);
            }
        }
        let car = car.ok_or(Inactive)?;
        if !matches!(mode, 1..=3)
            || !car.can_valid
            || car.can_timeout
            || !car.v_ego.is_finite()
            || car.v_ego < 0.
            || !car.v_cruise.is_finite()
            || !now.is_finite()
            || !odometer.is_finite()
            || odometer < 0.
        {
            return Err(Invalid);
        }
        if car.gas_pressed || car.brake_pressed {
            if let Ok(matched) = observed {
                let j = matched.junction;
                if car.brake_pressed
                    || !self.distant(settings, j.turn, j.distance, car.v_ego, car.v_clu_ratio)
                {
                    self.retired = Some((j.turn, Driver));
                }
            } else if let Some(old) = previous {
                self.retired = Some((old.junction.turn, Driver));
            }
            return Err(Driver);
        }
        if let Err(NoTurn(epoch)) = observed {
            if steering && car.steering_pressed {
                return Err(Driver);
            }
            if pass_epoch.is_some_and(|e| e != epoch)
                || previous.is_some_and(|p| p.junction.turn.epoch != epoch)
            {
                return Err(NoRoute);
            }
            if let Some(old) = previous {
                if old.remaining(now, odometer, car.v_ego)? < MIN_DISTANCE {
                    return self.pass(old, steering);
                }
            }
            self.pass_epoch = pass_epoch;
            return Err(NoTurn(epoch));
        }
        let mut matched = observed?;
        let junction = &mut matched.junction;
        let turn = junction.turn;
        if turn.epoch == 0
            || turn.stamp <= turn.epoch
            || !matches!(turn.side, 1 | 2)
            || !(MIN_DISTANCE..=turn.max_distance() + DISTANCE_TOLERANCE)
                .contains(&junction.distance)
        {
            return Err(Invalid);
        }
        if let Some((_, reason)) = self.retired.filter(|(retired, _)| *retired == turn) {
            // A map correction may put the crossing a few metres before the
            // OEM point. The same already-passed candidate is not a new turn.
            if reason == Passed
                && pass_epoch == Some(turn.epoch)
                && matched.turn_block.is_none()
                && !car.steering_pressed
            {
                self.pass_epoch = pass_epoch;
            }
            return Err(reason);
        }
        let same = previous.filter(|p| p.junction.turn == turn);
        // Steering intervention cancels this turn, never its independent
        // longitudinal profile. A set speed can also change automatically.
        // A temporary map dropout may discard the approach, but it must
        // not re-arm an instruction that the driver has already cancelled.
        if steering && (car.steering_pressed || matched.turn_block == Some(Driver)) {
            self.steering_cancelled = Some(turn);
        }
        if steering && self.steering_cancelled == Some(turn) {
            matched.turn_block = Some(Driver);
        }
        if let Some(old) = same {
            let remaining = old.remaining(now, odometer, car.v_ego)?;
            if (junction.distance - remaining).abs() > DISTANCE_TOLERANCE {
                return Err(NoMatch);
            }
            if remaining < MIN_DISTANCE {
                return self.pass(old, steering && matched.turn_block.is_none());
            }
            if old.junction.distance < TURN_DISTANCE {
                junction.distance = junction.distance.min(remaining);
            }
        }
        self.active_city = Some(turn);
        self.approach = Some(Approach {
            junction: *junction,
            now,
            odometer,
            requested: steering
                && matched.turn_block.is_none()
                && junction.distance < TURN_DISTANCE,
        });
        Ok(matched)
    }

    pub fn update(
        &mut self,
        settings: &Settings,
        input: Option<(&CarState, Junction)>,
        now: f64,
    ) -> Option<(f64, &'static str)> {
        let previous = self.last.take();
        let (car, junction) = input
            .filter(|(car, _)| settings.vehicle_route_drive && car.can_valid && !car.can_timeout)?;
        let city = junction.turn.city;
        let pedal = car.gas_pressed || car.brake_pressed;
        if !city {
            self.check_ramp(junction.turn, pedal).ok()?;
        } else if pedal {
            return None;
        }
        let (target, end_seconds, source) = if city {
            match settings.stock_atc_mode {
                0 if matches!(settings.auto_turn_control, 2 | 3) => (
                    settings.auto_turn_speed,
                    settings.auto_turn_end,
                    "stock_turn",
                ),
                2 | 3 => (
                    settings.stock_atc_turn_speed,
                    settings.stock_atc_turn_end,
                    "stock_turn",
                ),
                _ => return None,
            }
        } else {
            if !settings.vehicle_curve_control
                || !settings.vehicle_ramp_curve_control
                || !car.vehicle_navi_curve_road_allowed
                || !car.vehicle_navi_curve_route_active
                || car.vehicle_navi_curve_route_state != 1
                || car.vehicle_navi_junction_type != 1
                || car.vehicle_navi_junction_side != 2
                || junction.turn.side != 2
                || !matches!(car.vehicle_navi_frw_info, 1..=4)
            {
                return None;
            }
            // Only a current, matched exit can supply this profile. Keep
            // curve-derived limits when present, otherwise use the exit type.
            let target = if car.vehicle_navi_ramp_target_speed > 0. {
                car.vehicle_navi_ramp_target_speed
            } else if car.vehicle_navi_curve_is_ramp {
                car.vehicle_navi_curve_target_speed
            } else if car.vehicle_navi_frw_info == 4 {
                50.
            } else {
                60.
            };
            (target, 3., "stock_ramp")
        };
        let decel = settings.deceleration.min(COMFORT_DECEL);
        let ratio = cluster_ratio(car.v_clu_ratio);
        let target_ms = target * ratio / 3.6;
        let ego = car.v_ego;
        let cruise = car.v_cruise.min(145.);
        if !settings.deceleration.is_finite()
            || decel <= 0.
            || !(1. ..=145.).contains(&target)
            || !(target..255.).contains(&car.v_cruise)
            || !ego.is_finite()
            || !end_seconds.is_finite()
        {
            return None;
        }

        let margin = (target_ms * end_seconds).max(MIN_MARGIN);
        let start = braking_start(ego, target_ms, margin, decel);
        let continuous = previous.filter(|(turn, stamp, _)| {
            *turn == junction.turn && (0. ..=MAX_TICK_GAP).contains(&(now - stamp))
        });
        if continuous.is_none() && (junction.distance > start || ego <= target_ms) {
            return None;
        }
        let physical_cap = current_speed(
            junction.distance,
            (target_ms * 3.6, margin / target_ms),
            decel,
        );
        // A fresh profile starts from the car's own speed, not the set speed:
        // starting at cruise would waste seconds descending to where the car
        // already is, then arrive at the junction above the target.
        let fresh_start = cruise.min((ego * 3.6 / ratio).max(physical_cap / ratio));
        let (stamp, last_cap) =
            continuous.map_or((now, fresh_start), |(_, stamp, cap)| (stamp, cap));
        // Bound the descending target even if the junction is first matched
        // late or the position estimate jumps. The planner's cruise path and
        // its existing filters handle release as soon as the match is lost.
        // While the same junction stays matched the cap never rises: a
        // re-match that moves the junction further away must not lift it.
        let cap = (physical_cap / ratio)
            .max(last_cap.min(cruise) - decel * 3.6 / ratio * (now - stamp))
            .min(last_cap)
            .min(cruise);
        if city {
            // The profile has started even if another limit wins this tick.
            self.started = Some(junction.turn);
        }
        self.last = Some((junction.turn, now, cap));
        (cap < cruise).then_some((cap, source))
    }
}

pub(super) fn turn(mode: u8, observed: Observation) -> Option<(u8, f64)> {
    let matched = observed.ok()?;
    let junction = matched.junction;
    (matches!(mode, 1 | 2)
        && matched.turn_block.is_none()
        && junction.turn.city
        && junction.distance < TURN_DISTANCE)
        .then_some((junction.turn.side, junction.distance))
}

pub(super) fn status(
    settings: &Settings,
    observed: Observation,
    car: Option<&CarState>,
    speed_requested: bool,
    source: &str,
) -> &'static str {
    if settings.stock_atc_mode == 0 {
        return "off";
    }
    match observed {
        Err(reason) => reason.code(false),
        Ok(m) if !m.junction.turn.city => "non_city",
        Ok(Matched {
            turn_block: Some(reason),
            ..
        }) => reason.code(source == "stock_turn"),
        Ok(_) if turn(settings.stock_atc_mode, observed).is_some() => {
            if source == "stock_turn" {
                "turn_speed"
            } else {
                "turn"
            }
        }
        Ok(_) if source == "stock_turn" => "speed",
        Ok(_) if speed_requested => "other_limit",
        Ok(_)
            if matches!(settings.stock_atc_mode, 2 | 3)
                && car.is_some_and(|c| {
                    super::tick::cluster_kph(c).min(c.v_cruise) <= settings.stock_atc_turn_speed
                }) =>
        {
            "below_target"
        }
        Ok(_) => "approach",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::serv::{CarrotServ, InstructionInput, TickInput};
    use openpilot_cereal::log_capnp::event;

    fn settings() -> Settings {
        serde_json::from_value(serde_json::json!({
            "bump_speed": 28., "bump_time": 1., "bump_end_distance": 0.,
            "control_end": 0., "rear_hold_distance": 0., "control_mode": 2,
            "vehicle_can_control": 1, "school_control": false, "camera_control_mode": 0,
            "safety_factor": 1., "deceleration": 1.6, "countdown_mode": 0,
            "turn_speed_mode": 0, "map_turn_factor": 1., "auto_turn_speed": 32.,
            "auto_turn_map_change": 0, "auto_turn_control": 2, "auto_turn_end": 1.,
            "curve_lower_limit": 0., "is_metric": true, "road_limit_offset": -1.,
            "curve_factor": 0., "language": "en", "vehicle_route_drive": true
        }))
        .unwrap()
    }

    fn approaching() -> (CarState, Junction) {
        (
            CarState {
                can_valid: true,
                v_ego: 16.,
                v_cruise: 57.6,
                ..CarState::default()
            },
            Junction {
                turn: Turn {
                    epoch: 1,
                    stamp: 2,
                    side: 2,
                    city: true,
                },
                distance: 220.,
            },
        )
    }

    fn city(mode: u8) -> (CarrotServ, TickInput, Junction) {
        let (mut car, mut junction) = approaching();
        car.v_cruise = 80.;
        junction.distance = 26.7;
        let mut settings = settings();
        settings.stock_atc_mode = mode;
        let input = TickInput {
            now: 10.,
            car: Some(car),
            selfdrive_alive: true,
            distance_traveled: 100.,
            vision_speed: 250.,
            route_speed: 250.,
            gps: Default::default(),
            nav_instruction: None,
            lane_change_wait: 0,
            path_bend: None,
        };
        (CarrotServ::new(settings), input, junction)
    }

    #[test]
    fn stock_modes_publish_only_the_requested_turn_and_speed() {
        for (mode, global, turn, speed, status) in [
            (0, 2, false, true, "off"),
            (0, 0, false, false, "off"),
            (1, 2, true, false, "turn"),
            (2, 0, true, true, "turn_speed"),
            (3, 2, false, true, "speed"),
        ] {
            for side in [1, 2] {
                let (mut serv, input, mut j) = city(mode);
                serv.settings.auto_turn_control = global;
                j.turn.side = side;
                let decision = serv.tick_with_stock_junction(input, Some(j));
                let bytes = crate::wire::carrot(&serv, &decision, "", 1, "").unwrap();
                let msg = capnp::serialize::read_message(&bytes[..], Default::default()).unwrap();
                let event::CarrotMan(Ok(man)) =
                    msg.get_root::<event::Reader>().unwrap().which().unwrap()
                else {
                    panic!()
                };
                assert_eq!(man.get_stock_atc_turn(), turn);
                assert_eq!(
                    man.get_stock_atc_status().unwrap().to_str().unwrap(),
                    status
                );
                assert_eq!(
                    man.get_x_turn_info(),
                    if turn { i32::from(side) } else { -1 }
                );
                assert_eq!(man.get_x_dist_to_turn(), if turn { 26 } else { 0 });
                let kind = match (turn, side) {
                    (true, 1) => "turn left",
                    (true, 2) => "turn right",
                    _ => "none",
                };
                assert_eq!(man.get_atc_type().unwrap().to_str().unwrap(), kind);
                assert_eq!(man.get_stock_junction_target_speed() > 0., speed);
                assert_eq!(decision.source == "stock_turn", speed);
                assert!(!man.get_external_route_active());
                assert_eq!(serv.nav.turn_info, -1);
                assert_eq!(serv.turn_floor_until, 0.);
            }
        }
    }

    #[test]
    fn only_a_measured_near_turn_arms_and_a_passed_turn_cannot_rearm() {
        let (mut serv, mut input, mut j) = city(1);
        for distance in [55., 30.] {
            j.distance = distance;
            let d = serv.tick_with_stock_junction(input.clone(), Some(j));
            assert_eq!(d.stock_atc_status, "approach");
            assert_eq!(d.atc_type, "none");
        }
        j.distance = 29.;
        let d = serv.tick_with_stock_junction(input.clone(), Some(j));
        assert_eq!(d.stock_atc_turn, Some((2, 29.)));
        // A fresh match on the same branch jitters back across the threshold.
        j.distance = 32.;
        input.now += 0.05;
        input.distance_traveled += 1.;
        assert_eq!(
            serv.tick_with_stock_junction(input.clone(), Some(j))
                .stock_atc_turn,
            Some((2, 28.))
        );
        j.distance = 1.5;
        input.now += 0.05;
        serv.tick_with_stock_junction(input.clone(), Some(j));
        input.distance_traveled += 1.;
        input.now += 0.05;
        let d = serv.tick_with_stock_observation(input.clone(), Err(Block::NoTurn(j.turn.epoch)));
        assert_eq!(d.stock_atc_status, "passed");
        assert!(d.stock_atc_pass && !d.stock_atc_idle && d.stock_atc_turn.is_none());
        let d = serv.tick_with_stock_junction(input.clone(), Some(j));
        assert_eq!(d.stock_atc_status, "passed");
        assert!(!d.stock_atc_pass && d.stock_atc_idle && d.stock_atc_turn.is_none());
        let mut cancelled = serv.clone();
        let d = cancelled.tick_with_stock_observation(
            input.clone(),
            Ok(Matched {
                junction: j,
                turn_block: Some(Block::Driver),
            }),
        );
        assert!(!d.stock_atc_idle && !d.stock_atc_pass);
        let d = cancelled.tick_with_stock_junction(input.clone(), Some(j));
        assert!(!d.stock_atc_idle && !d.stock_atc_pass);
        j.turn.stamp += 1;
        j.distance = 20.;
        assert_eq!(
            serv.tick_with_stock_junction(input, Some(j)).stock_atc_turn,
            Some((2, 20.))
        );
    }

    #[test]
    fn map_point_before_oem_point_keeps_only_the_measured_crossing() {
        let (mut serv, mut input, mut j) = city(2);
        j.distance = 1.5;
        serv.tick_with_stock_junction(input.clone(), Some(j));
        input.distance_traveled += 1.;
        input.now += 0.05;
        let d = serv.tick_with_stock_junction(input.clone(), Some(j));
        assert!(d.stock_atc_pass && !d.stock_atc_idle);
        for observation in [Some(j), Some(j), None] {
            input.now += 0.05;
            let d = serv.tick_with_stock_observation(
                input.clone(),
                observation
                    .map(|junction| Matched {
                        junction,
                        turn_block: None,
                    })
                    .ok_or(Block::NoTurn(j.turn.epoch)),
            );
            assert!(!d.stock_atc_pass && d.stock_atc_idle && d.stock_atc_turn.is_none());
            assert_ne!(d.source, "stock_turn");
        }
        let d = serv.tick_with_stock_observation(input.clone(), Err(Block::NoMatch));
        assert!(!d.stock_atc_pass && !d.stock_atc_idle);
        let d = serv.tick_with_stock_junction(input, Some(j));
        assert!(!d.stock_atc_pass && !d.stock_atc_idle);
    }

    #[test]
    fn matched_distant_gas_releases_but_a_started_profile_cannot_rearm() {
        let (mut serv, mut input, mut j) = city(2);
        j.distance = 198.;
        input.car.as_mut().unwrap().gas_pressed = true;
        let d = serv.tick_with_stock_junction(input.clone(), Some(j));
        assert_ne!(d.source, "stock_turn");
        input.car.as_mut().unwrap().gas_pressed = false;
        j.distance = 50.;
        assert_eq!(
            serv.tick_with_stock_junction(input.clone(), Some(j)).source,
            "stock_turn"
        );
        serv.tick_with_stock_observation(input.clone(), Err(Block::Stale));
        j.distance = 190.;
        input.car.as_mut().unwrap().gas_pressed = true;
        serv.tick_with_stock_junction(input.clone(), Some(j));
        input.car.as_mut().unwrap().gas_pressed = false;
        j.distance = 50.;
        assert_eq!(
            serv.tick_with_stock_junction(input, Some(j))
                .stock_atc_status,
            "driver"
        );
    }

    #[test]
    fn stock_turn_and_speed_yield_immediately_to_driver_route_and_invalid_data() {
        let (mut serv, input, j) = city(2);
        assert_eq!(
            serv.tick_with_stock_junction(input.clone(), Some(j))
                .stock_atc_status,
            "turn_speed"
        );
        for fault in [
            "gas", "brake", "can", "time", "odometer", "map", "external", "off",
        ] {
            let mut s = serv.clone();
            let mut next = input.clone();
            let car = next.car.as_mut().unwrap();
            match fault {
                "gas" => car.gas_pressed = true,
                "brake" => car.brake_pressed = true,
                "can" => car.can_timeout = true,
                "time" => next.now += 0.3,
                "odometer" => next.distance_traveled -= 1.,
                "external" => {
                    next.nav_instruction = Some(InstructionInput {
                        kind: "turn".into(),
                        modifier: "left".into(),
                        primary_text: "Mapbox".into(),
                        maneuver_distance: 12.,
                        distance_remaining: 300.,
                        time_remaining: 30.,
                        speed_limit: 0.,
                    })
                }
                "off" => s.settings.vehicle_route_drive = false,
                _ => {}
            }
            let d = s.tick_with_stock_junction(next, (fault != "map").then_some(j));
            assert!(d.stock_atc_turn.is_none(), "{fault}");
            assert_ne!(d.source, "stock_turn", "{fault}");
            if fault == "external" {
                assert_eq!(d.atc_type, "turn left");
                assert_eq!(d.stock_atc_status, "external");
            } else {
                assert_eq!(d.atc_type, "none", "{fault}");
            }
            if matches!(fault, "gas" | "brake") {
                assert_eq!(d.stock_atc_status, "driver");
                let retry = s.tick_with_stock_junction(input.clone(), Some(j));
                assert_eq!(retry.stock_atc_status, "driver");
            }
        }
    }

    #[test]
    fn steering_inhibition_and_automatic_set_speed_changes_preserve_the_cap() {
        for mode in [1, 2, 3] {
            let (mut serv, mut input, j) = city(mode);
            let first = serv.tick_with_stock_junction(input.clone(), Some(j));
            input.now += 0.05;
            input.car.as_mut().unwrap().v_cruise += 1.;
            let next = serv.tick_with_stock_junction(input.clone(), Some(j));
            assert_eq!(next.stock_atc_status, first.stock_atc_status);
            input.now += 0.05;
            for (reason, status) in [
                (Block::Driver, "driver_speed"),
                (Block::Invalid, "invalid_speed"),
                (Block::Inactive, "inactive_speed"),
            ] {
                let mut s = serv.clone();
                input.car.as_mut().unwrap().steering_pressed = reason == Block::Driver;
                let d = s.tick_with_stock_observation(
                    input.clone(),
                    Ok(Matched {
                        junction: j,
                        turn_block: (mode != 3 && reason != Block::Driver).then_some(reason),
                    }),
                );
                assert!(d.stock_atc_turn.is_none() && !d.stock_atc_pass && !d.stock_atc_idle);
                assert_eq!(
                    d.stock_atc_status,
                    match mode {
                        1 => reason.code(false),
                        2 => status,
                        _ => "speed",
                    }
                );
                assert_eq!(d.source == "stock_turn", mode != 1);
                if mode != 1 {
                    assert!(d.desired_speed < next.desired_speed);
                }
            }
        }
    }

    #[test]
    fn cancelled_turn_stays_cancelled_across_a_map_gap_but_does_not_block_the_next_one() {
        let (mut serv, mut input, mut j) = city(2);
        let d = serv.tick_with_stock_junction(input.clone(), Some(j));
        assert!(d.stock_atc_turn.is_some());
        input.now += 0.05;
        input.car.as_mut().unwrap().steering_pressed = true;
        let d = serv.tick_with_stock_junction(input.clone(), Some(j));
        assert_eq!(d.stock_atc_status, "driver_speed");
        input.now += 0.05;
        input.car.as_mut().unwrap().steering_pressed = false;
        let d = serv.tick_with_stock_observation(input.clone(), Err(Block::NoMatch));
        assert!(!d.stock_atc_pass && d.stock_atc_turn.is_none());
        input.now += 0.05;
        let d = serv.tick_with_stock_junction(input.clone(), Some(j));
        assert_eq!(d.stock_atc_status, "driver_speed");
        assert!(d.stock_atc_turn.is_none());
        j.turn.stamp += 1;
        input.now += 0.05;
        assert!(serv
            .tick_with_stock_junction(input, Some(j))
            .stock_atc_turn
            .is_some());
    }

    #[test]
    fn only_confirmed_passage_of_an_active_turn_opens_the_downstream_hold() {
        for mode in [0, 1, 2, 3] {
            let (mut serv, mut input, mut j) = city(mode);
            j.distance = 1.5;
            serv.tick_with_stock_junction(input.clone(), Some(j));
            input.distance_traveled += 0.8;
            input.now += 0.05;
            for reason in [
                Block::NoMatch,
                Block::Driver,
                Block::Inactive,
                Block::Stale,
                Block::Invalid,
                Block::External,
                Block::NoRoute,
                Block::NoTurn(99),
            ] {
                let d = serv
                    .clone()
                    .tick_with_stock_observation(input.clone(), Err(reason));
                assert!(!d.stock_atc_pass && !d.stock_atc_idle, "{reason:?}");
            }
            for crossing in [true, false] {
                let d = serv
                    .tick_with_stock_observation(input.clone(), Err(Block::NoTurn(j.turn.epoch)));
                let bytes = crate::wire::carrot(&serv, &d, "", 1, "").unwrap();
                let msg = capnp::serialize::read_message(&bytes[..], Default::default()).unwrap();
                let event::CarrotMan(Ok(man)) =
                    msg.get_root::<event::Reader>().unwrap().which().unwrap()
                else {
                    panic!()
                };
                assert!(!man.get_stock_atc_turn());
                assert_eq!(man.get_stock_atc_pass(), crossing && matches!(mode, 1 | 2));
                assert_eq!(man.get_stock_atc_idle(), !crossing && matches!(mode, 1 | 2));
            }
        }
    }

    #[test]
    fn stock_speed_uses_its_own_seconds_and_yields_to_a_lower_camera_limit() {
        let (mut serv, mut input, mut j) = city(3);
        let car = input.car.as_mut().unwrap();
        car.v_ego = 10.;
        j.distance = 60.;
        serv.settings.stock_atc_turn_end = 0.;
        assert_eq!(
            serv.tick_with_stock_junction(input.clone(), Some(j))
                .stock_atc_status,
            "approach"
        );
        serv.settings.stock_atc_turn_end = 6.;
        assert_eq!(
            serv.tick_with_stock_junction(input.clone(), Some(j))
                .stock_atc_status,
            "speed"
        );
        serv.settings.camera_control_mode = 1;
        let car = input.car.as_mut().unwrap();
        car.speed_limit = 30.;
        car.speed_limit_distance = 5.;
        let d = serv.tick_with_stock_junction(input.clone(), Some(j));
        assert_eq!(d.source, "hda");
        assert_eq!(d.stock_atc_status, "other_limit");
        input.car.as_mut().unwrap().speed_limit_distance = 0.;
        assert_eq!(
            serv.tick_with_stock_junction(input.clone(), Some(j))
                .stock_atc_status,
            "speed"
        );
        input.car.as_mut().unwrap().speed_limit_distance = 5.;
        assert_eq!(serv.tick_with_stock_junction(input, Some(j)).source, "hda");
    }

    #[test]
    fn a_city_turn_below_target_still_signals_and_a_ramp_never_does() {
        let (mut serv, mut input, mut j) = city(2);
        input.car.as_mut().unwrap().v_ego = 5.;
        let d = serv.tick_with_stock_junction(input.clone(), Some(j));
        assert_eq!(d.atc_type, "turn right");
        assert_eq!(d.stock_atc_status, "turn");
        assert_ne!(d.source, "stock_turn");
        serv.settings.stock_atc_mode = 3;
        assert_eq!(
            serv.tick_with_stock_junction(input.clone(), Some(j))
                .stock_atc_status,
            "below_target"
        );
        j.turn.city = false;
        serv.settings.stock_atc_mode = 2;
        serv.settings.vehicle_curve_control = true;
        let car = input.car.as_mut().unwrap();
        car.v_ego = 16.;
        car.vehicle_navi_curve_route_active = true;
        car.vehicle_navi_curve_route_state = 1;
        car.vehicle_navi_curve_road_allowed = true;
        car.vehicle_navi_junction_type = 1;
        car.vehicle_navi_junction_side = 2;
        car.vehicle_navi_frw_info = 2;
        car.vehicle_navi_curve_is_ramp = true;
        car.vehicle_navi_curve_target_speed = 40.;
        let d = serv.tick_with_stock_junction(input, Some(j));
        assert_eq!(d.stock_atc_status, "non_city");
        assert_eq!(d.atc_type, "none");
        assert_eq!(d.source, "stock_ramp");
    }

    #[test]
    fn ramp_driver_override_outlives_release_but_not_a_new_turn_or_route() {
        for mode in [0, 1, 2, 3] {
            let (mut serv, mut input, mut j) = city(mode);
            serv.settings.vehicle_curve_control = true;
            serv.settings.vehicle_ramp_curve_control = true;
            j.turn.city = false;
            j.turn.stamp = 100;
            j.distance = 80.;
            let car = input.car.as_mut().unwrap();
            car.v_ego = 25.;
            car.v_cruise = 110.;
            car.vehicle_navi_curve_route_active = true;
            car.vehicle_navi_curve_route_state = 1;
            car.vehicle_navi_curve_road_allowed = true;
            car.vehicle_navi_junction_type = 1;
            car.vehicle_navi_junction_side = 2;
            car.vehicle_navi_frw_info = 2;
            assert_eq!(
                serv.tick_with_stock_junction(input.clone(), Some(j)).source,
                "stock_ramp"
            );
            let mut gap = serv.clone();
            let d = gap.tick_with_stock_observation(input.clone(), Err(Block::NoMatch));
            assert_ne!(d.source, "stock_ramp");
            assert_eq!(
                gap.tick_with_stock_junction(input.clone(), Some(j)).source,
                "stock_ramp"
            );
            for reason in ["gas", "brake", "driver"] {
                let mut s = serv.clone();
                let mut next = input.clone();
                next.now += 0.05;
                let car = next.car.as_mut().unwrap();
                car.gas_pressed = reason == "gas";
                car.brake_pressed = reason == "brake";
                let d = if reason == "driver" {
                    s.tick_with_stock_observation(next.clone(), Err(Block::Driver))
                } else {
                    s.tick_with_stock_junction(next.clone(), Some(j))
                };
                assert_ne!(d.source, "stock_ramp");
                next.car = input.car.clone();
                for offset in [0.10, 0.15, 1., 15., 40.] {
                    next.now = input.now + offset;
                    let d = s.tick_with_stock_junction(next.clone(), Some(j));
                    assert_ne!(d.source, "stock_ramp", "mode {mode}, {reason}, {offset}");
                    assert!(!d.stock_atc_pass && !d.stock_atc_idle && d.stock_atc_turn.is_none());
                }
                for (epoch, stamp) in [(1, 101), (2, 100)] {
                    let mut new = j;
                    new.turn.epoch = epoch;
                    new.turn.stamp = stamp;
                    assert_eq!(
                        s.clone()
                            .tick_with_stock_junction(next.clone(), Some(new))
                            .source,
                        "stock_ramp"
                    );
                }
            }
        }
    }

    #[test]
    fn exit_targets_are_bounded_and_lose_authority_on_merge_or_override() {
        for (frw, curve, target) in [
            (1, false, 60.),
            (2, false, 60.),
            (3, false, 60.),
            (4, false, 50.),
            (2, true, 43.),
        ] {
            let mut settings = settings();
            settings.vehicle_curve_control = true;
            settings.vehicle_ramp_curve_control = true;
            let (mut car, mut j) = approaching();
            j.turn.city = false;
            j.distance = 20.;
            car.v_ego = 25.;
            car.v_cruise = 90.;
            car.vehicle_navi_curve_route_active = true;
            car.vehicle_navi_curve_route_state = 1;
            car.vehicle_navi_curve_road_allowed = true;
            car.vehicle_navi_junction_type = 1;
            car.vehicle_navi_junction_side = 2;
            car.vehicle_navi_frw_info = frw;
            // The regular curve lever latch may already have expired.
            car.vehicle_navi_ramp_target_speed = if curve { 43. } else { 0. };
            let mut p = Profile::default();
            let mut last = 90.;
            for i in 0..=300 {
                let cap = p
                    .update(&settings, Some((&car, j)), f64::from(i) * 0.05)
                    .map_or(90., |c| c.0);
                assert!((0. ..=0.180001).contains(&(last - cap)));
                last = cap;
            }
            assert!((last - target).abs() < 1e-6);
            car.gas_pressed = true;
            assert!(p.update(&settings, Some((&car, j)), 15.05).is_none());
            car.gas_pressed = false;
            car.brake_pressed = true;
            assert!(p.update(&settings, Some((&car, j)), 15.1).is_none());
            car.brake_pressed = false;
            car.v_cruise = 110.;
            assert!(p.update(&settings, Some((&car, j)), 15.15).is_none());
            j.turn.stamp += 1;
            assert!(p.update(&settings, Some((&car, j)), 15.2).is_some());
            car.vehicle_navi_junction_type = 2;
            assert!(p.update(&settings, Some((&car, j)), 15.25).is_none());
        }
    }

    #[test]
    fn late_right_turn_starts_without_a_step_and_never_descends_above_comfort_decel() {
        let settings = settings();
        let (car, mut junction) = approaching();
        let mut profile = Profile::default();
        assert_eq!(profile.update(&settings, Some((&car, junction)), 0.), None);
        junction.distance = 22.;
        assert_eq!(profile.update(&settings, Some((&car, junction)), 1.), None);
        let mut previous = car.v_cruise;
        for tick in 1..=200 {
            let now = 1. + f64::from(tick) * 0.05;
            let (cap, reason) = profile
                .update(&settings, Some((&car, junction)), now)
                .unwrap();
            assert_eq!(reason, "stock_turn");
            assert!((previous - cap) / (0.05 * 3.6) <= COMFORT_DECEL + 1e-9);
            previous = cap;
        }
        junction.distance = 7.;
        for tick in 1..=120 {
            let now = 11. + f64::from(tick) * 0.05;
            let (cap, _) = profile
                .update(&settings, Some((&car, junction)), now)
                .unwrap();
            assert!((previous - cap) / (0.05 * 3.6) <= COMFORT_DECEL + 1e-9);
            previous = cap;
        }
        assert!((previous - 32.).abs() < 1e-9);
        assert_eq!(profile.update(&settings, None, 18.), None);
        assert_eq!(
            profile.update(&settings, Some((&car, junction)), 18.05),
            None
        );
    }

    #[test]
    fn a_car_below_the_set_speed_starts_descending_from_its_own_speed() {
        let settings = settings();
        let (mut car, mut junction) = approaching();
        car.v_cruise = 80.;
        car.v_ego = 40. / 3.6;
        junction.distance = 25.;
        let mut profile = Profile::default();
        let (cap, _) = profile
            .update(&settings, Some((&car, junction)), 1.)
            .unwrap();
        assert!(cap <= 40. + 1e-9, "starts at the car's speed, got {cap}");
        let (next, _) = profile
            .update(&settings, Some((&car, junction)), 1.05)
            .unwrap();
        assert!(next < cap);
        assert!((cap - next) / (0.05 * 3.6) <= COMFORT_DECEL + 1e-9);
    }

    #[test]
    fn a_rematch_further_away_never_lifts_the_cap() {
        let settings = settings();
        let (mut car, mut junction) = approaching();
        car.v_cruise = 80.;
        car.v_ego = 40. / 3.6;
        junction.distance = 25.;
        let mut profile = Profile::default();
        let (mut previous, _) = profile
            .update(&settings, Some((&car, junction)), 1.)
            .unwrap();
        for (tick, distance) in [(1, 45.), (2, 60.), (3, 24.), (4, 45.)] {
            junction.distance = distance;
            let (cap, _) = profile
                .update(
                    &settings,
                    Some((&car, junction)),
                    1. + f64::from(tick) * 0.05,
                )
                .unwrap();
            assert!(
                cap <= previous + 1e-9,
                "{distance} m lifted {previous} to {cap}"
            );
            previous = cap;
        }
    }

    #[test]
    fn gas_override_or_param_off_removes_the_junction_cap() {
        let mut settings = settings();
        let (mut car, mut junction) = approaching();
        junction.distance = 40.;
        let mut profile = Profile::default();
        profile.update(&settings, Some((&car, junction)), 1.);
        assert!(profile
            .update(&settings, Some((&car, junction)), 1.05)
            .is_some());
        car.gas_pressed = true;
        assert_eq!(
            profile.update(&settings, Some((&car, junction)), 1.10),
            None
        );
        car.gas_pressed = false;
        settings.vehicle_route_drive = false;
        let mut serv = super::super::CarrotServ::new(settings);
        let input = super::super::TickInput {
            now: 2.,
            car: Some(CarState {
                speed_bump_distance: 20.,
                ..car
            }),
            selfdrive_alive: true,
            distance_traveled: 0.,
            vision_speed: 250.,
            route_speed: 250.,
            gps: Default::default(),
            nav_instruction: None,
            lane_change_wait: 0,
            path_bend: None,
        };
        let baseline = serv.clone().tick(input.clone());
        let with_match = serv.tick_with_stock_junction(input, Some(junction));
        assert_eq!(baseline.source, "hda_bump");
        assert_eq!(baseline.source, with_match.source);
        assert_eq!(baseline.desired_speed, with_match.desired_speed);
    }

    #[test]
    fn earlier_route_visibility_does_not_move_the_physical_braking_point() {
        for city in [true, false] {
            let mut settings = settings();
            settings.stock_atc_mode = 2;
            settings.stock_atc_turn_speed = 25.;
            settings.stock_atc_turn_end = 2.;
            settings.vehicle_curve_control = true;
            settings.vehicle_ramp_curve_control = true;
            let (mut car, mut j) = approaching();
            car.v_ego = if city { 12. } else { 22. };
            car.v_cruise = 100.;
            car.vehicle_navi_curve_route_active = true;
            car.vehicle_navi_curve_route_state = 1;
            car.vehicle_navi_curve_road_allowed = true;
            car.vehicle_navi_junction_type = 1;
            car.vehicle_navi_junction_side = 2;
            car.vehicle_navi_frw_info = 1;
            j.turn.city = city;
            let mut p = Profile::default();
            let target: f64 = if city { 25. / 3.6 } else { 60. / 3.6 };
            let start =
                (car.v_ego.powi(2) - target.powi(2)) / 2. + target * if city { 2. } else { 3. };
            // Pass the side streets 100 and 200 m along the same approach.
            for traveled in [0., 100., 200.] {
                j.distance = j.turn.max_distance() - traveled;
                assert!(j.distance > start);
                assert!(p
                    .update(&settings, Some((&car, j)), traveled / car.v_ego)
                    .is_none());
            }
            j.distance = start + 0.1;
            assert!(p.update(&settings, Some((&car, j)), 29.9).is_none());
            j.distance = start - 0.1;
            assert_eq!(
                p.update(&settings, Some((&car, j)), 30.).unwrap().1,
                if city { "stock_turn" } else { "stock_ramp" }
            );
            assert!(p.update(&settings, None, 30.05).is_none());
        }
    }
}
