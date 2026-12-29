//! Source-equivalent VCruiseCarrot state tail from selfdrive/car/cruise.py.
mod assistant_speed;
mod buttons;
mod camera_hold;
mod integer;
mod number;
mod parallax;
mod pedals;
mod state;
pub mod toyota_pcm;
use crate::{
    brands::hyundai::{parameters::setting_int, settings_float},
    core::{Error, StateTail},
};
use camera_hold::{CameraInput, NavSample, SpeedInputs, MOTION_MAX_AGE, NAV_MAX_AGE};
use num_traits::ToPrimitive;
use number::Number;
use openpilot_cereal::{
    car_capnp::{car_params, car_state},
    custom_capnp::carrot_man,
    log_capnp::event,
};
use openpilot_desire::command::CommandReader;
use openpilot_messaging::{
    lead_entry::{self, LeadEntryPreview},
    state::{State, Topic},
};
use openpilot_params::Params;
use std::path::Path;

fn fresh_motion(topic: &Topic, now: f64) -> Option<f64> {
    (topic.seen && topic.valid && (0. ..MOTION_MAX_AGE).contains(&(now - topic.receive_time)))
        .then_some(topic.receive_time)
}

fn model_speed_up_limit(cs: car_state::Reader<'_>, cm: carrot_man::Reader<'_>) -> Option<f64> {
    let road = f64::from(cm.get_n_road_limit_speed());
    if road <= 0. {
        return None;
    }
    // Navigation / KISA owns the limit. Events 3–6 alone can retain an old road's limit.
    if matches!(cm.get_active_carrot(), 1 | 2) || cm.get_external_route_active() {
        return Some(road);
    }
    // Stock CAN can change between carrotMan publications in either direction.
    let stock = f64::from(cs.get_speed_limit());
    (cs.get_can_valid() && stock.is_finite() && stock > 0.).then_some(stock.min(road))
}

pub struct CruiseCarrot {
    s: state::CruiseState,
    parallax: parallax::Selection,
    params: Params,
    pcm_cruise: bool,
    brand: String,
    fingerprint: String,
    openpilot_longitudinal: bool,
    commands: CommandReader,
    assistant_speed: assistant_speed::AssistantSpeed,
    assistant_speed_valid: bool,
    long_active: bool,
    lead_entry: Option<LeadEntryPreview>,
    preview_accel: Option<f64>,
    lead_follow_refine: bool,
    writes: Vec<(String, Vec<u8>)>,
    prints: Vec<String>,
}
impl CruiseCarrot {
    pub fn new(
        cp: car_params::Reader<'_>,
        params: Params,
        root: &Path,
        started: f64,
    ) -> Result<Self, Error> {
        let s = state::CruiseState::new(
            setting_int(&params, "AutoEngage")?,
            setting_int(&params, "UseLaneLineSpeed")?,
            params.get_bool("DisengageOnAccelerator")?,
            params.get_bool("SoftHoldOnCancel")?,
        );
        Ok(Self {
            s,
            parallax: parallax::Selection::default(),
            params,
            pcm_cruise: cp.get_pcm_cruise(),
            brand: cp.get_brand()?.to_str()?.to_owned(),
            fingerprint: cp.get_car_fingerprint()?.to_str()?.to_owned(),
            openpilot_longitudinal: cp.get_openpilot_longitudinal_control(),
            commands: CommandReader::new(root, "cruise", started),
            assistant_speed: assistant_speed::AssistantSpeed::new(started),
            assistant_speed_valid: false,
            long_active: false,
            lead_entry: (cp.get_openpilot_longitudinal_control() && !cp.get_pcm_cruise())
                .then(|| LeadEntryPreview::new(false)),
            preview_accel: None,
            lead_follow_refine: true,
            writes: Vec::new(),
            prints: Vec::new(),
        })
    }
    pub fn set_speedcam_gas_tok_consumed(&mut self, consumed: bool) {
        self.s.speedcam_gas_tok_consumed = consumed;
    }
    pub fn snapshot(&self) -> impl serde::Serialize + '_ {
        &self.s
    }
    pub fn take_param_writes(&mut self) -> Vec<(String, Vec<u8>)> {
        std::mem::take(&mut self.writes)
    }
    pub fn take_prints(&mut self) -> Vec<String> {
        std::mem::take(&mut self.prints)
    }
    fn put(&mut self, key: &str, value: String) {
        self.writes.push((key.to_owned(), value.into_bytes()));
    }
    fn int(&self, key: &str) -> Result<i32, Error> {
        Ok(setting_int(&self.params, key)?)
    }
    fn float(&self, key: &str) -> Result<f64, Error> {
        Ok(settings_float::read(&self.params, key)?)
    }
    fn add_log(&mut self, log: &str) {
        if log.is_empty() {
            self.s._log_timer = (self.s._log_timer - 1).max(0);
            if self.s._log_timer <= 0 {
                self.s.log.clear();
            }
        } else {
            self.s.log = log.to_owned();
            self.s._log_timer = self.s._log_timeout;
        }
    }
    fn update_params(&mut self, is_metric: bool) -> Result<(), Error> {
        if !self.s.frame.is_multiple_of(10) {
            return Ok(());
        }
        let unit = if is_metric { 1. } else { 1.609344 };
        self.s.auto_cruise_control = f64::from(self.int("AutoCruiseControl")?) * unit;
        self.lead_follow_refine = self.int("LeadFollowRefine")? != 0;
        self.s.soft_hold_on_cancel = self.params.get_bool("SoftHoldOnCancel")?;
        self.s.auto_gas_tok_speed = f64::from(self.int("AutoGasTokSpeed")?) * unit;
        self.s.auto_gas_cancel_speed = f64::from(self.int("AutoGasCancelSpeed")?) * unit;
        self.s.auto_gas_sync_speed = self.int("AutoGasSyncSpeed")?;
        self.s.apply_model_speed = self.float("ApplyModelSpeed")? * 0.01;
        self.s.auto_speed_upto_road_speed_limit = self.float("AutoSpeedUptoRoadSpeedLimit")? * 0.01;
        self.s.auto_road_speed_adjust = self.float("AutoRoadSpeedAdjust")? * 0.01;
        let lane = f64::from(self.int("UseLaneLineSpeed")?) * unit;
        if self.s.use_lane_line_speed != lane {
            self.s.use_lane_line_speed_apply = lane;
        }
        self.s.use_lane_line_speed = lane;
        self.s.speed_from_pcm = self.int("SpeedFromPCM")?;
        self.s.keep_cruise_speed_after_camera = !self.pcm_cruise
            && self.camera_hold_supported()
            && self.params.get_bool("AutoNaviKeepCruiseSpeedAfterCamera")?;
        self.s._cruise_speed_unit = self.int("CruiseSpeedUnit")?;
        self.s._cruise_button_long_delay = self.int("CruiseButtonLongDelay")?;
        self.s._cruise_speed_unit_basic = self.int("CruiseSpeedUnitBasic")?;
        self.s._paddle_mode = self.int("PaddleMode")?;
        self.s._cruise_button_mode = self.int("CruiseButtonMode")?;
        self.s._cancel_button_mode = self.int("CancelButtonMode")?;
        self.s._lfa_button_mode = self.int("LfaButtonMode")?;
        self.s.disengage_on_accelerator = self.params.get_bool("DisengageOnAccelerator")?;
        self.s.auto_road_speed_limit_offset = self.int("AutoRoadSpeedLimitOffset")?;
        self.s.auto_navi_speed_safety_factor = self.float("AutoNaviSpeedSafetyFactor")? * 0.01;
        self.s.cruise_on_dist = self.float("CruiseOnDist")? * 0.01;
        let mut first = self.float("CruiseSpeed1")? * unit;
        if first <= 0. {
            first = if self.s.auto_road_speed_limit_offset < 0 {
                self.s.n_road_limit_speed * self.s.auto_navi_speed_safety_factor
            } else {
                self.s.n_road_limit_speed + f64::from(self.s.auto_road_speed_limit_offset)
            };
        }
        self.s._cruise_speed_table = [
            first,
            self.float("CruiseSpeed2")? * unit,
            self.float("CruiseSpeed3")? * unit,
            self.float("CruiseSpeed4")? * unit,
            self.float("CruiseSpeed5")? * unit,
        ];
        Ok(())
    }
    fn configure_parallax(&mut self, configured: u8, sm: &State, now: f64, turn_speed_mode: i32) {
        if self
            .parallax
            .configure(configured, sm, now, turn_speed_mode)
        {
            // Neither a fixed-deceleration request nor a pending LFA release
            // belongs to the newly selected policy. Preserve RES/SET and Cancel.
            self.s.carrot_cruise_active = false;
            if self.s._lfa_button_mode == 2
                && self.s.button_prev == u16::from(car_state::button_event::Type::LfaButton)
            {
                self.s.button_cnt = 0;
                self.s.long_pressed = false;
                self.s.button_big_step = false;
            }
        }
    }

    pub fn update_at(
        &mut self,
        cs: car_state::Reader<'_>,
        sm: &State,
        is_metric: bool,
        now: f64,
    ) -> Result<(), Error> {
        let prior_speed = self.s.v_cruise_kph.value;
        self.add_log("");
        self.update_params(is_metric)?;
        let configured = if self.openpilot_longitudinal {
            self.params
                .get_scalar_or_default("CarrotCruiseMode", |b| match b {
                    b"1" => 1,
                    b"2" => 2,
                    b"3" => 3,
                    _ => 0,
                })
                .unwrap_or_default()
        } else {
            0
        };
        let turn_speed_mode = if configured == 3 {
            self.int("TurnSpeedControlMode").unwrap_or(0)
        } else {
            0
        };
        self.configure_parallax(configured, sm, now, turn_speed_mode);
        self.s.frame += 1;
        if cs.get_gear_shifter()? != car_state::GearShifter::Drive {
            self.s.auto_cruise_control_cancel_timer = 2000;
        } else {
            self.s.auto_cruise_control_cancel_timer =
                (self.s.auto_cruise_control_cancel_timer - 1).max(0);
        }
        let control = sm.topic("carControl")?;
        let event::Which::CarControl(cc) = control.event()?.which()? else {
            return Err(Error::Event("carControl"));
        };
        let cc = cc?;
        let control_valid = control.alive && fresh_motion(control, now).is_some();
        self.assistant_speed_valid = control_valid;
        self.long_active = cc.get_long_active();
        let (camera, mut speed_inputs) = self.update_inputs(cs, sm, now)?;
        self.s.v_cruise_kph_last = self.s.v_cruise_kph;
        self.s.is_metric = is_metric;
        self.s._cancel_timer = (self.s._cancel_timer - 1).max(0);
        self.s.v_ego_kph_set = (f64::from(cs.get_v_ego_cluster()) * 3.6 + 0.5).trunc();
        self.s._activate_cruise = 0;
        let cruise = cs.get_cruise_state()?;
        self.s._cruise_available = cruise.get_available();
        if !self.s._cruise_available {
            self.s._cruise_ready = false;
            self.s._paddle_decel_active = false;
            self.s._soft_hold_count = 0;
            self.s._soft_hold_active = 0;
        }
        self.s._hold_interlock_active = cs.get_brake_hold_active() || cs.get_parking_brake();
        self.s._steering_interlock_active = cs.get_steering_angle_deg().abs() >= 70.;
        if self.s._hold_interlock_active {
            self.s._cruise_ready = false;
            self.s._paddle_decel_active = false;
            self.s._soft_hold_active = 0;
        }
        if let Some(preview) = &mut self.lead_entry {
            let allowed = self.lead_follow_refine
                && self.s.auto_cruise_control == 1.
                && !cc.get_enabled()
                && !cc.get_long_active()
                && cc.get_lat_active()
                && self.s.cruise_on_dist > 0.
                && !self.s._cruise_cancel_state
                && self.s._cancel_timer == 0
                && self.s.auto_cruise_control_cancel_timer == 0
                && self.s._soft_hold_active == 0
                && !self.s._paddle_decel_active
                && !self.s.carrot_cruise_active
                && lead_entry::fresh(sm, "carControl", now);
            let sample = lead_entry::Sample::read(sm, cs, now, false)?;
            self.preview_accel = preview.update(&sample, now, allowed, false);
        }
        self.prepare_brake_gas(cs)?;
        if cc.get_enabled() {
            self.s._cruise_ready = false;
        }
        let previous_lat_enabled = self.s._lat_enabled;
        let mut cruise_speed = self.s.v_cruise_kph;
        let can_valid = cs.get_can_valid();
        let observed_road = speed_inputs.road_sample().map(|(road, _)| road);
        speed_inputs.motion_clear &= !cs.get_standstill() && cs.get_v_ego() > 0.;
        let camera_session_ended = !self.camera_hold_supported()
            || (control_valid && !cc.get_enabled())
            || (can_valid
                && (!self.s._cruise_available
                    || cs.get_gear_shifter()? != car_state::GearShifter::Drive))
            || self.s._cruise_cancel_state
            || self.s._hold_interlock_active
            || self.s._activate_cruise < 0
            || cs.get_brake_pressed();
        if camera_session_ended {
            self.s.camera_speed_hold = Default::default();
        } else if control_valid && can_valid && self.long_active {
            let manual = self.speed_button_pending(cs)? || self.pending_speed_command().is_some();
            let keep = self.s.keep_cruise_speed_after_camera
                && cruise.get_enabled()
                && !cs.get_school_zone_active()
                && !cs.get_vehicle_navi_section_active()
                && self.can_keep_camera_speed(&camera, speed_inputs, cs.get_speed_limit_distance());
            cruise_speed =
                self.s
                    .camera_speed_hold
                    .update(camera, cruise_speed, observed_road, manual, keep);
        } else {
            // Freeze tracking through transport gaps and overrides such as
            // gas, where controls remain enabled with longitudinal inactive.
            speed_inputs = SpeedInputs::default();
        }
        let before_camera = (cruise_speed.value < prior_speed).then_some(self.s.v_cruise_kph);
        let (mut speed, road_increase) = self.update_buttons(
            cs,
            cc.get_enabled(),
            cruise_speed,
            now,
            speed_inputs,
            before_camera,
        )?;
        if self.s._activate_cruise < 0
            || self.s._cruise_cancel_state
            || (can_valid
                && cs.get_button_events()?.iter().any(|event| {
                    event
                        .get_type()
                        .is_ok_and(|button| button == car_state::button_event::Type::Cancel)
                }))
        {
            self.s.camera_speed_hold = Default::default();
        }
        self.s.camera_speed_hold.validate_restore(
            observed_road,
            can_valid && !cruise.get_enabled(),
            self.s.keep_cruise_speed_after_camera,
            speed,
            now,
        );
        speed = self.restore_camera_speed(speed, speed_inputs, now);
        if self.assistant_speed.active() {
            // A speed request must not enable lateral control.
            self.s._lat_enabled = previous_lat_enabled;
        }
        let eligible = self.fingerprint == "TOYOTA_RAV4_TSS2_2022"
            && self.brand == "toyota"
            && self.pcm_cruise
            && self.openpilot_longitudinal
            && self.s.speed_from_pcm == 0;
        let pcm_speed = self.s.toyota_pcm_speed_sync.update(
            eligible,
            cs,
            (speed.value - prior_speed).abs() > 1e-3,
        )?;
        if self.s._activate_cruise > 0 {
            self.s._cruise_ready = false;
        } else if self.s._activate_cruise < 0 {
            self.s._cruise_ready = self.s._activate_cruise == -2;
        }
        if cruise.get_available() {
            if !self.s.cruise_state_available_last {
                self.s._lat_enabled = true;
                speed = Number::int(self.s.v_ego_kph_set);
            }
            // carrot PR580 `_adopt_stock_cruise`: the device restarted while
            // the camera's stock SCC cruised; take it over at the stock set
            // speed. Interlocks and the cancel latch still apply; re-request
            // every 0.5 s since engage needs a rising edge.
            if self.s.stock_adopt_kph > 0. && !cc.get_enabled() {
                if self.s.frame.is_multiple_of(50) {
                    self.control(
                        1,
                        pedals::CancelTimer::Bypass,
                        "Cruise on (stock SCC)",
                        false,
                        true,
                    );
                }
                speed = Number::float(self.s.stock_adopt_kph);
            }
            if !self.pcm_cruise {
                self.s.v_cruise_kph = self.limit_set_speed(speed);
                self.s.v_cruise_cluster_kph = self.s.v_cruise_kph;
            } else if self.s.speed_from_pcm == 1
                || (self.s.speed_from_pcm == 3 && self.brand == "toyota")
            {
                self.s.v_cruise_kph = Number::float(f64::from(cruise.get_speed()) * 3.6);
                self.s.v_cruise_cluster_kph =
                    Number::float(f64::from(cruise.get_speed_cluster()) * 3.6);
            } else {
                if let Some([value, _]) = pcm_speed {
                    speed = Number::float(value);
                }
                self.s.v_cruise_kph = self.limit_set_speed(speed);
                self.s.v_cruise_cluster_kph = pcm_speed
                    .map_or(self.s.v_cruise_kph, |[_, cluster]| {
                        Number::float(cluster).clip(30., self.s._cruise_speed_max)
                    });
            }
        } else {
            self.s.v_cruise_kph = self.limit_set_speed(speed);
            self.s.v_cruise_cluster_kph = self.s.v_cruise_kph;
        }
        self.s.cruise_state_available_last = cruise.get_available();
        self.s.enabled_last = cc.get_enabled();
        if road_increase && self.s.v_cruise_kph.value > prior_speed {
            self.s
                .camera_speed_hold
                .road_speed_applied(self.s.v_cruise_kph.value);
        }
        let gap = self.int("LongitudinalPersonality").ok().map(|p| p + 1);
        self.assistant_speed
            .finish(now, self.s.v_cruise_kph.value, gap);
        self.parallax.update(&self.s, cs, sm, now);
        Ok(())
    }
    fn camera_hold_supported(&self) -> bool {
        self.fingerprint == "HYUNDAI_TUCSON_4TH_GEN"
            && self.openpilot_longitudinal
            && !(self.pcm_cruise && self.s.speed_from_pcm == 1)
    }

    fn limit_set_speed(&self, speed: Number) -> Number {
        let minimum = if self.pcm_cruise && self.s._cruise_available {
            30.
        } else {
            self.s._cruise_speed_min
        };
        speed.clip(minimum, self.s._cruise_speed_max)
    }

    fn update_inputs(
        &mut self,
        cs: car_state::Reader<'_>,
        sm: &State,
        now: f64,
    ) -> Result<(CameraInput, SpeedInputs), Error> {
        let topic = sm.topic("carrotMan")?;
        let age = now - topic.receive_time;
        let event::Which::CarrotMan(cm) = topic.event()?.which()? else {
            return Err(Error::Event("carrotMan"));
        };
        let cm = cm?;
        let mut camera = CameraInput::Unavailable;
        let mut speeds = SpeedInputs::default();
        if topic.seen
            && topic.alive
            && topic.valid
            && (0. ..=NAV_MAX_AGE).contains(&age)
            && cm.get_desired_speed() > 0
            && cm.get_desired_speed() <= 250
        {
            self.s.n_road_limit_speed = f64::from(cm.get_n_road_limit_speed());
            speeds.speed_up_limit = model_speed_up_limit(cs, cm);
            self.s.desired_speed = f64::from(cm.get_desired_speed());
            if self.camera_hold_supported() {
                camera = CameraInput::from_message(cm);
                let road = cm.get_n_road_limit_speed();
                if (road == 0 || (30..=200).contains(&road))
                    && !matches!(camera, CameraInput::Unavailable)
                {
                    speeds.nav = NavSample::from_message(cm, topic.receive_time);
                    speeds.road_limit = speeds.nav.map_or(0, |_| road);
                }
            }
            self.s.carrot_cmd_index = cm.get_carrot_cmd_index();
            self.s.carrot_cmd = cm
                .get_carrot_cmd()?
                .to_str()
                .map_err(|_| Error::Numeric)?
                .to_owned();
            self.s.carrot_arg = cm
                .get_carrot_arg()?
                .to_str()
                .map_err(|_| Error::Numeric)?
                .to_owned();
        } else {
            self.s.n_road_limit_speed = 0.;
            self.s.desired_speed = 250.;
            self.s.carrot_cmd.clear();
            self.s.carrot_arg.clear();
        }
        // Match the lead braking threshold in plannerd/lead_close_brake.rs.
        const BRAKING: f32 = -0.5;
        let plan = sm.topic("longitudinalPlan")?;
        if plan.alive {
            let event::Which::LongitudinalPlan(lp) = plan.event()?.which()? else {
                return Err(Error::Event("longitudinalPlan"));
            };
            let lp = lp?;
            self.s.x_state = lp.get_x_state();
            self.s.traffic_state = lp.get_traffic_state();
            self.s.a_target = f64::from(lp.get_a_target());
            // Only lead, cruise and E2E cruise, with no red light or stop.
            speeds.motion_clear = fresh_motion(plan, now).is_some()
                && (0..=2).contains(&self.s.x_state)
                && matches!(self.s.traffic_state, 0 | 2)
                && !lp.get_should_stop()
                && !lp.get_fcw()
                && lp.get_allow_throttle()
                && lp.get_a_target().is_finite()
                && lp.get_a_target() >= BRAKING;
        }
        let radar = sm.topic("radarState")?;
        if radar.alive {
            let event::Which::RadarState(r) = radar.event()?.which()? else {
                return Err(Error::Event("radarState"));
            };
            let l = r?.get_lead_one()?;
            self.s.d_rel = if l.get_status() {
                f64::from(l.get_d_rel())
            } else {
                0.
            };
            self.s.v_rel = if l.get_status() {
                f64::from(l.get_v_rel())
            } else {
                0.
            };
            self.s.v_lead_kph = if l.get_status() {
                f64::from(l.get_v_lead_k()) * 3.6
            } else {
                0.
            };
            if !l.get_status()
                || (self.s.d_rel.is_finite()
                    && self.s.d_rel > 0.
                    && (0. ..=250.).contains(&self.s.v_lead_kph))
            {
                speeds.radar = fresh_motion(radar, now);
                speeds.motion_clear &= !l.get_status()
                    || (!l.get_fcw() && l.get_a_lead_k().is_finite() && self.s.v_rel.is_finite());
                speeds.lead_steady =
                    !l.get_status() || (l.get_a_lead_k() >= BRAKING && self.s.v_rel >= 0.);
            }
        }
        let model = sm.topic("drivingModelData")?;
        if model.alive {
            let event::Which::DrivingModelData(m) = model.event()?.which()? else {
                return Err(Error::Event("drivingModelData"));
            };
            let action = m?.get_action()?;
            self.s.model_v_kph = f64::from(action.get_desired_velocity()) * 3.6;
            speeds.motion_clear &= !action.get_should_stop()
                && action.get_desired_acceleration().is_finite()
                && action.get_desired_acceleration() >= BRAKING;
            if (0. ..=250.).contains(&self.s.model_v_kph) && self.s.model_v_kph > 0. {
                speeds.model = fresh_motion(model, now);
            }
        }
        speeds.motion_clear &= speeds.model.is_some();
        Ok((camera, speeds))
    }
    pub fn project(&self, mut cs: car_state::Builder<'_>) -> Result<(), Error> {
        cs.set_log_carrot(self.s.log.as_str());
        cs.set_v_cruise(if self.s._paddle_decel_active {
            0.
        } else {
            self.s.v_cruise_kph.value.to_f32().ok_or(Error::Numeric)?
        });
        cs.set_v_cruise_cluster(if self.s._paddle_decel_active {
            0.
        } else {
            self.s
                .v_cruise_cluster_kph
                .value
                .to_f32()
                .ok_or(Error::Numeric)?
        });
        cs.set_soft_hold_active(self.s._soft_hold_active);
        cs.set_cruise_cancel_state(self.s._cruise_cancel_state);
        cs.set_activate_cruise(self.s._activate_cruise);
        cs.set_lat_enabled(self.s._lat_enabled);
        cs.set_use_lane_line_speed(
            self.s
                .use_lane_line_speed_apply
                .to_f32()
                .ok_or(Error::Numeric)?,
        );
        cs.set_carrot_cruise(i16::from(self.s.carrot_cruise_active));
        cs.set_parallax_auto_state(self.parallax.state());
        cs.set_parallax_connection(self.parallax.connection());
        cs.set_parallax_profile(self.parallax.profile());
        Ok(())
    }
}
impl StateTail for CruiseCarrot {
    fn carrot_decel(&self, sm: &State, now: f64) -> crate::core::CarrotDecel {
        use crate::core::CarrotDecel;
        if !self.s.carrot_cruise_active || !self.parallax.manual() {
            CarrotDecel::Standard
        } else if parallax::protect_braking(sm, now) {
            CarrotDecel::PreserveBraking
        } else {
            CarrotDecel::PositiveOnly
        }
    }
    fn cruise_speed_kph(&self) -> f64 {
        self.s.v_cruise_kph.value
    }
    fn set_speedcam_gas_tok_consumed(&mut self, consumed: bool) {
        self.s.speedcam_gas_tok_consumed = consumed;
    }
    fn set_stock_adopt_kph(&mut self, kph: f64) {
        self.s.stock_adopt_kph = kph;
    }
    fn update(
        &mut self,
        cs: car_state::Builder<'_>,
        sm: &State,
        is_metric: bool,
        now: f64,
    ) -> Result<(), Error> {
        self.update_at(cs.reborrow_as_reader(), sm, is_metric, now)
    }
    fn initialize(
        &mut self,
        _previous: car_state::Reader<'_>,
        _experimental: bool,
    ) -> Result<(), Error> {
        Ok(())
    }
    fn project(&self, cs: car_state::Builder<'_>) -> Result<(), Error> {
        self.project(cs)
    }
    fn take_prints(&mut self) -> Vec<String> {
        self.take_prints()
    }
    fn take_param_writes(&mut self) -> Vec<(String, Vec<u8>)> {
        self.take_param_writes()
    }
}
