use crate::{
    controller::{Controller, Input, Options},
    wire, Error,
};
use num_traits::ToPrimitive;
use openpilot_cereal::{car_capnp, log_capnp};
use openpilot_messaging::state::{self, Poll, State};

pub const SERVICES: [&str; 4] = ["modelV2", "carState", "liveTracks", "livePose"];
pub fn options() -> state::Options {
    state::Options {
        poll: Poll::One("modelV2".into()),
        ignore_alive: vec!["livePose".into()],
        ignore_valid: vec!["livePose".into()],
        ..state::Options::default()
    }
}

pub struct Radar {
    pub handoff_enabled: bool,
    pub controller: Controller,
    pub group1: Option<crate::controller::group1::Group1>,
}
impl Radar {
    pub fn new(options: Options) -> Self {
        Self {
            controller: Controller::new(options),
            group1: None,
            handoff_enabled: false,
        }
    }
    pub fn process(&mut self, state: &State, now: u64) -> Result<Option<Vec<u8>>, Error> {
        if !state.topic("modelV2")?.updated {
            return Ok(None);
        }
        let views = Views(state);
        let tracks = views.tracks()?;
        let model_ns = state.topic("modelV2")?.log_mono_time;
        let car_ns = state.topic("carState")?.log_mono_time;
        let input = input(state)?;
        let valid = state.all_checks(&SERVICES)?;
        let errors = tracks.get_errors()?;
        let output = if let Some(gate) = &mut self.group1 {
            // Optional checks cannot turn a usable stock tick into a daemon error.
            let sample = views.group1_sample(valid, now, model_ns, car_ns, errors);
            let pitch = views.pose().ok().and_then(|pose| {
                let orientation = pose.get_orientation_n_e_d().ok()?;
                orientation
                    .get_valid()
                    .then(|| f64::from(orientation.get_y()))
            });
            let mut output = gate.update_with_pitch(&mut self.controller, &input, sample, pitch)?;
            if self.handoff_enabled && self.controller.motion_sensor != "corner" {
                let car = views.car()?;
                let distance = car.get_vehicle_navi_junction_distance();
                let clear = !(car.get_left_blinker()
                    || car.get_right_blinker()
                    || car.get_steering_pressed()
                    || car.get_gas_pressed()
                    || car.get_brake_pressed()
                    || !car
                        .get_button_events()
                        .is_ok_and(|events| events.is_empty())
                    || car.get_vehicle_navi_curve_is_ramp()
                    || matches!(car.get_vehicle_navi_junction_type(), 1 | 2)
                        && (!distance.is_finite() || distance <= 500.));
                gate.handoff(&input, sample, clear, &mut output);
            }
            output
        } else {
            self.controller.update(&input)?
        };
        Ok(Some(wire::publication(
            &output, errors, model_ns, car_ns, valid, now,
        )?))
    }
}
/// Shared model/liveTracks input policy for daemon and offline replay.
pub fn input(state: &State) -> Result<Input, Error> {
    let views = Views(state);
    let model = views.model()?;
    let car = views.car()?;
    let tracks = views.tracks()?;
    let model_ns = state.topic("modelV2")?.log_mono_time;
    let eof = model.get_timestamp_eof();
    let measured = if eof > 0 { eof } else { model_ns };
    let model_time = seconds(measured)?;
    let time = if model_time > 0. {
        model_time
    } else {
        seconds(
            state
                .topics()
                .iter()
                .map(|topic| topic.log_mono_time)
                .max()
                .unwrap_or(0),
        )?
    };
    Ok(Input {
        time_s: time,
        v_ego: f64::from(car.get_v_ego()),
        points: wire::points(tracks)?,
        model: wire::model(model)?,
        yaw_rate_rad_s: wire::yaw(views.pose()?)?,
        radar_to_model_time_s: model_time - seconds(state.topic("liveTracks")?.log_mono_time)?,
    })
}
fn seconds(value: u64) -> Result<f64, Error> {
    Ok(value
        .to_f64()
        .ok_or(Error::Contract("message timestamp range"))?
        * 1e-9)
}
struct Views<'a>(&'a State);
macro_rules! view {
    ($method:ident,$topic:literal,$variant:ident,$reader:ty) => {
        fn $method(&self) -> Result<$reader, Error> {
            match self.0.topic($topic)?.event()?.which()? {
                log_capnp::event::$variant(value) => Ok(value?),
                _ => Err(Error::Contract("radard service/event mismatch")),
            }
        }
    };
}
impl<'a> Views<'a> {
    fn group1_sample(
        &self,
        valid: bool,
        now: u64,
        model_ns: u64,
        car_ns: u64,
        errors: car_capnp::radar_data::error::Reader<'_>,
    ) -> Option<u64> {
        let car = self.car().ok()?;
        let pose = self.pose().ok()?;
        let angular = pose.get_angular_velocity_device().ok()?;
        let radar_ns = self.0.topic("liveTracks").ok()?.log_mono_time;
        let pose_topic = self.0.topic("livePose").ok()?;
        (valid
            && car.get_can_valid()
            && !car.get_can_timeout()
            && !car.get_stock_fcw()
            && !car.get_stock_aeb()
            && !self
                .model()
                .ok()?
                .get_meta()
                .ok()?
                .get_hard_brake_predicted()
            && !errors.get_can_error()
            && !errors.get_radar_fault()
            && !errors.get_wrong_config()
            && !errors.get_radar_unavailable_temporary()
            && pose_topic.valid
            && pose.get_inputs_o_k()
            && pose.get_sensors_o_k()
            && angular.get_valid()
            && angular.get_z().is_finite()
            && [model_ns, car_ns, radar_ns, pose_topic.log_mono_time]
                .iter()
                .all(|&ns| ns > 0 && ns <= now && now - ns <= 100_000_000))
        .then_some(radar_ns)
    }
    view!(
        model,
        "modelV2",
        ModelV2,
        log_capnp::model_data_v2::Reader<'a>
    );
    view!(car, "carState", CarState, car_capnp::car_state::Reader<'a>);
    view!(
        tracks,
        "liveTracks",
        LiveTracks,
        car_capnp::radar_data::Reader<'a>
    );
    view!(pose, "livePose", LivePose, log_capnp::live_pose::Reader<'a>);
}
