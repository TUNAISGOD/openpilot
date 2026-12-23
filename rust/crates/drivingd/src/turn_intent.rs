//! The turn-intent detector (`openpilot_desire::turn_intent`) stepped on
//! every published modelV2. A candidate goes to `DesireHelper::turn_intent`;
//! the next frame's update takes it or says why not (`Take`). `turnIntent`
//! log events show both, beside DesireHelper's own verdicts for that frame,
//! when the latch, hold reason or candidate changes and on every take.
//!
//! Unlike upstream (internal model only) a Jetson model's frame is stepped
//! too, but only while it is the validated answer to this very camera frame.
use crate::Error;
use openpilot_cereal::{
    car_capnp::car_state,
    log_capnp::{event, jetlink_frame_status, model_data_v2, x_y_z_t_data},
};
use openpilot_desire::{
    helper::DesireHelper,
    turn_intent::{
        Car, Control, Frame, Lever, Model, Status, Step, Take, TurnIntent, CAR_MAX_AGE_S,
    },
};
use openpilot_logging::{log_site, producer::Logger, record::Record, Fields, Value};
use openpilot_messaging::state::State as Topics;

#[derive(Default)]
pub struct TurnIntentLog {
    detector: TurnIntent,
    /// Direction, status and start of the last logged frame.
    last: Option<(u8, Status, u64)>,
}

impl TurnIntentLog {
    /// Steps the detector on the modelV2 just published and hands a candidate
    /// to `helper`. `read` is when this frame's carState and carControl were
    /// taken from the SubMaster. A failure is dropped: observability must not
    /// interrupt the model loop.
    pub fn observe(
        &mut self,
        logger: &mut Logger,
        model: event::Reader<'_>,
        topics: &Topics,
        read: f64,
        helper: &mut DesireHelper,
    ) {
        // What this frame's update did with the previous frame's candidate.
        let take = helper.turn_intent_take;
        // Only this frame's candidate is handed over: one that no update took
        // (a model frame was missing) ends here.
        helper.turn_intent = None;
        let Ok((frame, car)) = frame(model, topics, read, helper) else {
            return;
        };
        let step = self.detector.update(&frame);
        if let Some(step) = step.filter(|step| step.candidate) {
            helper.turn_intent = Some((step.direction, frame.t));
        }
        let state = step.map(|step| (step.direction, step.status, step.start.to_bits()));
        // A candidate always turns the status to Emitted; a restart moves the start.
        if state == self.last && take.is_none() {
            return;
        }
        self.last = state;
        let fields = fields(&frame, step, helper, car, take);
        if let Ok(record) = Record::event("turnIntent", Vec::new(), fields) {
            let _ = logger.emit(log_site!(), record);
        }
    }
}

/// rules.py's 60 ms carState/carControl merge, timed at drivingd's own read:
/// the model frame is published about 50 ms after it.
fn fresh(read: f64, stamp: u64) -> bool {
    stamp != 0 && (0. ..=CAR_MAX_AGE_S).contains(&(read - stamp as f64 * 1e-9))
}

fn at(values: capnp::primitive_list::Reader<'_, f32>, index: u32) -> f64 {
    values.try_get(index).map_or(f64::NAN, f64::from)
}

/// `y[0]` of a lane line or road edge; NaN when it is missing.
fn first_y(line: Option<x_y_z_t_data::Reader<'_>>) -> f64 {
    line.and_then(|line| line.get_y().ok())
        .map_or(f64::NAN, |y| at(y, 0))
}

/// The model behind this modelV2. A Jetson frame counts only while the link is
/// active, its answer validated for this camera frame and no loss is latched;
/// anything else is unknown, which the detector treats as an invalid frame.
/// The event's own valid flag covers an answer that was published too late.
fn source(data: model_data_v2::Reader<'_>) -> Result<Option<Model>, Error> {
    let link = data.get_jetlink()?;
    Ok(match link.get_source() {
        Ok(jetlink_frame_status::Source::Native) => Some(Model::Internal),
        Ok(jetlink_frame_status::Source::Jetlink) => (link.get_phase()?.as_bytes() == b"ACTIVE"
            && link.get_validated()
            && !link.get_loss_latched()
            && link.get_frame_id() == data.get_frame_id())
        .then_some(Model::Jetson),
        Err(_) => None,
    })
}

fn frame<'a>(
    model: event::Reader<'_>,
    topics: &'a Topics,
    read: f64,
    helper: &DesireHelper,
) -> Result<(Frame, car_state::Reader<'a>), Error> {
    let event::ModelV2(data) = model.which()? else {
        return Err(Error::Contract("model output event"));
    };
    let data = data?;
    let (car_topic, control_topic) = (topics.topic("carState")?, topics.topic("carControl")?);
    let (event::CarState(car), event::CarControl(control)) =
        (car_topic.event()?.which()?, control_topic.event()?.which()?)
    else {
        return Err(Error::Contract("expected carState and carControl"));
    };
    let (car, control) = (car?, control?);
    let (lines, edges) = (data.get_lane_lines()?, data.get_road_edges()?);
    let probs = data.get_lane_line_probs()?;
    let desires = data.get_meta()?.get_desire_state()?;
    let car_fresh = fresh(read, car_topic.log_mono_time);
    let frame = Frame {
        t: model.get_log_mono_time() as f64 * 1e-9,
        model_valid: model.get_valid(),
        model: source(data)?,
        phase: helper.lane_change_state,
        desire: helper.desire,
        lines: [first_y(lines.try_get(1)), first_y(lines.try_get(2))],
        edges: [first_y(edges.try_get(0)), first_y(edges.try_get(1))],
        outer_probs: [at(probs, 0), at(probs, 3)],
        turn_probs: [at(desires, 1), at(desires, 2)],
        heading: at(data.get_orientation()?.get_z()?, 16),
        car: car_fresh.then(|| Car {
            can_valid: car.get_can_valid(),
            drive: car.get_gear_shifter() == Ok(car_state::GearShifter::Drive),
            trailer: car.get_trailer_connected(),
            v_ego: car.get_v_ego().into(),
            steering_angle_deg: car.get_steering_angle_deg().into(),
            blinker_lever: car.get_blinker_lever(),
        }),
        control: fresh(read, control_topic.log_mono_time).then(|| Control {
            valid: control_topic.valid,
            lat_active: control.get_lat_active(),
        }),
        // The Kick's CRC-checked 0x3C1 or 0x417 direction (fresh within 0.35 s when
        // card read it); carState has no lever frame time for the 320 ms bound.
        lever: (car_fresh && car.get_turn_signal_driver_valid()).then(|| Lever {
            direction: car.get_turn_signal_driver_direction(),
            position: car.get_blinker_lever(),
        }),
    };
    Ok((frame, car))
}

fn fields(
    frame: &Frame,
    step: Option<Step>,
    helper: &DesireHelper,
    car: car_state::Reader<'_>,
    take: Option<Take>,
) -> Fields {
    let direction = match step.map_or(0, |step| step.direction) {
        1 => "left",
        2 => "right",
        _ => "none",
    };
    let gates = helper.gates;
    let mut fields: Fields = [
        ("t", Value::Float(frame.t)),
        ("direction", Value::Text(direction.into())),
        (
            "status",
            Value::Text(step.map_or("none", |step| step.status.name()).into()),
        ),
        ("phase", Value::Text(format!("{:?}", frame.phase))),
        ("desire", Value::Integer(frame.desire.into())),
        // DesireHelper's verdicts on this frame, logged and never changed.
        ("blocked", Value::Bool(gates.blocked)),
        ("vehicle_ready", Value::Bool(gates.vehicle_ready)),
        ("turn_allowed", Value::Bool(gates.turn_allowed)),
        ("blinker_ignore", Value::Bool(helper.blinker_ignore)),
        ("steering_pressed", Value::Bool(car.get_steering_pressed())),
        (
            "model",
            Value::Text(
                match frame.model {
                    Some(Model::Internal) => "internal",
                    Some(Model::Jetson) => "jetson",
                    None => "invalid",
                }
                .into(),
            ),
        ),
        // km/h above which the next update refuses a candidate.
        (
            "max_speed",
            Value::Float(3.6 * helper.config.lever_turn_intent_cap()),
        ),
        // Context only, never the turn answer.
        ("cruise_cancel", Value::Bool(car.get_cruise_cancel_state())),
    ]
    .into_iter()
    .map(|(name, value)| (name.to_owned(), value))
    .collect();
    let extra = match step {
        Some(step) => vec![
            ("candidate", Value::Bool(step.candidate)),
            (
                "branch",
                Value::Text(if step.long { "B" } else { "A" }.into()),
            ),
            ("start", Value::Float(step.start)),
            ("hold", Value::Float(step.hold)),
            ("speed", Value::Float(step.speed)),
            ("dv", Value::Float(step.delta)),
            ("angle", Value::Float(step.angle)),
            ("near", Value::Float(step.near)),
            ("room", Value::Float(step.room)),
            ("outer", Value::Float(step.outer)),
            ("yaw", Value::Float(step.yaw)),
            ("prob", Value::Float(step.prob)),
        ],
        // Why nothing is latched: the validated lever as read, if any.
        None => vec![
            (
                "lever",
                frame
                    .lever
                    .map_or(Value::Null, |lever| Value::Integer(lever.direction.into())),
            ),
            (
                "blinker_lever",
                Value::Integer(car.get_blinker_lever().into()),
            ),
        ],
    };
    fields.extend(
        extra
            .into_iter()
            .map(|(name, value)| (name.to_owned(), value)),
    );
    // On the frame after a candidate: whether this update applied it, or why not.
    if let Some(take) = take {
        fields.extend([
            ("applied".to_owned(), Value::Bool(take == Take::Applied)),
            ("take".to_owned(), Value::Text(take.name().into())),
        ]);
    }
    fields
}

#[cfg(test)]
mod tests {
    use super::*;
    use capnp::message::Builder;
    use openpilot_logging::producer::Factory;

    fn topics(lever_valid: bool) -> Result<Topics, Error> {
        let mut car = Builder::new_default();
        let mut root = car.init_root::<event::Builder<'_>>();
        root.set_log_mono_time(10_000_000_000);
        root.set_valid(true);
        let mut cs = root.init_car_state();
        cs.set_can_valid(true);
        cs.set_gear_shifter(car_state::GearShifter::Drive);
        cs.set_v_ego(5.);
        cs.set_blinker_lever(2);
        cs.set_turn_signal_driver_valid(lever_valid);
        cs.set_turn_signal_driver_direction(2);
        let mut control = Builder::new_default();
        let mut root = control.init_root::<event::Builder<'_>>();
        root.set_log_mono_time(10_005_000_000);
        root.set_valid(true);
        root.init_car_control().set_lat_active(true);
        let mut state = Topics::new(&["carState", "carControl"], Default::default())?;
        state.update(
            10.01,
            &[
                capnp::serialize::write_message_to_words(&car),
                capnp::serialize::write_message_to_words(&control),
            ],
        )?;
        Ok(state)
    }

    type Link<'a> = jetlink_frame_status::Builder<'a>;

    /// The model `frame` reads from a modelV2 for camera frame 42.
    fn model_of(link: impl FnOnce(Link<'_>)) -> Result<Option<Model>, Error> {
        let mut message = Builder::new_default();
        let mut model = message.init_root::<event::Builder<'_>>().init_model_v2();
        model.set_frame_id(42);
        link(model.init_jetlink());
        let reader = message.get_root_as_reader::<event::Reader<'_>>()?;
        Ok(
            frame(reader, &topics(true)?, 10.03, &DesireHelper::default())?
                .0
                .model,
        )
    }

    /// A validated answer of the running Jetson model to frame 42.
    fn active(link: &mut Link<'_>) {
        link.set_source(jetlink_frame_status::Source::Jetlink);
        link.set_phase("ACTIVE");
        link.set_validated(true);
        link.set_frame_id(42);
    }

    #[test]
    fn only_a_validated_jetson_answer_to_this_frame_counts() -> Result<(), Error> {
        assert_eq!(model_of(|_| {})?, Some(Model::Internal));
        assert_eq!(model_of(|mut link| active(&mut link))?, Some(Model::Jetson));
        let breaks: [fn(&mut Link<'_>); 6] = [
            |link| link.set_phase("READY"),
            |link| link.set_phase("LOST"),
            |link| link.set_phase(""),
            |link| link.set_validated(false),
            |link| link.set_loss_latched(true),
            |link| link.set_frame_id(41),
        ];
        for (i, broken) in breaks.into_iter().enumerate() {
            let model = model_of(|mut link| {
                active(&mut link);
                broken(&mut link);
            })?;
            assert_eq!(model, None, "{i}");
        }
        Ok(())
    }

    /// The Jetson model's frames, one every 50 ms, with a road opening beside
    /// the right line: a latch of 0.5 s is a candidate. `late` frames were
    /// published with valid = false. Returns the frames that handed one over
    /// and the events logged.
    fn observed(late: impl Fn(usize) -> bool) -> Result<(Vec<usize>, usize), Error> {
        let directory = tempfile::tempdir()?;
        let endpoint = format!("ipc://{}/log", directory.path().display());
        let mut logger = Factory::new(endpoint)?.logger();
        let mut log = TurnIntentLog::default();
        let mut helper = DesireHelper::default();
        helper.config.latched_turn = 40. / 3.6;
        helper.config.lever_turn_intent_max_speed = 25. / 3.6;
        let topics = topics(true)?;
        let (mut handed, mut events, mut last) = (Vec::new(), 0, None);
        for i in 0..40 {
            let mut message = Builder::new_default();
            let mut root = message.init_root::<event::Builder<'_>>();
            root.set_log_mono_time(10_050_000_000 + 50_000_000 * i as u64);
            root.set_valid(!late(i));
            let mut model = root.init_model_v2();
            model.set_frame_id(42);
            let mut lanes = model.reborrow().init_lane_lines(4);
            for (k, y) in [-5_f32, -1.6, 1.6, 5.].into_iter().enumerate() {
                lanes.reborrow().get(k as u32).set_y(&[y][..])?;
            }
            let mut edges = model.reborrow().init_road_edges(2);
            edges.reborrow().get(0).set_y(&[-5.2_f32][..])?;
            edges.get(1).set_y(&[3_f32][..])?;
            model
                .reborrow()
                .set_lane_line_probs(&[0.05, 0.9, 0.9, 0.05][..])?;
            model
                .reborrow()
                .init_orientation()
                .set_z(&[0_f32; 33][..])?;
            model
                .reborrow()
                .init_meta()
                .set_desire_state(&[0_f32; 8][..])?;
            active(&mut model.init_jetlink());
            // A candidate no update took must not outlive its own frame.
            let reader = message.get_root_as_reader::<event::Reader<'_>>()?;
            log.observe(&mut logger, reader, &topics, 10.03, &mut helper);
            if helper.turn_intent.is_some() {
                handed.push(i);
            }
            if log.last != last {
                last = log.last;
                events += 1;
            }
        }
        Ok((handed, events))
    }

    #[test]
    fn a_jetson_latch_is_handed_over_once_and_logged_on_change_only() -> Result<(), Error> {
        let (handed, events) = observed(|_| false)?;
        assert_eq!(handed.len(), 1);
        assert!((12..=13).contains(&handed[0]), "{handed:?}");
        // laneOrRecovery, hold, stabilizing, emitted: not one a frame.
        assert!((3..=5).contains(&events), "{events}");
        // A late frame just before: another 0.5 s. Late for good: never.
        let first = handed[0];
        let (handed, _) = observed(|i| i == first - 1)?;
        assert_eq!(handed.len(), 1);
        assert!(handed[0] >= first + 10, "{handed:?}");
        assert!(observed(|_| true)?.0.is_empty());
        Ok(())
    }

    #[test]
    fn the_frame_reads_the_published_model_and_fresh_car_inputs() -> Result<(), Error> {
        let mut message = Builder::new_default();
        let mut root = message.init_root::<event::Builder<'_>>();
        root.set_log_mono_time(10_050_000_000);
        root.set_valid(true);
        let mut model = root.init_model_v2();
        let mut lanes = model.reborrow().init_lane_lines(4);
        for i in 0..4 {
            lanes.reborrow().get(i).set_y(&[i as f32 - 1.5][..])?;
        }
        let mut edges = model.reborrow().init_road_edges(2);
        edges.reborrow().get(0).set_y(&[-4_f32][..])?;
        edges.get(1).set_y(&[3_f32][..])?;
        model
            .reborrow()
            .set_lane_line_probs(&[0.1, 0.9, 0.9, 0.2][..])?;
        let heading: Vec<f32> = (0..33).map(|i| i as f32 * 0.01).collect();
        model.reborrow().init_orientation().set_z(&heading[..])?;
        model
            .reborrow()
            .init_meta()
            .set_desire_state(&[0., 0.3, 0.6, 0., 0., 0., 0., 0.][..])?;
        model.init_jetlink();
        let helper = DesireHelper::default();
        let reader = message.get_root_as_reader::<event::Reader<'_>>()?;
        let fresh_topics = topics(true)?;
        let (current, _) = frame(reader, &fresh_topics, 10.03, &helper)?;
        assert!((current.t - 10.05).abs() < 1e-9);
        assert_eq!((current.lines, current.edges), ([-0.5, 0.5], [-4., 3.]));
        assert_eq!(current.outer_probs, [0.1_f32, 0.2].map(f64::from));
        assert_eq!(current.turn_probs, [0.3_f32, 0.6].map(f64::from));
        assert_eq!(current.heading, f64::from(heading[16]));
        assert!(current.model_valid);
        assert_eq!(current.model, Some(Model::Internal));
        assert_eq!(
            current.car.map(|car| (car.drive, car.blinker_lever)),
            Some((true, 2))
        );
        assert_eq!(
            current.control.map(|control| control.lat_active),
            Some(true)
        );
        assert_eq!(
            current.lever,
            Some(Lever {
                direction: 2,
                position: 2
            })
        );
        // carState 70 ms old when read: car, lever and the 65 ms carControl are missing.
        let (stale, _) = frame(reader, &fresh_topics, 10.07, &helper)?;
        assert_eq!((stale.car, stale.control, stale.lever), (None, None, None));
        // Without the Kick's verified lever there is no direction.
        let (unverified, _) = frame(reader, &topics(false)?, 10.03, &helper)?;
        assert!(unverified.car.is_some() && unverified.lever.is_none());
        Ok(())
    }
}
