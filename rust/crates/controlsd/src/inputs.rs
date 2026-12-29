use openpilot_cereal::log_capnp::{jetlink_frame_status::Source, selfdrive_state::OpenpilotState};

#[derive(Default)]
pub struct CarState {
    pub speed: f64,
    pub accel: f64,
    pub steer_angle: f64,
    pub steer_rate: f64,
    pub steer_torque: f64,
    pub steering_pressed: bool,
    /// Either indicator lamp.
    pub blinker: bool,
    pub can_valid: bool,
    pub can_timeout: bool,
    pub drive: bool,
    pub parking_brake: bool,
    pub brake_hold: bool,
    pub driving_gear: bool,
    pub lat_enabled: bool,
    pub fault_temporary: bool,
    pub fault_permanent: bool,
    pub standstill: bool,
    pub brake: bool,
    pub gas: bool,
    pub soft_hold: bool,
    pub carrot_cruise: bool,
    pub parallax_requested: bool,
    pub cruise_cancelled: bool,
    pub parallax_section: u8,
    pub parallax_connection: u64,
    pub parallax_profile: u8,
    pub cruise_enabled: bool,
    pub cruise_standstill: bool,
    pub cruise: f64,
    pub cluster: f64,
    pub cluster_ratio: f64,
    pub steer_curvature: f64,
}
pub use openpilot_control_policy::lateral_readiness::LiveParameters;
#[derive(Default)]
pub struct TorqueParameters {
    pub use_params: bool,
    pub factor: f32,
    pub offset: f32,
    pub friction: f32,
}
#[derive(Default)]
pub struct Selfdrive {
    pub current: bool,
    pub state: Option<OpenpilotState>,
    pub fresh: bool,
    pub enabled: bool,
    pub active: bool,
    pub soft_disabling: bool,
    pub personality: u16,
    pub visual_alert: u16,
    /// `alertType` ("eventName/eventType"), for the CCNC cluster texts.
    pub alert_type: String,
}
#[derive(Default)]
pub struct Model {
    pub frame_id: u32,
    pub desired_curvature: f64,
    pub grid8_profile: u8,
    pub parallax: Option<Parallax>,
    pub parallax_lane: Option<crate::parallax_centering::Lane>,
    pub noo: Option<Noo>,
    pub noo_map: Option<openpilot_messaging::parallax::NooValidity>,
    pub jetlink_latched: bool,
    pub jetlink_lost: bool,
    pub jetlink_validated: bool,
    pub native_standby: bool,
    pub standby_guard: bool,
    pub handoff_mono_time: u64,
    pub preparing_with_peer: bool,
    pub standby_frame_matches: bool,
    pub source: Option<Source>,
    pub lane_change: bool,
    /// laneChangeStarting (JetlinkLaneChangeBoost).
    pub lane_change_starting: bool,
    /// laneChangeStarting or laneChangeFinishing (PX steering yields).
    pub lane_changing: bool,
    /// `meta.desire`: -1 turnLeft, 1 turnRight, 0 any other.
    pub turn: i8,
    pub lane_left: bool,
    pub lane_right: bool,
    /// meta.assistantLaneSignalId / Route (carrot voice_indicator).
    pub assistant_id: String,
    pub assistant_route: String,
    pub desire: Vec<f64>,
    /// modelV2.meta.desire asks for a turn or a lane change (or is unreadable).
    pub desire_requested: bool,
    pub orientation_x: Vec<f64>,
    pub orientation_y: Vec<f64>,
    pub acceleration_y: Vec<f64>,
    /// Ego lane lines (laneLines[1] left, [2] right) and the plan, for
    /// laneless centring.
    pub lane_x: Vec<f64>,
    pub left_y: Vec<f64>,
    pub right_y: Vec<f64>,
    pub left_prob: f64,
    pub right_prob: f64,
    /// laneLines[3], for PocketLaneHold.
    pub outer_y: Vec<f64>,
    pub outer_prob: f64,
    pub path_x: Vec<f64>,
    pub path_y: Vec<f64>,
}

impl Model {
    /// Jetson's v8 head replaces the lateral channels in the received
    /// prefix. Only the separately verified PX forecast is independent.
    /// The second target bypasses lane planning and learned corrections,
    /// but always goes through the existing rate and actuator limits.
    pub fn steering_targets(
        &self,
        px: Option<Parallax>,
        noo: Option<Noo>,
        measured: f64,
    ) -> (f64, Option<f64>) {
        let raw = px.and_then(|p| p.steering_curvature(self.lane_change));
        if self.noo_map.is_some_and(|v| v.key == 0) {
            return (measured, Some(raw.unwrap_or(measured)));
        }
        (
            noo.map_or(self.desired_curvature, |n| n.curvature),
            raw.map(|v| noo.and_then(|n| n.steering).unwrap_or(v)),
        )
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Noo {
    pub connection: u64,
    pub curvature: f64,
    pub steering: Option<f64>,
    pub timestamp_eof: u64,
}
#[derive(Debug, Clone, Copy)]
pub struct Parallax {
    pub mode: u8,
    pub section: u8,
    pub connection: u64,
    pub acceleration: f64,
    pub curvature: f64,
    pub stop: bool,
    pub timestamp_eof: u64,
}
impl Parallax {
    pub fn decel_only(self) -> bool {
        self.mode == 3 && matches!(self.section, 4 | 5)
    }

    pub fn configured(self, setting: Option<&str>) -> bool {
        matches!(
            (self.mode, setting),
            (1, Some("1")) | (2, Some("2")) | (3, Some("3"))
        )
    }

    pub fn steering_curvature(self, lane_change: bool) -> Option<f64> {
        // Mode 2 yields to the normal lane-change path. Mode 3 already
        // selects its own guided turns and forks in card.
        ((self.mode == 2 && !lane_change) || (self.mode == 3 && matches!(self.section, 1 | 3)))
            .then_some(self.curvature)
    }
}
#[derive(Default)]
pub struct LongPlan {
    pub acceleration: f64,
    pub speed: f64,
    pub jerk: f64,
    pub stop: bool,
    pub speeds: Vec<f64>,
    pub has_lead: bool,
    pub x_state: i32,
    pub coast_target: f64,
    pub coast_percent: u8,
    pub cruise_source: bool,
    pub fcw: bool,
    pub cruise_target: f64,
    /// `trafficState` (0 off, 1 red, 2 green) and `desiredDistance` (m).
    pub traffic_state: i32,
    pub signal_color: u8,
    pub signal_action: u8,
    pub signal_suspended: bool,
    pub desired_distance: f64,
}
#[derive(Default)]
pub struct LateralPlan {
    pub model_time: u64,
    pub lane_lines: bool,
    pub solution_valid: bool,
    pub psis: Vec<f64>,
    pub curvatures: Vec<f64>,
    pub distances: Vec<f64>,
}
#[derive(Default)]
pub struct Lead {
    pub status: bool,
    pub distance: f64,
    pub relative_speed: f64,
    pub radar: bool,
    pub path: f64,
    /// Metres to the left of the car.
    pub left: f64,
}
#[derive(Default)]
pub struct Radar {
    pub lead: Lead,
    pub lead_two: bool,
    pub cut_in: bool,
}
#[derive(Default)]
pub struct Carrot {
    pub desired: f64,
    pub turn_speed: f64,
    pub active: i32,
    pub turn_distance: f64,
    pub speed_type: i32,
    pub speed_limit: f64,
    pub turn_type: String,
    pub road_limit: f64,
    pub turn_info: i32,
    pub sdi: String,
    pub desired_source: String,
}
#[derive(Default)]
pub struct Pose {
    pub orientation: [f64; 3],
    pub angular: [f64; 3],
}
#[derive(Default)]
pub struct Inputs {
    pub lead_entry: openpilot_messaging::lead_entry::Sample,
    pub car_fresh: bool,
    /// Monotonic seconds of this tick.
    pub now: f64,
    pub startup: openpilot_control_policy::lateral_readiness::State,
    pub car: CarState,
    pub live: LiveParameters,
    pub torque: TorqueParameters,
    pub selfdrive: Selfdrive,
    pub model: Model,
    pub longitudinal: LongPlan,
    pub lateral: LateralPlan,
    pub radar: Radar,
    pub carrot: Carrot,
    pub output_torque: f64,
    pub output_angle: f64,
    pub output_curvature: f64,
    pub delay: f64,
    pub override_long: bool,
    pub inhibit_handoff: bool,
    pub link_soft_disable_only: bool,
    pub vehicle_fault: bool,
    pub distracted: bool,
    pub monitoring_disabled: bool,
    pub assistance_valid: bool,
    pub left_depart: bool,
    pub right_depart: bool,
    pub torque_checks: bool,
    pub model_checks: bool,
    pub model_fresh: bool,
    pub parallax_fresh: bool,
    pub carrot_fresh: bool,
    pub stop_object_inputs: bool,
    pub driver_monitoring_alert: u8,
    pub center_to_front_ratio: f64,
    pub plan_age: f64,
    pub frame: i64,
    pub long_time: u64,
    pub model_time: u64,
    pub calibration: Option<[f64; 3]>,
    pub pose: Option<Pose>,
}

impl Inputs {
    pub fn startup_inputs(&self) -> openpilot_control_policy::lateral_readiness::Inputs<'_> {
        use openpilot_control_policy::lateral_readiness::{Car, Inputs as StartupInputs, Lane};
        StartupInputs {
            state: &self.startup,
            live: &self.live,
            car: Car {
                can_valid: self.car.can_valid,
                fault_temporary: self.car.fault_temporary,
                fault_permanent: self.car.fault_permanent,
                values: [
                    self.car.speed,
                    self.car.steer_angle,
                    self.car.steer_rate,
                    self.car.steer_torque,
                ],
            },
            desired_curvature: self.model.desired_curvature,
            lane: Lane {
                use_lane_lines: self.lateral.lane_lines,
                solution_valid: self.lateral.solution_valid,
                psis: &self.lateral.psis,
                curvatures: &self.lateral.curvatures,
                distances: &self.lateral.distances,
            },
        }
    }
}
