use super::{
    speed::{countdown, current_speed},
    stock_turn::{self, Block, Junction, Matched, Observation},
    turn::turn_mapping,
    CarrotServ, TickInput,
};
use crate::curve::{HOLD_BUDGET_RATIO, HOLD_MIN_LAT};
use serde::Serialize;

#[derive(Clone, Debug, Serialize)]
pub struct Decision {
    pub desired_speed: f64,
    pub source: String,
    pub atc_type: String,
    pub stock_atc_status: &'static str,
    pub stock_atc_turn: Option<(u8, f64)>,
    pub stock_atc_pass: bool,
    pub stock_atc_idle: bool,
    pub route_speed: f64,
    pub vturn_speed: f64,
    pub published_road_limit: f64,
    pub rear_holding: bool,
    pub rear_remaining: f64,
    pub vehicle_display: (bool, i64, bool),
    pub vehicle_available: bool,
    pub vehicle_curve_display: (f64, bool),
    pub vehicle_junction_display: (u8, u8, i32),
    pub safety_rejection: String,
    pub decel_provider: String,
    pub debug_text: String,
    pub position_speed: f64,
}

impl CarrotServ {
    pub fn tick(&mut self, input: TickInput) -> Decision {
        self.tick_with_stock_junction(input, None)
    }

    pub fn tick_with_stock_junction(
        &mut self,
        input: TickInput,
        junction: Option<Junction>,
    ) -> Decision {
        let observed = junction
            .map(|junction| Matched {
                junction,
                turn_block: None,
            })
            .ok_or(Block::NoTurn(0));
        self.tick_with_stock_observation(input, observed)
    }

    pub(crate) fn tick_with_stock_observation(
        &mut self,
        input: TickInput,
        junction: Observation,
    ) -> Decision {
        let car = input.car.as_ref().filter(|_| input.selfdrive_alive);
        let (v_ego, delta) = if let Some(car) = car {
            let delta = if input.distance_traveled.is_finite() && input.distance_traveled >= 0. {
                let moved = input.distance_traveled - self.speed.total_distance;
                self.speed.total_distance = input.distance_traveled;
                moved.max(0.)
            } else {
                0.
            };
            (car.v_ego, delta)
        } else {
            (0., 0.)
        };
        self.gps.bearing = self.update_gps(&input.gps, (v_ego, input.now));
        self.nav.speed_distance = (self.nav.speed_distance - delta).max(-1000.);
        if self.settings.control_mode <= 0
            || (self.nav.speed_type == 22 && self.settings.control_mode < 2)
            || (self.nav.speed_type == 7 && self.settings.control_mode < 3)
        {
            self.disabled_safety = self.safety_identity();
            self.nav.speed_type = -1;
            self.nav.speed_limit = 0.;
            self.nav.speed_distance = 0.;
        }
        self.nav.x_turn_distance -= delta;
        self.nav.x_next_turn_distance -= delta;
        self.nav.active_count = (self.nav.active_count - 1).max(0);
        self.nav.active_sdi_count = (self.nav.active_sdi_count - 1).max(0);
        self.nav.active_kisa_count = (self.nav.active_kisa_count - 1).max(0);
        let route_connected = self.navi_active || self.nav.active_count > 0;
        if route_connected {
            // A Carrot session still owns speed. Waze must
            // send fresh data after it disconnects, not revive an old link.
            self.nav.active_kisa_count = 0;
        }
        let navigation_changed = self.update_external();
        if !self.speed.external_active {
            if let Some(car) = car.filter(|c| c.speed_limit > 0.) {
                self.nav.road_limit = car.speed_limit;
            }
        }
        let road_changed = self.nav.road_limit != self.nav.last_road_limit;
        self.nav.last_road_limit = self.nav.road_limit;
        self.nav.active_carrot = if self.nav.active_kisa_count > 0 {
            2
        } else if self.nav.active_count > 0 {
            if self.nav.active_sdi_count > 0 {
                2
            } else {
                1
            }
        } else {
            0
        };
        let mut limit_speed = 200.;
        if self.settings.road_limit_offset >= 0.
            && self.nav.active_carrot >= 2
            && (!self.has_control || self.road_limit_valid)
            && self.nav.road_limit >= 30.
        {
            let offset = if self.settings.is_metric {
                self.settings.road_limit_offset
            } else {
                self.settings.road_limit_offset * 0.621371192237334
            };
            limit_speed = self.nav.road_limit + offset;
        }
        if self.nav.active_carrot <= 1 {
            self.nav.speed_type = -1;
            self.nav.turn_info = -1;
            self.nav.next_turn_info = -1;
            self.nav.sdi_type = -1;
            self.nav.block_type = -1;
            self.nav.secondary_block_type = -1;
            self.nav.turn_type = -1;
            self.nav.next_turn_type = -1;
            self.nav.road_category = 8;
            self.nav.goal_distance = 0.;
        }
        let mut debug_text = String::new();
        if !self.external_route_active() {
            // c5bbdfd8f: Mapbox has no next-TBT field. Never keep an old
            // external turn, or a Mapbox turn once its instruction is stale.
            self.nav.turn_info = -1;
            self.nav.next_turn_info = -1;
            self.nav.x_turn_distance = 0.;
            self.nav.x_next_turn_distance = 0.;
            self.nav.goal_distance = 0.;
            self.nav.goal_time = 0.;
            self.nav.main_text.clear();
            if let Some(instruction) = &input.nav_instruction {
                self.nav.goal_distance = instruction.distance_remaining.trunc();
                self.nav.goal_time = instruction.time_remaining.trunc();
                if !route_connected
                    && self.nav.active_kisa_count <= 0
                    && instruction.speed_limit > 0.
                {
                    self.nav.road_limit =
                        (instruction.speed_limit * 3.6).round_ties_even().max(30.);
                }
                self.nav.x_turn_distance = instruction.maneuver_distance.trunc();
                self.nav.main_text = instruction.primary_text.clone();
                self.main_text_python_json = None;
                self.nav.turn_info = -1;
                for kind in [
                    12, 16, 1000, 1001, 1002, 1003, 1006, 1007, 13, 19, 102, 105, 112, 115, 101,
                    104, 111, 114, 7, 44, 17, 75, 76, 118, 6, 43, 73, 74, 123, 124, 117, 131, 132,
                    140, 141, 133, 134, 135, 136, 137, 138, 139, 142, 14, 201, 51, 52, 53, 54, 55,
                    153, 154, 249,
                ] {
                    let mapping = turn_mapping(kind, true);
                    if mapping.0 == instruction.kind && mapping.1 == instruction.modifier {
                        self.nav.turn_info = mapping.2;
                        break;
                    }
                }
                let display = if self.settings.is_metric {
                    self.nav.road_limit
                } else {
                    self.nav.road_limit * 0.621371192237334
                };
                debug_text = format!(
                    "{display:.0},{},{} ",
                    instruction.kind, instruction.modifier
                );
            }
        }
        let (rear_speed, rear_remaining) = self.rear_camera(car, delta);
        if self.nav.speed_type < 0
            || (!matches!(self.nav.speed_type, 100 | 101) && self.nav.speed_distance <= 0.)
            || (matches!(self.nav.speed_type, 100 | 101) && self.nav.speed_distance < -250.)
        {
            self.nav.speed_type = -1;
            self.nav.speed_distance = 0.;
            self.nav.speed_limit = 0.;
        }
        if self.nav.turn_info < 0 || self.nav.x_turn_distance < -50. {
            if self.nav.x_turn_distance > 0. {
                self.nav.x_turn_distance = 0.;
            }
            self.nav.turn_info = -1;
            self.nav.x_next_turn_distance = 0.;
            self.nav.next_turn_info = -1;
        }
        let mut sdi_speed = 250.;
        let legacy = self.speed.external_active
            && self.nav.speed_limit > 0.
            && (self.nav.speed_distance > 0. || matches!(self.nav.speed_type, 100 | 101))
            && self.nav.active_carrot > 0
            && (self.nav.speed_type != 22 || self.bump_active(self.nav.speed_distance));
        if legacy {
            let safe_sec = if self.nav.speed_type == 22 {
                self.settings.bump_time
            } else {
                self.settings.control_end
            };
            sdi_speed = 250_f64.min(current_speed(
                self.nav.speed_distance,
                (self.nav.speed_limit, safe_sec),
                self.settings.deceleration,
            ));
            self.nav.active_carrot = if self.nav.speed_type == 22 { 5 } else { 3 };
            if self.nav.speed_type == 4
                || (matches!(self.nav.speed_type, 100 | 101) && self.nav.speed_distance <= 0.)
            {
                sdi_speed = self.nav.speed_limit;
                self.nav.active_carrot = 4;
            }
        }
        let mut vehicle_camera = 250.;
        let mut vehicle_bump = 250.;
        let mut vehicle_curve = 250.;
        let mut vehicle_curve_is_ramp = false;
        let mut school = 250.;
        let mut section = 250.;
        if let Some(car) = car {
            if self.vehicle_camera(car) {
                vehicle_camera = current_speed(
                    car.speed_limit_distance,
                    (
                        car.speed_limit * self.settings.safety_factor,
                        self.settings.vehicle_control_end,
                    ),
                    self.settings.deceleration,
                );
            }
            if self.vehicle_bump(car) {
                vehicle_bump = current_speed(
                    car.speed_bump_distance,
                    (self.settings.bump_speed, self.settings.bump_time),
                    self.settings.deceleration,
                );
                self.nav.active_carrot = 5;
            }
            vehicle_curve_is_ramp = car.vehicle_navi_curve_is_ramp;
            // With stock route drive, only the lane- and map-verified
            // profile may brake for a ramp. Keep ordinary curves independent.
            if !vehicle_curve_is_ramp || !self.settings.vehicle_route_drive {
                vehicle_curve = self.vehicle_curve_speed(car);
            }
            if vehicle_curve < 250. {
                self.nav.active_carrot = 6;
            }
            if self.vehicle_school(car) {
                school = 30.;
                self.nav.active_carrot = 6;
            }
            if self.vehicle_section(car) {
                section = car.vehicle_navi_speed * self.settings.safety_factor;
                self.nav.active_carrot = 4;
            }
        }
        self.speed.tick_now = input.now;
        let mut atc = self.auto_turn((self.nav.turn_info, self.nav.x_turn_distance), car, true);
        let mut next_atc = self.auto_turn(
            (self.nav.next_turn_info, self.nav.x_next_turn_distance),
            car,
            false,
        );
        self.note_turn(&atc.kind, input.now);
        let curve_floor = self.curve_floor(input.now);
        if !matches!(self.settings.auto_turn_control, 2 | 3) {
            atc.desired = 250.;
            next_atc.desired = 250.;
        }
        if !matches!(self.settings.auto_turn_control, 1 | 2) {
            atc.kind = "none".into();
        }
        let ahead = self.nav.merge_ahead.take();
        let car_current = car.is_some_and(|c| c.can_valid && !c.can_timeout);
        let merge = if self.settings.atc_merge
            && matches!(self.settings.auto_turn_control, 1 | 2)
            && car_current
            && !self.off_route
        {
            self.merge.update(ahead, input.distance_traveled)
        } else {
            self.merge = Default::default();
            None
        };
        if let Some(kind) = merge.filter(|_| super::merge::yields_to_merge(&atc.kind)) {
            atc.kind = kind.into();
        }
        let gap = self.gap.update(&super::gap::GapInput {
            enabled: self.settings.atc_gap_seek && car_current && !self.off_route,
            now: input.now,
            kind: &atc.kind,
            car,
            waiting: input.lane_change_wait,
            turn_distance: self.nav.x_turn_distance,
            ego_kph: car.map_or(0., cluster_kph),
        });
        let rear_holding = rear_speed < 250. && rear_speed <= sdi_speed;
        sdi_speed = sdi_speed.min(rear_speed);
        if rear_holding {
            self.nav.active_carrot = 3;
        }
        let sdi_source = if rear_holding {
            "cam"
        } else {
            match self.nav.speed_type {
                22 => "bump",
                4 => "section",
                100 => "police",
                101 => "waze",
                _ => "cam",
            }
        };
        let mode = self.settings.turn_speed_mode;
        let vision_cap = if matches!(mode, 1 | 2) {
            input.vision_speed.abs().max(curve_floor)
        } else {
            f64::INFINITY
        };
        let route_speed = (input.route_speed * self.settings.map_turn_factor).max(curve_floor);
        let use_route =
            (mode == 2 && self.nav.x_turn_distance.abs() < 500.) || matches!(mode, 3 | 4);
        let route_cap = if use_route {
            route_speed
        } else {
            f64::INFINITY
        };
        let junction = if self.external_route_active()
            || input.nav_instruction.as_ref().is_some_and(|instruction| {
                instruction.distance_remaining != 0.
                    || instruction.maneuver_distance != 0.
                    || instruction.time_remaining != 0.
                    || !matches!(instruction.kind.as_str(), "" | "invalid")
                    || !instruction.modifier.is_empty()
                    || !instruction.primary_text.is_empty()
            }) {
            Err(Block::External)
        } else {
            junction
        };
        let junction = self.stock_turn.observe(
            &self.settings,
            car,
            junction,
            input.now,
            input.distance_traveled,
        );
        // Project a stock turn only on this decision. It must never become
        // external guidance, start lane preparation, or feed auto_turn's
        // independent speed/curve-floor path in turn-only mode.
        let stock_atc_turn = stock_turn::turn(self.settings.stock_atc_mode, junction);
        if let Some((side, _)) = stock_atc_turn {
            atc.kind = if side == 1 { "turn left" } else { "turn right" }.into();
        }
        let stock_cap = self
            .stock_turn
            .update(
                &self.settings,
                car.zip(junction.ok().map(|m| m.junction)),
                input.now,
            )
            .unwrap_or((f64::INFINITY, "none"));
        let mut candidates = [
            (atc.desired, "atc"),
            (next_atc.desired, "atc2"),
            (sdi_speed, sdi_source),
            (vehicle_camera, "hda"),
            (vehicle_bump, "hda_bump"),
            (
                vehicle_curve,
                if vehicle_curve_is_ramp {
                    "hda_ramp"
                } else {
                    "hda_curve"
                },
            ),
            (school, "school"),
            (section, "hda_section"),
            (limit_speed, "road"),
            (gap, "gap"),
            (vision_cap, "vturn"),
            (route_cap, "route"),
            stock_cap,
        ];
        if let Some(car) = car {
            if self.corner_exit(car.steering_angle_deg) {
                release_curve_limits(&mut candidates, cluster_kph(car));
            } else if vision_hold(input.path_bend, car.v_ego, self.settings.curve_factor) {
                hold_vision_limit(&mut candidates, cluster_kph(car));
            }
        } else {
            self.corner_peak = 0.;
        }
        let (desired, source) = candidates
            .iter()
            .copied()
            .filter(|(speed, _)| speed.is_finite())
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .unwrap_or((250., "none"));
        let (desired_speed, source) = if let Some(car) = car {
            self.navigation_overrides(car, (desired, source), road_changed, input.now, &candidates)
        } else {
            (desired, source.into())
        };
        if car.is_some() {
            debug_text.push_str(&format!("route={route_speed:.1}"));
        }
        let (left_speed, speed_distance, speed_rearmed, left_turn, turn_distance, turn_rearmed) =
            if self.settings.countdown_mode > 0 {
                let (speed, sd, sr) = countdown(
                    self.countdown_distance(car),
                    (
                        self.speed.speed_countdown_distance,
                        self.speed.left_speed_seconds,
                    ),
                    v_ego,
                );
                let (turn, td, tr) = countdown(
                    self.nav.x_turn_distance,
                    (
                        self.speed.turn_countdown_distance,
                        self.speed.left_turn_seconds,
                    ),
                    v_ego,
                );
                (speed, sd, sr, turn, td, tr)
            } else {
                (100, 0., false, 100, 0., false)
            };
        self.speed.speed_countdown_distance = speed_distance;
        self.speed.turn_countdown_distance = turn_distance;
        self.speed.left_speed_seconds = left_speed;
        self.speed.left_turn_seconds = left_turn;
        self.countdown_alert(
            if navigation_changed || speed_rearmed || turn_rearmed {
                100
            } else {
                left_speed.min(left_turn)
            },
            &source,
            v_ego * 3.6,
        );
        self.update_command();
        let selection = self.projected.as_ref().map(|p| &p.selection);
        let owner = selection.and_then(|s| s.snapshot.as_ref());
        let road_limit = if owner.is_some_and(|s| s.source == crate::sources::Source::NaverV1)
            && !self.road_limit_valid
        {
            0.
        } else {
            self.nav.road_limit
        };
        let safety_rejection = selection
            .and_then(|s| {
                crate::sources::safety::navigation_safety(
                    s,
                    crate::sources::safety::SafetyPolicy {
                        mode: self.settings.control_mode,
                        safety_factor: self.settings.safety_factor,
                        bump_speed_kph: self.settings.bump_speed,
                    },
                )
                .1
            })
            .unwrap_or(if owner.is_some() && !self.external_safety() {
                "passed"
            } else {
                ""
            })
            .into();
        let provider = if matches!(
            source.as_str(),
            "hda" | "hda_bump" | "hda_section" | "hda_curve" | "hda_ramp" | "school"
        ) {
            "hda"
        } else if owner.is_some()
            && matches!(
                source.as_str(),
                "cam" | "bump" | "section" | "navi" | "atc" | "atc2" | "route"
            )
        {
            owner.map_or("none", |s| s.source.name())
        } else if matches!(source.as_str(), "stock_turn" | "stock_ramp") {
            "stock_mapbox"
        } else if source == "vturn" {
            "vision"
        } else {
            "none"
        };
        Decision {
            desired_speed,
            stock_atc_status: stock_turn::status(
                &self.settings,
                junction,
                car,
                stock_cap.1 == "stock_turn",
                &source,
            ),
            stock_atc_turn,
            stock_atc_pass: self.stock_turn.passed_after_turn,
            stock_atc_idle: self.stock_turn.pass_epoch.is_some()
                && !self.stock_turn.passed_after_turn,
            source,
            atc_type: atc.kind,
            route_speed,
            vturn_speed: input.vision_speed,
            published_road_limit: road_limit,
            rear_holding,
            rear_remaining,
            vehicle_display: self.vehicle_display(car),
            vehicle_available: car.is_some_and(|c| c.vehicle_navi_available),
            vehicle_curve_display: self.vehicle_curve_display(car),
            vehicle_junction_display: self.vehicle_junction_display(car),
            safety_rejection,
            decel_provider: provider.into(),
            debug_text,
            position_speed: v_ego * 3.6,
        }
    }
}

/// A wheel angle (deg) at and above which a corner counts, the share of its
/// peak below which the wheel is unwinding toward the exit, and the angle
/// below which the car is straight again.
const CORNER_PEAK_MIN_DEG: f64 = 45.;
const CORNER_UNWIND: f64 = 0.8;
const CORNER_STRAIGHT_DEG: f64 = 15.;

/// The ego speed in the speed targets' units (cluster km/h), as actor_tick
/// gives the vision curve speed.
pub(super) fn cluster_kph(car: &super::types::CarState) -> f64 {
    let ratio = if car.v_clu_ratio > 0.5 && car.v_clu_ratio <= 1.2 {
        car.v_clu_ratio
    } else {
        1.
    };
    car.v_ego * 3.6 / ratio
}

/// Past a corner's apex the curve limits (vision curve, route curve, ATC turn)
/// no longer ask for less than the current speed: they still cap the
/// acceleration as they rise, but the car stops slowing. They read the curve
/// still ahead, so the car kept braking after the apex and was slowest at the
/// exit, two seconds after the wheel began to unwind (00000cf5 segment 190:
/// 37 km/h at the turn point, 22 km/h at the exit, 11 s of braking).
fn release_curve_limits(candidates: &mut [(f64, &str)], ego_kph: f64) {
    for (value, name) in candidates.iter_mut() {
        if matches!(
            *name,
            "vturn" | "route" | "atc" | "atc2" | "stock_turn" | "stock_ramp"
        ) && ego_kph.is_finite()
        {
            *value = value.max(ego_kph);
        }
    }
}

/// Inside a curve the vision limit stops asking for less than the current
/// speed while the sharpest point of the model path within about 3 s stays
/// under HOLD_BUDGET_RATIO of the vision curve's lateral budget, and never
/// above HOLD_MAX_LAT. The car reaches a curve above the vision curve speed
/// (the model sharpens the curve as it closes in and the planner follows the
/// falling target late), so in 25 vision-limited curves of the 12-17..12-19
/// logs 85 % of the slowing came after entry, hardest at or after the apex,
/// where the path at the current speed asked a median 1.39 times the budget.
/// This hold removes 44 % of that in-curve braking; a curve still sharper
/// than the bound ahead keeps braking. The route, ATC and stock navigation
/// limits are left alone.
pub(super) fn vision_hold(bend: Option<(f64, f64)>, v_ego: f64, factor: f64) -> bool {
    let Some((now, ahead)) = bend.filter(|(n, a)| n.is_finite() && a.is_finite()) else {
        return false;
    };
    if !v_ego.is_finite() || v_ego <= 0. || !factor.is_finite() || factor <= 0. {
        return false;
    }
    let speed_squared = v_ego * v_ego;
    if now.abs() * speed_squared < HOLD_MIN_LAT {
        return false;
    }
    let budget = crate::curve::LATERAL_BUDGET / factor.clamp(0.5, 3.);
    now.abs().max(ahead.abs()) * speed_squared <= (budget * HOLD_BUDGET_RATIO).min(HOLD_MAX_LAT)
}

fn hold_vision_limit(candidates: &mut [(f64, &str)], ego_kph: f64) {
    for (value, name) in candidates.iter_mut() {
        if *name == "vturn" && ego_kph.is_finite() {
            *value = value.max(ego_kph);
        }
    }
}

const HOLD_MAX_LAT: f64 = 2.5;

impl CarrotServ {
    /// Unwinding from a corner's peak: the wheel came back below CORNER_UNWIND
    /// of a peak of at least CORNER_PEAK_MIN_DEG. Winding again past that share
    /// (a tightening corner) or straightening resets it.
    pub(super) fn corner_exit(&mut self, angle_deg: f64) -> bool {
        let angle = angle_deg.abs();
        if !angle.is_finite() || angle < CORNER_STRAIGHT_DEG {
            self.corner_peak = 0.;
            return false;
        }
        self.corner_peak = self.corner_peak.max(angle);
        self.corner_peak >= CORNER_PEAK_MIN_DEG && angle < self.corner_peak * CORNER_UNWIND
    }
}

#[cfg(test)]
mod camera_tests {
    use super::{current_speed, CarrotServ, TickInput};
    use crate::serv::{settings::Settings, CarState};

    #[test]
    fn camera_time_follows_the_active_hazard_during_release_and_reacquisition() {
        let root = tempfile::tempdir().unwrap();
        let params = openpilot_params::Params::open(root.path(), "d").unwrap();
        for (key, value) in [
            ("AutoCurveSpeedLowerLimit", "30"),
            ("AutoNaviSpeedCtrlMode", "2"),
            ("VehicleSpeedCameraControlMode", "1"),
            ("AutoNaviSpeedSafetyFactor", "100"),
            ("AutoNaviSpeedDecelRate", "135"),
            ("AutoRoadSpeedLimitOffset", "-1"),
            ("AutoNaviSpeedCtrlEnd", "3"),
            ("VehicleNaviSpeedCtrlEnd", "12"),
        ] {
            params.put(key, value.as_bytes()).unwrap();
        }
        let mut s = CarrotServ::new(Settings::read(&params).unwrap());
        let mut input = TickInput {
            now: 1.,
            car: Some(CarState {
                speed_limit: 60.,
                speed_limit_distance: 180.,
                ..CarState::default()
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
        s.nav.active_count = 80;
        s.nav.active_sdi_count = 80;
        let stock = s.tick(input.clone());
        assert_eq!((stock.source.as_str(), stock.desired_speed), ("hda", 60.));
        // The external camera takes priority even when its speed is higher.
        s.nav.speed_type = 1;
        s.nav.speed_limit = 60.;
        s.nav.speed_distance = 180.;
        let external = s.tick(input.clone());
        assert_eq!(external.source, "cam");
        assert_eq!(external.desired_speed, current_speed(180., (60., 3.), 1.35));

        input.distance_traveled = 180.;
        let stock = s.tick(input.clone());
        assert!(s.speed.external_active);
        assert_eq!((stock.source.as_str(), stock.desired_speed), ("hda", 60.));
        input.car.as_mut().unwrap().speed_limit_distance = 0.;
        assert_eq!(s.tick(input.clone()).source, "road");
        input.car.as_mut().unwrap().speed_limit_distance = 180.;
        s.settings.vehicle_control_end = 6.;
        let next_stock = s.tick(input.clone());
        assert_eq!(next_stock.source, "hda");
        assert_eq!(
            next_stock.desired_speed,
            current_speed(180., (60., 6.), 1.35)
        );
        s.nav.speed_type = 1;
        s.nav.speed_limit = 60.;
        s.nav.speed_distance = 180.;
        let next_external = s.tick(input);
        assert_eq!(next_external.source, "cam");
        assert_eq!(next_external.desired_speed, external.desired_speed);
    }

    /// A gas tap over a bump leaves the camera, section and curve behind it.
    #[test]
    fn a_gas_tap_over_a_bump_leaves_the_slowdowns_behind_it() {
        let root = tempfile::tempdir().unwrap();
        let params = openpilot_params::Params::open(root.path(), "d").unwrap();
        for (key, value) in [
            ("AutoNaviSpeedCtrlMode", "2"),
            ("VehicleNaviCanControl", "2"),
            ("VehicleSpeedCameraControlMode", "1"),
            ("AutoNaviSpeedSafetyFactor", "100"),
            ("AutoNaviSpeedDecelRate", "135"),
            ("AutoCurveSpeedLowerLimit", "30"),
            ("AutoNaviSpeedBumpSpeed", "30"),
            ("AutoNaviSpeedBumpTime", "1"),
            ("AutoRoadSpeedLimitOffset", "-1"),
            ("VehicleNaviSpeedCtrlEnd", "6"),
            ("TurnSpeedControlMode", "1"),
        ] {
            params.put(key, value.as_bytes()).unwrap();
        }
        let settings = Settings::read(&params).unwrap();
        for other in ["hda", "hda_section", "vturn"] {
            let mut s = CarrotServ::new(settings.clone());
            let mut input = TickInput {
                now: 1.,
                car: Some(CarState {
                    can_valid: true,
                    v_ego: 23.,
                    v_cruise: 100.,
                    speed_bump_distance: 5.,
                    ..CarState::default()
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
            let detect = |input: &mut TickInput, on: bool| {
                let car = input.car.as_mut().unwrap();
                match other {
                    "hda" => {
                        car.speed_limit = 50.;
                        car.speed_limit_distance = if on { 10. } else { 0. };
                    }
                    "hda_section" => {
                        car.vehicle_navi_section_active = on;
                        car.vehicle_navi_speed = 50.;
                    }
                    _ => input.vision_speed = if on { 50. } else { 250. },
                }
            };
            let mut tick = |input: &TickInput| {
                let d = s.tick(input.clone());
                (d.desired_speed.round(), d.source)
            };
            detect(&mut input, true);
            assert_eq!(tick(&input), (30., "hda_bump".into()), "{other}");
            input.car.as_mut().unwrap().gas_pressed = true;
            assert_eq!(tick(&input), (83., "gas".into()), "{other}");
            input.car.as_mut().unwrap().gas_pressed = false;
            assert_eq!(tick(&input), (50., other.into()));
            // Released, then detected again, still before the bump.
            detect(&mut input, false);
            assert_eq!(tick(&input), (83., "gas".into()), "{other}");
            detect(&mut input, true);
            assert_eq!(tick(&input), (50., other.into()));
            // Past the bump the other one stays, and the floor is gone.
            input.car.as_mut().unwrap().speed_bump_distance = 0.;
            assert_eq!(tick(&input), (50., other.into()));
            detect(&mut input, false);
            assert_ne!(tick(&input).1, "gas", "{other}");
        }
    }
}

#[cfg(test)]
mod corner_exit_tests {
    use super::{hold_vision_limit, release_curve_limits, vision_hold, TickInput};
    use crate::serv::{settings::Settings, CarState, CarrotServ};

    fn serv() -> CarrotServ {
        let settings: Settings = serde_json::from_value(serde_json::json!({"bump_speed":0.,"bump_time":0.,"bump_end_distance":0.,"control_end":0.,"rear_hold_distance":0.,"control_mode":0,"vehicle_can_control":0,"school_control":false,"camera_control_mode":0,"safety_factor":0.,"deceleration":0.,"countdown_mode":0,"turn_speed_mode":0,"map_turn_factor":0.,"auto_turn_speed":0.,"auto_turn_map_change":0,"auto_turn_control":0,"auto_turn_end":0.,"curve_lower_limit":0.,"is_metric":true,"road_limit_offset":0.,"curve_factor":0.,"language":"en"})).unwrap();
        CarrotServ::new(settings)
    }

    #[test]
    fn the_exit_begins_once_the_wheel_unwinds_from_the_apex() {
        let mut s = serv();
        // segment 190: -23, -68, -113, -137, -138 (apex), -95, -16
        let exits: Vec<bool> = [-23., -68., -113., -137., -138., -95., -16., -3.]
            .iter()
            .map(|a| s.corner_exit(*a))
            .collect();
        assert_eq!(
            exits,
            [false, false, false, false, false, true, true, false]
        );
    }

    #[test]
    fn a_tightening_corner_or_a_small_bend_is_not_an_exit() {
        let mut s = serv();
        assert!(
            !s.corner_exit(40.) && !s.corner_exit(35.),
            "never past 45 deg"
        );
        let mut t = serv();
        for a in [60., 100., 75.] {
            t.corner_exit(a);
        }
        assert!(t.corner_exit(75.), "unwinding: 75 < 80");
        assert!(!t.corner_exit(110.), "tightening again");
    }

    #[test]
    fn only_curve_limits_are_raised_to_the_current_speed() {
        let mut c = vec![
            (23., "vturn"),
            (25., "route"),
            (20., "atc"),
            (30., "cam"),
            (50., "road"),
        ];
        release_curve_limits(&mut c, 27.);
        assert_eq!(
            c,
            [
                (27., "vturn"),
                (27., "route"),
                (27., "atc"),
                (30., "cam"),
                (50., "road")
            ]
        );
    }

    #[test]
    fn inside_a_curve_the_vision_limit_holds_the_speed_up_to_the_lateral_bound() {
        let v = 70. / 3.6;
        // Factor 1.0: budget 1.9, bound min(2.66, 2.5) = 2.5 m/s2.
        let k = |a: f64| a / (v * v);
        assert!(vision_hold(Some((k(1.6), k(2.2))), v, 1.0));
        assert!(
            !vision_hold(Some((k(1.6), k(2.6))), v, 1.0),
            "sharper ahead"
        );
        assert!(
            !vision_hold(Some((k(0.8), k(2.0))), v, 1.0),
            "not in the curve yet"
        );
        // Factor 1.25: budget 1.52, bound 2.13 m/s2.
        assert!(!vision_hold(Some((k(1.6), k(2.2))), v, 1.25));
        assert!(
            vision_hold(Some((k(-1.6), k(2.0))), v, 1.25),
            "either direction"
        );
        assert!(!vision_hold(None, v, 1.0));
        assert!(
            !vision_hold(Some((k(1.6), k(1.6))), v, 0.),
            "no factor read"
        );
        for bad in [f64::NAN, f64::INFINITY] {
            assert!(!vision_hold(Some((bad, k(1.6))), v, 1.0));
            assert!(!vision_hold(Some((k(1.6), bad)), v, 1.0));
            assert!(!vision_hold(Some((k(1.6), k(1.6))), bad, 1.0));
        }
        let mut c = [
            (55., "vturn"),
            (50., "route"),
            (40., "atc"),
            (60., "cam"),
            (45., "stock_turn"),
            (48., "stock_ramp"),
            (52., "hda_curve"),
            (53., "hda_ramp"),
        ];
        let mut expected = c;
        expected[0].0 = 66.;
        hold_vision_limit(&mut c, 66.);
        assert_eq!(c, expected, "every other limit is left alone");
        hold_vision_limit(&mut c, f64::NAN);
        assert_eq!(c, expected);
        hold_vision_limit(&mut c, 60.);
        assert_eq!(c, expected, "never lowers the limit");
    }

    #[test]
    fn a_tick_holds_only_the_vision_curve_and_still_obeys_lower_limits() {
        let v = 70. / 3.6;
        let k = |a: f64| a / (v * v);
        let mut s = serv();
        s.settings.turn_speed_mode = 1;
        s.settings.curve_factor = 1.;
        s.settings.map_turn_factor = 1.;
        s.settings.road_limit_offset = -1.;
        let mut input = TickInput {
            now: 1.,
            car: Some(CarState {
                can_valid: true,
                v_ego: v,
                v_cruise: 100.,
                steering_angle_deg: 20.,
                ..CarState::default()
            }),
            selfdrive_alive: true,
            distance_traveled: 0.,
            vision_speed: 55.,
            route_speed: 250.,
            gps: Default::default(),
            nav_instruction: None,
            lane_change_wait: 0,
            path_bend: None,
        };
        let limit = |input: &TickInput| {
            let d = s.clone().tick(input.clone());
            (d.source, (d.desired_speed * 1000.).round() / 1000.)
        };
        // No usable model, or the curve is still ahead: approach as before.
        assert_eq!(limit(&input), ("vturn".into(), 55.));
        input.path_bend = Some((k(0.5), k(2.0)));
        assert_eq!(limit(&input), ("vturn".into(), 55.));
        // In the curve, within the bound: hold, but publish the raw speed.
        input.path_bend = Some((k(1.6), k(2.2)));
        assert_eq!(limit(&input), ("vturn".into(), 70.));
        assert_eq!(s.clone().tick(input.clone()).vturn_speed, 55.);
        // Tightening: brake again.
        input.path_bend = Some((k(1.6), k(2.6)));
        assert_eq!(limit(&input), ("vturn".into(), 55.));
        // A lower route limit still wins while the vision limit is held.
        input.path_bend = Some((k(1.6), k(2.2)));
        input.route_speed = 40.;
        let mut route = s.clone();
        route.settings.turn_speed_mode = 2;
        let d = route.tick(input);
        assert_eq!((d.source.as_str(), d.desired_speed), ("route", 40.));
    }
}
