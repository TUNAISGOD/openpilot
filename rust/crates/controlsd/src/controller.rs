use crate::{
    centering::{Centering, Sample},
    centering_strength::{Observation, Strength},
    config::Config,
    inputs::{Inputs, Pose},
    interface::ControlInterface,
    jetlink_handoff::{Handoff, SteeringSample},
    lateral::{Lateral, Log},
    longitudinal::Longitudinal,
    parallax_centering::LaneAssist,
    parallax_steering::Steering,
    parameters::Parameters,
    suspend::Suspend,
    Error,
};
use openpilot_cereal::log_capnp::jetlink_frame_status::{Grid8Profile, Source};
use openpilot_control_policy::{
    drive::{self, Plan},
    math::{interp, maximum, smooth},
    pid::{Gain, Gains, Multiplicative, Pid, Step},
    vehicle::VehicleModel,
};
use openpilot_messaging::lead_entry::{LeadEntryPreview, CRAWL_LIMIT};

/// The laneless smoothing of the model's curvature in controlsd (carrot c4-v1).
/// lagd measures the lateral delay from the curvature before this filter
/// (`desiredCurvatureTarget`), so `liveDelay` includes it; places that need
/// the actuator alone subtract it. Same value as
/// `openpilot_torqued::CONTROLS_LATERAL_SMOOTH_S`.
pub const LANELESS_SMOOTH_S: f64 = drive::LANELESS_CURVATURE_SMOOTH_TAU;

/// The model's left/right turn and lane change probabilities (desire indices 1..=4).
fn keeping_lane(desire: &[f64]) -> bool {
    desire.get(1..5).is_some_and(|moves| {
        moves.iter().all(|p| (0.0..=1.0).contains(p)) && moves.iter().sum::<f64>() < 0.2
    })
}

fn atc_idle(atc: &str) -> bool {
    matches!(atc, "" | "none" | "straight") || atc.ends_with(" prepare")
}

/// Neither the driver, navigation nor the model asks for a turn or a lane change, so
/// `turnoff.rs` may hold the car to its lane.
fn no_left_asked(input: &Inputs) -> bool {
    let (car, model) = (&input.car, &input.model);
    let atc = input.carrot.turn_type.as_str();
    // A torque that is not a number counts as a hand to the left.
    #[allow(clippy::neg_cmp_op_on_partial_ord)]
    let hand_to_left = car.steering_pressed && !(car.steer_torque <= 0.);
    !model.lane_change
        && !model.desire_requested
        && keeping_lane(&model.desire)
        && !hand_to_left
        && !car.blinker
        && atc_idle(atc)
        // A left turn being prepared, and a NOO model that steers by the map's route.
        && !atc.contains("left")
        && !atc.starts_with("uturn")
        && model.noo.is_none()
        && model.noo_map.is_none()
}

/// Switching the signal assist off ends a hold at once.
fn turnoff_allowed(input: &Inputs, signal_assist: i32) -> bool {
    matches!(signal_assist, 1 | 2) && no_left_asked(input)
}

/// The camera sees a green. Without the signal assist its colour is not used.
fn turnoff_green(input: &Inputs, signal_assist: i32) -> bool {
    matches!(signal_assist, 1 | 2) && input.longitudinal.signal_color & 2 != 0
}

// The rate limiter and smoothing must use the same starting point.
fn curvature_seed(previous: f64, measured: f64, starting: bool) -> f64 {
    if starting || !previous.is_finite() {
        measured
    } else {
        previous
    }
}

fn current_model(input: &Inputs) -> bool {
    let model = &input.model;
    input.model_checks && !model.jetlink_latched && model.desired_curvature.is_finite()
}

// Both the indicator and the optional steering boost consume the cached
// model. An external adapter may own the lamp on a valid maneuver.
fn directed_lane_change(input: &Inputs) -> bool {
    let model = &input.model;
    input.selfdrive.current
        && current_model(input)
        && input.car.can_valid
        && !input.car.can_timeout
        && input.car.driving_gear
        && !input.vehicle_fault
        && model.lane_change
        && model.lane_left != model.lane_right
        && (model.assistant_route != "native" || !model.assistant_id.is_empty())
}

fn boost_starting(input: &Inputs) -> bool {
    input.model.lane_change_starting && !input.car.steering_pressed && directed_lane_change(input)
}

fn lane_signals(input: &Inputs, lateral: bool, reboot: bool) -> (bool, bool, &str) {
    let model = &input.model;
    let off = (false, false, "");
    if reboot || !directed_lane_change(input) {
        return off;
    }
    let id = match model.assistant_route.as_str() {
        "" | "ordinary" => "",
        "native" if lateral => model.assistant_id.as_str(),
        _ => return off,
    };
    (model.lane_left, model.lane_right, id)
}

// liveDelay includes laneless smoothing. The lane path has its own time
// constant. The nominal actuator delay already excludes that filter.
fn lane_timing(smooth: f64, setting: f64, live: f64, nominal: f64, meb: bool) -> (f64, f64) {
    let tau = if smooth.is_finite() && smooth > 0. {
        smooth * 0.01
    } else {
        0.
    };
    let delay = if setting.is_finite() && setting > 0. {
        setting * 0.01
    } else if !live.is_finite() || live < 0. {
        if nominal.is_finite() {
            maximum(nominal, 0.)
        } else {
            0.
        }
    } else if meb {
        live
    } else {
        maximum(live - LANELESS_SMOOTH_S, 0.)
    };
    (delay, tau)
}

pub struct Command {
    pub enabled: bool,
    pub lateral: bool,
    pub longitudinal: bool,
    pub parallax_active: bool,
    pub left: bool,
    pub right: bool,
    /// `carControl.assistantLaneSignalId` for a native voice indicator.
    pub assistant_id: String,
    pub accel: f32,
    pub target: f32,
    pub jerk: f32,
    pub curvature: f32,
    pub torque: f32,
    pub angle: f32,
    pub log: Log,
    pub errors: Vec<String>,
}
pub struct Controls {
    pub config: Config,
    pub interface: ControlInterface,
    pub vm: VehicleModel,
    pub longitudinal: Longitudinal,
    pub lateral: Lateral,
    pub suspend: Suspend,
    pub meb: Option<Pid>,
    pub curvature: f64,
    pub desired: f64,
    /// The curvature aimed at before controlsd's own smoothing
    /// (`controlsState.desiredCurvatureTarget`, lagd's input).
    pub target: f64,
    pub safety_limited: bool,
    pub lateral_startup: openpilot_control_policy::lateral_readiness::Gate,
    pub lateral_started: bool,
    handoff: Handoff,
    parallax_centering: LaneAssist,
    /// When an admitted PX request steers (see `parallax_steering.rs`).
    parallax_steering: Steering,
    lead_entry: LeadEntryPreview,
    pub lane_lines: bool,
    /// carrot PR580 `lat_err_frames`: angle error above 3 deg in a row.
    pub lat_err_frames: u32,
    /// LanelessCentering's state (see `centering.rs`).
    pub centering: Centering,
    /// LanelessCenteringAuto: the strength learnt on this car (see
    /// `centering_strength.rs`), and (observed, new) for runtime.rs to store.
    pub centering_strength: Strength,
    pub centering_learnt: Option<(i32, i32)>,
    /// JetlinkLaneChangeBoost's state (see `lane_change_boost.rs`).
    pub lane_change_boost: crate::lane_change_boost::LaneChangeBoost,
    /// PocketLaneHold's state (see `pocket_hold.rs`).
    pub pocket_hold: crate::pocket_hold::PocketHold,
    /// Not after a car that turns off to the left (see `turnoff.rs`).
    pub turnoff: crate::turnoff::TurnoffHold,
    pub turn_speed: i32,
    pub calibration: [f64; 3],
    pub pose: Option<Pose>,
    pub physical_hold: crate::physical_hold::HoldReader,
}
impl Controls {
    pub(crate) fn handoff_blocked(&self) -> bool {
        self.handoff.blocked()
    }

    pub fn new(
        config: Config,
        interface: ControlInterface,
        params: &mut impl Parameters,
    ) -> Result<Self, Error> {
        let mut meb = config.meb().then(|| {
            Pid::new(
                Gains {
                    p: Gain {
                        x: vec![10., 40.],
                        y: vec![0., 1.45],
                    },
                    i: Gain {
                        x: vec![10., 40.],
                        y: vec![0., 0.12],
                    },
                    d: Gain::constant(0.),
                    f: 1.,
                },
                [-0.2, 0.2],
            )
        });
        if let Some(pid) = &mut meb {
            pid.multiplicative = Some(Multiplicative {
                previous_override: false,
                factor: 1.,
                min_command: 1e-10,
                reduction_time: 1.,
            });
        }
        let turn_speed = params.integer("AutoTurnControlSpeedTurn")?;
        let longitudinal = Longitudinal::new(&config, params)?;
        let lateral = Lateral::new(&config, &interface, params)?;
        let vm = VehicleModel::new(config.physical.clone());
        let physical_hold = crate::physical_hold::HoldReader::new(&config);
        Ok(Self {
            config,
            interface,
            vm,
            longitudinal,
            lateral,
            suspend: Suspend::default(),
            meb,
            curvature: 0.,
            desired: 0.,
            target: 0.,
            safety_limited: false,
            lateral_startup: Default::default(),
            lateral_started: false,
            handoff: Handoff::default(),
            parallax_centering: LaneAssist::default(),
            parallax_steering: Steering::default(),
            lead_entry: LeadEntryPreview::new(true),
            lane_lines: false,
            lat_err_frames: 0,
            centering: Centering::default(),
            centering_strength: Strength::default(),
            centering_learnt: None,
            lane_change_boost: crate::lane_change_boost::LaneChangeBoost::default(),
            pocket_hold: crate::pocket_hold::PocketHold::default(),
            turnoff: crate::turnoff::TurnoffHold::default(),
            turn_speed,
            calibration: [0.; 3],
            pose: None,
            physical_hold,
        })
    }
    pub fn control(
        &mut self,
        input: &Inputs,
        params: &mut impl Parameters,
    ) -> Result<Command, Error> {
        self.update_pose(input);
        let cs = &input.car;
        let startup = input.startup_inputs();
        let lane = startup.lane;
        let lateral_ready = self.lateral_startup.update(startup);
        let live = if lateral_ready {
            input.live
        } else {
            input.live.for_inactive(
                input.startup.services.live,
                self.config.physical.steer_ratio,
            )
        };
        let ratio = drive::steer_ratio(
            live.ratio,
            params.float("SteerRatioRate")?,
            params.float("CustomSR")?,
        );
        self.vm.update_geometry(input.center_to_front_ratio);
        self.vm.update(maximum(live.stiffness, 0.1), ratio);
        let angle = (cs.steer_angle - live.offset).to_radians();
        self.curvature = -self.vm.curvature(angle, cs.speed, live.roll)?;
        if self.config.angle
            && matches!(self.config.tuning, crate::config::Tuning::Torque(_))
            && input.torque_checks
            && input.torque.use_params
        {
            return Err(Error::Contract(
                "angle controller cannot update torque tuning",
            ));
        }
        self.lateral.live(input);
        let jetlink_lost = input.model.jetlink_latched
            || (input.model.source == Some(Source::Jetlink) && !input.model_checks);
        let always = cs.driving_gear && params.boolean("AlwaysLateral")? && !jetlink_lost;
        let below = cs.speed.abs() <= maximum(self.config.min_steer_speed, 0.3);
        let standstill = self.config.brand == "tesla" && self.config.standstill_steering;
        let lateral = input.selfdrive.current
            && (input.selfdrive.active || always)
            && cs.lat_enabled
            && !cs.fault_temporary
            && !cs.fault_permanent
            && ((cs.standstill && standstill) || (!cs.standstill && !below));
        // AlwaysLateral must also stop while manager drains workers for an impact reboot.
        let impact_reboot = params.boolean("ImpactDashcamReboot")?;
        let lateral = self.suspend.update(cs, lateral, params)?
            && lateral_ready
            && !input.vehicle_fault
            && !impact_reboot;
        let meb = self.config.meb();
        let model_current = current_model(input);
        let service = input.startup.services.lane;
        let lane_ready = lane.use_lane_lines && model_current && lane.ready(service);
        let requested = lane.use_lane_lines
            && input.carrot.turn_speed.abs() > f64::from(params.integer("UseLaneLineCurveSpeed")?);
        let was_continuing = self.handoff.continuing();
        let rearm_allowed =
            lateral_ready && cs.lat_enabled && !self.suspend.active && !impact_reboot;
        let mut lateral = self.handoff.limit(
            input,
            lateral,
            requested || (lane.use_lane_lines && meb),
            rearm_allowed,
        );
        if !was_continuing && self.handoff.continuing() {
            self.reset_model_corrections();
        }
        let longitudinal = input.selfdrive.enabled
            && !input.override_long
            && !input.vehicle_fault
            && !impact_reboot
            && self.config.openpilot_long;
        if !lateral {
            self.lateral.reset();
        }
        let starting = lateral && !self.lateral_started;
        self.desired = curvature_seed(self.desired, self.curvature, starting);
        self.lateral_started |= lateral;
        if !longitudinal {
            self.longitudinal.reset();
        }
        let limits = self.interface.identity.accel_limits(
            self.config.flags,
            cs.speed,
            cs.cruise * (1. / 3.6),
        )?;
        let parallax = input.model.parallax.filter(|proposal| {
            longitudinal
                && !self.handoff.continuing()
                && !self.handoff.blocked()
                && parallax_allowed(input, *proposal)
                && proposal.configured(params.string("CarrotCruiseMode").ok().flatten().as_deref())
        });
        self.longitudinal.entry = if params.integer("LeadFollowRefine")? != 0 {
            // A moving pedal override can supply measurements, never a command.
            let moving = cs.speed >= CRAWL_LIMIT;
            let allowed = (moving || (lateral && !self.config.pcm_cruise))
                && (!input.selfdrive.enabled
                    || longitudinal
                    || (moving && (cs.gas || self.longitudinal.recent_gas > 0.90)))
                && self.config.openpilot_long
                && parallax.is_none()
                && !cs.cruise_cancelled
                && input.car_fresh;
            let accel = self
                .lead_entry
                .update(&input.lead_entry, input.now, allowed, longitudinal);
            Some(crate::longitudinal::Entry {
                accel: accel.filter(|_| longitudinal),
            })
        } else {
            self.lead_entry = LeadEntryPreview::new(true);
            None
        };
        let [accel, target, jerk] = self.longitudinal.update(
            &self.config,
            params,
            longitudinal,
            input,
            limits,
            parallax,
        )?;
        // Keep the original model target available at every 100 Hz tick.
        // Only the verified NOO policy can supply a base correction. It still
        // passes through lane selection, normal smoothing and lateral limits.
        let noo = input.model.noo.filter(|noo| {
            lateral
                && !self.handoff.continuing()
                && !self.handoff.blocked()
                && noo_allowed(input, *noo)
        });
        // PX steering yields around the driver's hands, lane changes and the
        // unwinding after a turn. Its longitudinal proposal is unaffected.
        let steering = self
            .parallax_steering
            .select(input, lateral, parallax, noo, self.curvature);
        let lane_assist = steering.is_some() && lane_assist_on(params);
        // Apply the PX assist once, after selecting the current NOO readout.
        // Neither the cached model nor the longitudinal proposal is modified.
        let (desired_curvature, direct_curvature) = self.parallax_centering.steering_targets(
            input,
            lateral,
            steering,
            noo,
            self.curvature,
            lane_assist,
        );
        let finite_target = desired_curvature.is_finite();
        let waiting_for_plan =
            (requested || (lane.use_lane_lines && meb)) && self.handoff.waiting_for_plan(input);
        // Mode 1 must leave lane selection, smoothing and learned corrections intact.
        self.lane_lines =
            requested && lane_ready && !waiting_for_plan && direct_curvature.is_none();
        // (aim, smoothing time constant applied to it)
        let (aim, filter) = if !lateral || !finite_target {
            (self.curvature, None)
        } else if let Some(curvature) = direct_curvature {
            // Still passes through the same curvature rate, acceleration,
            // actuator and handoff limits as an ordinary lateral target.
            let aim = match steering {
                Some(_) => crate::parallax_steering::target(input, curvature, self.desired, 0.01),
                // A revoked NOO map holds the measured curvature.
                None => curvature,
            };
            (aim, None)
        } else if waiting_for_plan {
            // The new model reaches controlsd before the asynchronous MPC.
            // Use only the current prediction, with normal rate limiting.
            (desired_curvature, Some(LANELESS_SMOOTH_S))
        } else if lane_ready && (meb || requested) {
            let (delay, tau) = lane_timing(
                params.float("LatSmoothSec")?,
                params.float("SteerActuatorDelay")?,
                input.delay,
                self.config.steer_delay,
                meb,
            );
            let aim = drive::lag_adjusted(
                cs.speed,
                delay + tau,
                Plan {
                    psis: lane.psis,
                    curvatures: lane.curvatures,
                    distances: lane.distances,
                },
            )?;
            (aim, Some(tau))
        } else if meb {
            (desired_curvature, None)
        } else if requested {
            (self.curvature, None)
        } else if !model_current {
            // Do not amplify a stale request or learn lane geometry from it.
            (desired_curvature, Some(LANELESS_SMOOTH_S))
        } else {
            let model = &input.model;
            let atc = input.carrot.turn_type.as_str();
            let atc_idle = atc_idle(atc);
            let lane_keeping = !model.lane_change
                && !cs.steering_pressed
                && atc_idle
                && keeping_lane(&model.desire);
            let setting = params.integer("LanelessCentering")?.max(0);
            let auto = setting > 0 && params.integer("LanelessCenteringAuto")? > 0;
            let (strength, stored) = if auto {
                let stored = params.integer("LanelessCenteringLearned")?;
                (self.centering_strength.apply(setting, stored), stored)
            } else {
                self.centering_strength.pause();
                (f64::from(setting) * 0.01, 0)
            };
            let correction = self.centering.update(&Sample {
                strength,
                limit: f64::from(setting) * 0.01,
                allowed: lane_keeping,
                speed: cs.speed,
                model_curvature: desired_curvature,
                lane_x: &model.lane_x,
                left_y: &model.left_y,
                right_y: &model.right_y,
                left_prob: model.left_prob,
                right_prob: model.right_prob,
                path_x: &model.path_x,
                path_y: &model.path_y,
            });
            if auto {
                let square = cs.speed.powi(2);
                let learnt = self.centering_strength.learn(&Observation {
                    clear: self.centering.clear,
                    strength,
                    accel: self.centering.accel,
                    commanded: self.desired * square,
                    driven: self.curvature * square,
                });
                if let Some(value) = learnt {
                    self.centering_learnt = Some((stored, value));
                }
            }
            let boost = self
                .lane_change_boost
                .update(&crate::lane_change_boost::Sample {
                    gain: f64::from(params.integer("JetlinkLaneChangeBoost")?) * 0.01,
                    speed: cs.speed,
                    jetlink: model.source == Some(Source::Jetlink),
                    starting: boost_starting(input),
                    model_curvature: desired_curvature,
                    lane_x: &model.lane_x,
                    left_y: &model.left_y,
                    right_y: &model.right_y,
                    left_prob: model.left_prob,
                    right_prob: model.right_prob,
                });
            let pocket = self.pocket_hold.update(&crate::pocket_hold::Sample {
                strength: f64::from(params.integer("PocketLaneHold")?) * 0.01,
                allowed: lane_keeping
                    // the pocket is where navigation wants the car
                    && !atc.contains("left")
                    && !atc.starts_with("uturn")
                    && !cs.blinker,
                speed: cs.speed,
                model_curvature: desired_curvature,
                lane_x: &model.lane_x,
                left_y: &model.left_y,
                right_y: &model.right_y,
                outer_y: &model.outer_y,
                left_prob: model.left_prob,
                right_prob: model.right_prob,
                outer_prob: model.outer_prob,
                path_x: &model.path_x,
                path_y: &model.path_y,
            });
            let lead = &input.radar.lead;
            let signal_assist = params.integer("SignalAssistMode")?;
            let wish = self.turnoff.limit(&crate::turnoff::Sample {
                allowed: !self.handoff.continuing() && turnoff_allowed(input, signal_assist),
                green: turnoff_green(input, signal_assist),
                speed: cs.speed,
                model_curvature: desired_curvature,
                lead: lead.status.then_some([lead.distance, lead.left]),
                lane_x: &model.lane_x,
                left_y: &model.left_y,
                right_y: &model.right_y,
                path_x: &model.path_x,
                path_y: &model.path_y,
            });
            let turn = if model.lane_change {
                wish
            } else {
                crate::turn_gain::apply(
                    wish,
                    cs.speed,
                    f64::from(params.integer("TurnCurvGain")?) * 0.01,
                )
            };
            let target = turn + correction + boost + pocket;
            let tau = drive::laneless_curvature_smooth_tau(cs.speed, target, self.desired)?;
            (target, Some(tau))
        };
        self.target = aim;
        let new = match filter {
            Some(tau) => smooth(aim, self.desired, tau),
            None => aim,
        };
        if !lateral || requested || meb || !model_current || direct_curvature.is_some() {
            self.reset_model_corrections();
        }
        let (desired, curvature_limited) =
            drive::clip_curvature(cs.speed, self.desired, new, live.roll)?;
        self.desired = desired;
        let mut curvature = desired;
        if let Some(pid) = &mut self.meb {
            if !lateral {
                pid.reset();
            } else {
                let compensation = -self.vm.roll(live.roll, cs.speed)?;
                let no_roll = -self.vm.curvature(angle, cs.speed, 0.)?;
                let mut actual = no_roll - compensation;
                if let Some(pose) = &self.pose {
                    if cs.speed > 5. {
                        actual = interp(
                            cs.speed,
                            &[2., 5.],
                            &[actual, pose.angular[2] / maximum(cs.speed, 0.1)],
                        )?;
                    }
                }
                let mut step = Step::new(desired - actual, cs.speed, desired - compensation);
                step.freeze = self.safety_limited || cs.speed < 5. || cs.steering_pressed;
                step.driver_override = cs.steering_pressed;
                curvature = pid.update(step)? + (cs.steer_curvature - no_roll);
            }
        }
        let (mut torque, mut angle, mut log) = self.lateral.update(
            &self.interface,
            params,
            crate::lateral::Request {
                config: &self.config,
                vm: &self.vm,
                input,
                live: &live,
                active: lateral,
                curvature: desired,
                limited: self.safety_limited,
                curvature_limited,
            },
        )?;
        if lateral
            && !self.handoff.accept_steering(
                input,
                SteeringSample {
                    model: desired_curvature,
                    aim,
                    desired,
                    command: curvature,
                    measured: self.curvature,
                    actuator: if self.config.angle {
                        angle - live.offset
                    } else {
                        torque
                    },
                },
            )
        {
            // Reject the whole command before publication; a stale "safe"
            // angle or torque must never be held through a source change.
            lateral = false;
            torque = 0.;
            angle = cs.steer_angle;
            curvature = 0.;
            log = Log::default();
            self.desired = self.curvature;
            self.target = self.curvature;
            self.lateral_started = false;
            self.lane_lines = false;
            self.lateral.reset();
            self.parallax_centering.reset();
            self.reset_model_corrections();
            if let Some(pid) = &mut self.meb {
                pid.reset();
            }
        }
        let (left, right, assistant_id) = lane_signals(input, lateral, impact_reboot);
        let mut command = Command {
            enabled: input.selfdrive.enabled && !impact_reboot,
            lateral,
            longitudinal,
            parallax_active: parallax
                .is_some_and(|px| !px.decel_only() || self.longitudinal.parallax_trim > 0.),
            left,
            right,
            assistant_id: assistant_id.to_owned(),
            accel: accel as f32,
            target: target as f32,
            jerk: jerk as f32,
            curvature: curvature as f32,
            torque: torque as f32,
            angle: angle as f32,
            log,
            errors: Vec::new(),
        };
        crate::sanitize::apply(&mut command, self.longitudinal.state)?;
        self.handoff.record(input, command.lateral);
        Ok(command)
    }

    fn reset_model_corrections(&mut self) {
        self.centering = Centering::default();
        self.centering_strength.pause();
        self.lane_change_boost = crate::lane_change_boost::LaneChangeBoost::default();
        self.pocket_hold = crate::pocket_hold::PocketHold::default();
        self.turnoff.reset();
    }
}

/// `ParallaxLaneAssist`: on unless the driver switched it off.
fn lane_assist_on(params: &mut impl Parameters) -> bool {
    let value = params.string("ParallaxLaneAssist").ok().flatten();
    value.as_deref() != Some("0")
}

fn parallax_allowed(input: &Inputs, px: crate::inputs::Parallax) -> bool {
    let car = &input.car;
    let m = &input.model;
    let plan = &input.longitudinal;
    // Recheck at 100 Hz. A section can end or change while the camera
    // request is in flight, even when the two sections use the same wire mode.
    if px.connection == 0
        || px.connection != car.parallax_connection
        || px.section != car.parallax_section
        || openpilot_messaging::parallax::grid8_wire_mode(px.mode, px.section).is_none()
    {
        return false;
    }
    if matches!(px.section, 3..=5) {
        if car.standstill
            || car.blinker
            || m.lane_change
            || plan.stop
            || !matches!(plan.traffic_state, 0 | 2)
            || !matches!(plan.signal_color, 0 | 2)
            || !matches!(plan.signal_action, 0 | 2 | 3)
        {
            return false;
        }
        if px.section == 3 && (plan.signal_suspended || plan.has_lead || input.radar.lead.status) {
            return false;
        }
        if px.decel_only()
            && (!(25. ..82.).contains(&(car.speed * 3.6))
                || px.stop
                || px.curvature != 0.
                || px.acceleration >= plan.acceleration.min(0.)
                || plan.signal_action != 0)
        {
            return false;
        }
    }
    car.parallax_requested
        && policy_allowed(input)
        && match px.mode {
            1 => car.carrot_cruise && px.curvature == 0.,
            2 => car.carrot_cruise,
            3 => !car.carrot_cruise,
            _ => false,
        }
        && (-3.5..=2.).contains(&px.acceleration)
        && (-0.2..=0.2).contains(&px.curvature)
}

fn noo_allowed(input: &Inputs, noo: crate::inputs::Noo) -> bool {
    noo.connection != 0
        && input.model.grid8_profile == Grid8Profile::SpringbockNooV8Px420 as u8
        && input.car.parallax_connection == noo.connection
        && (-0.2..=0.2).contains(&noo.curvature)
        && !input.car.standstill
        && input.car.speed > 2.5
        && !input.model.lane_change
        && !input.override_long
        && policy_allowed(input)
}

fn policy_allowed(input: &Inputs) -> bool {
    let car = &input.car;
    let m = &input.model;
    car.drive
        && (m.grid8_profile == Grid8Profile::Parallax420 as u8
            || m.grid8_profile == Grid8Profile::SpringbockNooV8Px420 as u8)
        && m.grid8_profile == car.parallax_profile
        && car.can_valid
        && !car.can_timeout
        && !car.cruise_cancelled
        && !car.steering_pressed
        && !car.brake
        && !car.gas
        && !car.soft_hold
        && !car.brake_hold
        && !car.parking_brake
        && car.speed.is_finite()
        && car.speed >= 0.
        && car.accel.is_finite()
        && input.selfdrive.fresh
        && input.selfdrive.active
        && !input.selfdrive.soft_disabling
        && !input.inhibit_handoff
        && !input.longitudinal.fcw
        && input.parallax_fresh
        && input.longitudinal.speed.is_finite()
        && input.longitudinal.acceleration.is_finite()
        && input.longitudinal.jerk.is_finite()
        && current_model(input)
        && m.source == Some(Source::Jetlink)
        && m.jetlink_validated
        && !m.jetlink_lost
        && !m.native_standby
        && m.standby_frame_matches
}

#[cfg(test)]
mod tests {
    use super::{curvature_seed, keeping_lane, lane_signals, lane_timing, Grid8Profile, Inputs};
    use openpilot_control_policy::{drive::clip_curvature, math::smooth};

    #[test]
    #[cfg(feature = "native")]
    fn lane_assist_is_off_only_at_zero() {
        let root = std::env::temp_dir().join(format!("lane-assist-{}", std::process::id()));
        let mut params = openpilot_params::Params::open(&root, "d").unwrap();
        let missing = super::lane_assist_on(&mut params);
        let values = [&b"0"[..], b"1", b"", b"\xff"].map(|value| {
            params.put("ParallaxLaneAssist", value).unwrap();
            super::lane_assist_on(&mut params)
        });
        std::fs::remove_dir_all(&root).unwrap();
        assert!(missing);
        assert_eq!(values, [false, true, true, true]);
    }

    #[test]
    fn parallax_cannot_cross_a_driver_override_or_model_handoff() {
        use super::{parallax_allowed, Source};
        use crate::inputs::Parallax;
        let px = Parallax {
            mode: 3,
            section: 1,
            connection: 7,
            acceleration: -0.6,
            curvature: 0.001,
            stop: false,
            timestamp_eof: 1,
        };
        let ready_parallax_input = || {
            let mut input = Inputs::default();
            input.car.drive = true;
            input.car.can_valid = true;
            input.car.parallax_requested = true;
            input.car.parallax_section = 1;
            input.car.parallax_connection = 7;
            input.car.parallax_profile = Grid8Profile::Parallax420 as u8;
            input.model.grid8_profile = input.car.parallax_profile;
            input.model.source = Some(Source::Jetlink);
            input.model.standby_frame_matches = true;
            input.model.jetlink_validated = true;
            input.model_checks = true;
            input.selfdrive.active = true;
            input.selfdrive.fresh = true;
            input.parallax_fresh = true;
            input
        };
        let input = ready_parallax_input();
        assert!(parallax_allowed(&input, px));
        for old in [Grid8Profile::Parallax407, Grid8Profile::SpringbockNooV8] {
            let mut stale = ready_parallax_input();
            stale.car.parallax_profile = old as u8;
            stale.model.grid8_profile = old as u8;
            assert!(!parallax_allowed(&stale, px));
        }
        for value in [-3.51, 2.01, f64::NAN, f64::INFINITY] {
            assert!(!parallax_allowed(
                &input,
                Parallax {
                    acceleration: value,
                    ..px
                }
            ));
            assert!(!parallax_allowed(
                &input,
                Parallax {
                    curvature: value,
                    ..px
                }
            ));
        }
        let vetoes: &[fn(&mut Inputs)] = &[
            |i: &mut Inputs| i.car.gas = true,
            |i: &mut Inputs| i.car.brake = true,
            |i: &mut Inputs| i.car.steering_pressed = true,
            |i: &mut Inputs| i.car.brake_hold = true,
            |i: &mut Inputs| i.car.soft_hold = true,
            |i: &mut Inputs| i.car.parallax_requested = false,
            |i: &mut Inputs| i.car.drive = false,
            |i: &mut Inputs| i.car.can_timeout = true,
            |i: &mut Inputs| i.car.speed = f64::NAN,
            |i: &mut Inputs| i.parallax_fresh = false,
            |i: &mut Inputs| i.model.standby_frame_matches = false,
            |i: &mut Inputs| i.model.jetlink_validated = false,
            |i: &mut Inputs| i.model.jetlink_latched = true,
            |i: &mut Inputs| i.model.source = Some(Source::Native),
            |i: &mut Inputs| i.model_checks = false,
            |i: &mut Inputs| i.inhibit_handoff = true,
            |i: &mut Inputs| i.longitudinal.fcw = true,
        ];
        for (mode, setting, steering) in
            [(1, "1", None), (2, "2", Some(0.001)), (3, "3", Some(0.001))]
        {
            let proposal = Parallax {
                mode,
                section: u8::from(mode == 3),
                curvature: steering.unwrap_or(0.),
                ..px
            };
            assert_eq!(proposal.steering_curvature(false), steering);
            for value in [None, Some("0"), Some("1"), Some("2"), Some("3"), Some("03")] {
                assert_eq!(proposal.configured(value), value == Some(setting));
            }
            let mut sample = ready_parallax_input();
            sample.car.carrot_cruise = mode != 3;
            sample.car.parallax_section = u8::from(mode == 3);
            assert!(parallax_allowed(&sample, proposal));
            sample.model.lane_change = true;
            assert!(parallax_allowed(&sample, proposal));
            assert_eq!(
                proposal.steering_curvature(sample.model.lane_change),
                (mode == 3).then_some(px.curvature)
            );
            if mode == 1 {
                assert!(!parallax_allowed(&sample, Parallax { mode, ..px }));
            }
            sample.car.carrot_cruise = mode == 3;
            assert!(!parallax_allowed(&sample, proposal));
            for veto in vetoes {
                let mut sample = ready_parallax_input();
                sample.car.carrot_cruise = mode != 3;
                sample.car.parallax_section = u8::from(mode == 3);
                veto(&mut sample);
                assert!(!parallax_allowed(&sample, proposal));
            }
        }
    }

    #[test]
    fn grid8_vetoes_old_sections_and_driver_intervention_for_both_readouts() {
        use super::{noo_allowed, parallax_allowed, Source};
        use crate::inputs::{Noo, Parallax};
        let mut i = Inputs::default();
        i.car.drive = true;
        i.car.speed = 15.;
        i.car.can_valid = true;
        i.car.parallax_requested = true;
        i.car.parallax_connection = 7;
        i.car.parallax_profile = Grid8Profile::SpringbockNooV8Px420 as u8;
        i.model.grid8_profile = i.car.parallax_profile;
        i.model.source = Some(Source::Jetlink);
        i.model.standby_frame_matches = true;
        i.model.jetlink_validated = true;
        i.model_checks = true;
        i.selfdrive.active = true;
        i.selfdrive.fresh = true;
        i.parallax_fresh = true;
        let noo = Noo {
            connection: 7,
            curvature: 0.01,
            steering: Some(0.005),
            timestamp_eof: 1,
        };
        assert!(noo_allowed(&i, noo));
        i.car.parallax_profile = Grid8Profile::Parallax420 as u8;
        assert!(!noo_allowed(&i, noo));
        i.car.parallax_profile = Grid8Profile::SpringbockNooV8Px420 as u8;
        assert!(!noo_allowed(
            &i,
            Noo {
                connection: 8,
                ..noo
            }
        ));
        for section in [1, 3, 4, 5] {
            let px = Parallax {
                mode: 3,
                section,
                connection: 7,
                acceleration: -0.5,
                curvature: 0.,
                stop: false,
                timestamp_eof: 1,
            };
            i.car.parallax_section = section;
            assert!(parallax_allowed(&i, px));
            assert_eq!(px.steering_curvature(false), (section < 4).then_some(0.));
            for other in [0, 1, 2, 3, 4, 5, 6] {
                if other != section {
                    assert!(!parallax_allowed(
                        &i,
                        Parallax {
                            section: other,
                            ..px
                        }
                    ));
                }
            }
            assert!(!parallax_allowed(
                &i,
                Parallax {
                    connection: 8,
                    ..px
                }
            ));
            i.car.steering_pressed = true;
            assert!(!parallax_allowed(&i, px));
            assert!(!noo_allowed(&i, noo));
            i.car.steering_pressed = false;
            if section != 1 {
                i.car.blinker = true;
                assert!(!parallax_allowed(&i, px));
                i.car.blinker = false;
                i.longitudinal.signal_color = 1;
                assert!(!parallax_allowed(&i, px));
                i.longitudinal.signal_color = 0;
            }
            if px.decel_only() {
                assert!(!parallax_allowed(&i, Parallax { stop: true, ..px }));
                assert!(!parallax_allowed(
                    &i,
                    Parallax {
                        curvature: 0.001,
                        ..px
                    }
                ));
                assert!(!parallax_allowed(
                    &i,
                    Parallax {
                        acceleration: 0.,
                        ..px
                    }
                ));
                i.longitudinal.acceleration = -1.;
                assert!(!parallax_allowed(&i, px));
                i.longitudinal.acceleration = 0.;
                for speed in [24.9 / 3.6, 82.1 / 3.6] {
                    i.car.speed = speed;
                    assert!(!parallax_allowed(&i, px));
                }
                i.car.speed = 15.;
            }
        }
        i.car.cruise_cancelled = true;
        assert!(!noo_allowed(&i, noo));
        i.car.cruise_cancelled = false;
        i.parallax_fresh = false;
        assert!(!noo_allowed(&i, noo));
    }

    #[test]
    fn invalid_curvature_history_recovers_from_measurement_under_the_rate_limit() {
        let actual = 0.005;
        let speed: f64 = 20.;
        let max_step = 5. * 0.01 / speed.powi(2);
        for previous in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let seed = curvature_seed(previous, actual, false);
            assert_eq!(seed, actual);
            let request = smooth(0.02, seed, 0.1);
            let (next, limited) = clip_curvature(speed, seed, request, 0.).unwrap();
            assert!(!limited); // The flag reports acceleration and absolute clipping.
            assert!(request - actual > max_step);
            assert!((next - (actual + max_step)).abs() < 1e-12);
            assert_eq!(curvature_seed(next, actual, false), next);
            assert_eq!(curvature_seed(next, actual, true), actual);
        }
    }

    #[test]
    fn boost_requires_a_directed_maneuver_even_with_an_external_indicator() {
        use super::boost_starting;

        let mut input = Inputs::default();
        input.selfdrive.current = true;
        input.car.can_valid = true;
        input.car.driving_gear = true;
        input.model_checks = true;
        input.model.source = Some(super::Source::Jetlink);
        input.model.lane_change = true;
        input.model.lane_change_starting = true;
        input.model.assistant_route = "external".into();
        assert!(!boost_starting(&input));
        input.model.lane_left = true;
        assert!(boost_starting(&input));
        assert_eq!(lane_signals(&input, true, false), (false, false, ""));
        input.model.lane_right = true;
        assert!(!boost_starting(&input));
        input.model.lane_left = false;
        input.car.steering_pressed = true;
        assert!(!boost_starting(&input));
        input.car.steering_pressed = false;
        input.car.can_timeout = true;
        assert!(!boost_starting(&input));
        input.car.can_timeout = false;
        input.model.assistant_route = "native".into();
        assert!(!boost_starting(&input));
        input.model.assistant_id = "request".into();
        assert!(boost_starting(&input));
        input.model.lane_change_starting = false;
        assert!(!boost_starting(&input));
    }

    #[test]
    fn a_cached_signal_and_its_request_expire_together() {
        let mut input = Inputs::default();
        input.selfdrive.current = true;
        input.car.can_valid = true;
        input.model_checks = true;
        input.model.lane_change = true;
        input.model.lane_left = true;
        let off = (false, false, "");
        let left = (true, false, "");
        assert_eq!(lane_signals(&input, true, false), off);
        input.car.driving_gear = true;
        assert_eq!(lane_signals(&input, true, false), left);
        input.model.lane_right = true;
        assert_eq!(lane_signals(&input, true, false), off);
        input.model.lane_left = false;
        input.model.assistant_route = "ordinary".into();
        let ordinary = (false, true, "");
        assert_eq!(lane_signals(&input, true, false), ordinary);
        input.model.assistant_route = "native".into();
        assert_eq!(lane_signals(&input, true, false), off);
        input.model.assistant_id = "request".into();
        let right = (false, true, "request");
        assert_eq!(lane_signals(&input, true, false), right);
        assert_eq!(lane_signals(&input, false, false), off);
        assert_eq!(lane_signals(&input, true, true), off);
        input.model_checks = false;
        assert_eq!(lane_signals(&input, true, false), off);
        input.model_checks = true;
        input.model.jetlink_latched = true;
        assert_eq!(lane_signals(&input, true, false), off);
        input.model.jetlink_latched = false;
        input.car.can_timeout = true;
        assert_eq!(lane_signals(&input, true, false), off);
        input.car.can_timeout = false;
        assert_eq!(lane_signals(&input, true, false), right);
        input.vehicle_fault = true;
        assert_eq!(lane_signals(&input, true, false), off);
        input.vehicle_fault = false;
        input.model.desired_curvature = f64::NAN;
        assert_eq!(lane_signals(&input, true, false), off);
    }

    #[test]
    fn lane_timing_uses_actuator_units_and_ignores_bad_overrides() {
        let live = 0.25;
        let nominal = 0.16;
        assert_eq!(lane_timing(15., 30., live, nominal, false), (0.3, 0.15));
        assert_eq!(lane_timing(0., 0., live, nominal, true), (0.25, 0.));
        let normal = lane_timing(0., f64::NAN, live, nominal, false);
        assert_eq!(normal, (0.15, 0.));
        let missing = lane_timing(f64::INFINITY, -2., f64::NAN, nominal, false);
        assert_eq!(missing, (nominal, 0.));
    }

    #[test]
    fn the_turnoff_hold_yields_to_everything_that_may_want_the_left() {
        use super::no_left_asked;
        use crate::inputs::Noo;
        use openpilot_messaging::parallax::NooValidity;

        let quiet = || {
            let mut input = Inputs::default();
            input.car.speed = 25. / 3.6;
            input.model.desire = vec![1., 0., 0., 0., 0., 0., 0., 0.];
            input
        };
        let with = |change: &dyn Fn(&mut Inputs)| {
            let mut input = quiet();
            change(&mut input);
            no_left_asked(&input)
        };
        assert!(with(&|_| {}));
        for turn in ["", "none", "straight", "turn right prepare"] {
            assert!(with(&|i| i.carrot.turn_type = turn.into()), "{turn}");
        }
        for turn in [
            "turn left",
            "turn right",
            "atc left",
            "atc right",
            "fork left",
            "turn left prepare",
            "fork left prepare",
            "uturn",
            "uturn prepare",
            "unknown",
        ] {
            assert!(!with(&|i| i.carrot.turn_type = turn.into()), "{turn}");
        }
        // The driver's hand to the left (torque is positive to the left) ends it; a hand
        // that pulls back from the model's left does not.
        let hand = |pressed: bool, torque: f64| {
            with(&|i| {
                i.car.steering_pressed = pressed;
                i.car.steer_torque = torque;
            })
        };
        assert!(!hand(true, 150.));
        assert!(hand(true, -150.));
        assert!(hand(true, 0.));
        assert!(!hand(true, f64::NAN), "unknown side");
        assert!(hand(false, 30.));
        assert!(!with(&|i| i.car.blinker = true));
        assert!(!with(&|i| i.model.lane_change = true));
        assert!(!with(&|i| i.model.desire_requested = true));
        assert!(!with(&|i| i.model.desire = vec![0.4, 0.5, 0., 0., 0.]));
        assert!(!with(&|i| i.model.desire = Vec::new()));
        assert!(!with(&|i| i.model.desire = vec![f64::NAN; 8]));
        // NOO steers by the map; an expired map frame does not count as "nothing asked".
        assert!(!with(&|i| i.model.noo_map = Some(NooValidity {
            key: 42,
            expires_ns: 1,
        })));
        assert!(!with(&|i| i.model.noo_map = Some(NooValidity::default())));
        assert!(!with(&|i| i.model.noo = Some(Noo {
            connection: 7,
            curvature: -0.01,
            steering: None,
            timestamp_eof: 1,
        })));
    }

    #[test]
    fn a_green_and_a_hold_count_only_with_the_signal_assist() {
        use super::{turnoff_allowed, turnoff_green};
        let mut input = Inputs::default();
        for (color, green) in [(0, false), (1, false), (2, true), (3, true)] {
            input.longitudinal.signal_color = color;
            for mode in [1, 2] {
                assert_eq!(turnoff_green(&input, mode), green, "{mode} {color}");
            }
            for mode in [-1, 0, 3, i32::MAX] {
                assert!(!turnoff_green(&input, mode), "{mode} {color}");
            }
        }
        // Mode 0 in the middle of a drive ends a hold, also within the 8 s after a green.
        input.model.desire = vec![1., 0., 0., 0., 0., 0., 0., 0.];
        for (mode, allowed) in [(-1, false), (0, false), (1, true), (2, true), (3, false)] {
            assert_eq!(turnoff_allowed(&input, mode), allowed, "{mode}");
        }
    }

    #[test]
    fn lane_corrections_require_a_complete_quiet_maneuver_prediction() {
        assert!(keeping_lane(&[0.9, 0.05, 0.05, 0., 0.]));
        assert!(!keeping_lane(&[0.8, 0., 0.1, 0., 0.1]));
        assert!(!keeping_lane(&[1., 0., 0., 0.]));
        assert!(!keeping_lane(&[1., f64::NAN, 0., 0., 0.]));
        assert!(!keeping_lane(&[1., -0.2, 0.3, 0., 0.]));
    }
}
