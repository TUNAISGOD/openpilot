//! Real params and cereal messages behind a recording canvas, for rendering the
//! model overlays of both screens in tests.
use crate::{
    context::{Actions, Context, PrimeStatus, Translations},
    device::{Config, Device},
    params::store::Store,
    services,
    state::{messages::SERVICES, ModelStatus, UiState},
};
use capnp::message::Builder;
use openpilot_cereal::{
    car_capnp::car_state::GearShifter,
    log_capnp::{event, x_y_z_t_data, LongitudinalPersonality},
};
use openpilot_messaging::runtime::SubMaster;
use openpilot_ui_framework::{
    draw::{Draw, ImageDraw, PolygonPaint, RoundedOutline, TextDraw},
    geometry::{Point, Rect},
    multilang::Multilang,
    text::{Font, Measure},
    Error,
};
use std::{
    cell::{Cell, RefCell},
    path::Path,
    rc::Rc,
    sync::Arc,
};

/// What the car is doing. The lead, a second lead behind it and a car on the
/// left are all published together.
#[derive(Clone, Copy)]
pub struct Drive {
    pub gear: GearShifter,
    pub enabled: bool,
    pub v_ego: f32,
    pub t_follow: f32,
    pub desired_distance: f32,
    pub personality: LongitudinalPersonality,
    /// Distance and speed.
    pub lead: Option<(f32, f32)>,
}
impl Default for Drive {
    fn default() -> Self {
        Self {
            gear: GearShifter::Drive,
            enabled: false,
            v_ego: 20.,
            t_follow: 1.5,
            desired_distance: 0.,
            personality: LongitudinalPersonality::Relaxed,
            lead: None,
        }
    }
}

pub struct Rig {
    pub context: Context,
    clock: Rc<Cell<f64>>,
    _root: tempfile::TempDir,
}
impl Rig {
    pub fn new(big: bool) -> Self {
        let root = tempfile::tempdir().unwrap();
        let store = |name: &str| {
            let params = openpilot_params::Params::open(&root.path().join(name), "d").unwrap();
            Rc::new(Store::new(params))
        };
        let (params, memory) = (store("params"), store("memory"));
        params.put_int("ShowRadarInfo", 1).unwrap();
        params.put_bool("IsMetric", true).unwrap();
        // The Tucson NX4's settings: 36 m at 20 m/s in gap 3.
        for (key, value) in [
            ("StopDistanceCarrot", 400),
            ("TFollowGap1", 65),
            ("TFollowGap2", 100),
            ("TFollowGap3", 160),
            ("TFollowGap4", 240),
        ] {
            params.put_int(key, value).unwrap();
        }
        let clock = Rc::new(Cell::new(100.));
        let now = clock.clone();
        let translations = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../openpilot/selfdrive/ui/translations");
        let ui = UiState::new(params.as_ref(), clock.get(), ModelStatus::default()).unwrap();
        let context = Context {
            ui: Rc::new(RefCell::new(ui)),
            messages: Rc::new(RefCell::new(
                SubMaster::detached(&SERVICES, Default::default()).unwrap(),
            )),
            device: Rc::new(RefCell::new(Device::new(Config {
                big,
                pc: true,
                mici: !big,
                target_fps: 20,
            }))),
            params,
            memory,
            translations: Translations::new(Multilang::new(&translations, None).unwrap()),
            prime: Arc::new(PrimeStatus::default()),
            api: services::Api::new(String::new(), root.path().into(), root.path().into()),
            poll_gate: Arc::default(),
            actions: Actions::default(),
            big,
            pc: true,
            device_type: "pc".into(),
            now_monotonic: Rc::new(move || now.get()),
            model_status: Rc::new(|| Ok(ModelStatus::default())),
            now_wall: Rc::new(chrono::Local::now),
            source_root: root.path().into(),
            persist_root: root.path().into(),
            callbacks: Rc::default(),
        };
        Self {
            context,
            clock,
            _root: root,
        }
    }
    pub fn now(&self) -> f64 {
        self.clock.get()
    }
    fn update(&self, packets: &[Vec<u8>]) {
        self.clock.set(self.clock.get() + 0.05);
        let mut messages = self.context.messages.borrow_mut();
        messages.state.update(self.clock.get(), packets).unwrap();
    }
    /// Every topic the overlays read, 50 ms after the previous one.
    pub fn publish(&self, drive: &Drive) {
        self.update(&[
            model(drive),
            radar(drive),
            car(drive),
            plan(drive),
            packet(|event| {
                let mut selfdrive = event.init_selfdrive_state();
                selfdrive.set_enabled(drive.enabled);
                selfdrive.set_personality(drive.personality);
            }),
            packet(|event| {
                let mut params = event.init_car_params();
                params.set_openpilot_longitudinal_control(true);
            }),
            packet(|event| {
                event.init_live_calibration().init_height(1).set(0, 1.22);
            }),
            packet(|event| {
                event.init_lateral_plan();
            }),
            packet(|event| {
                event.init_controls_state();
            }),
            packet(|event| {
                event.init_car_output().init_actuators_output();
            }),
        ]);
    }
    /// A gear change alone, before the next model and radar frames.
    pub fn publish_car(&self, drive: &Drive) {
        self.update(&[car(drive)]);
    }
}

fn packet(fill: impl FnOnce(event::Builder<'_>)) -> Vec<u8> {
    let mut message = Builder::new_default();
    let mut event = message.init_root::<event::Builder<'_>>();
    event.set_valid(true);
    fill(event);
    capnp::serialize::write_message_to_words(&message)
}
fn line(mut line: x_y_z_t_data::Builder<'_>, y: f32) {
    for (index, step) in (0_u8..33).enumerate() {
        let index = u32::try_from(index).unwrap();
        if index == 0 {
            line.reborrow().init_x(33);
            line.reborrow().init_y(33);
            line.reborrow().init_z(33);
        }
        let ratio = f32::from(step) / 32.;
        line.reborrow()
            .get_x()
            .unwrap()
            .set(index, 100. * ratio * ratio);
        line.reborrow().get_y().unwrap().set(index, y);
    }
}
fn model(drive: &Drive) -> Vec<u8> {
    packet(|event| {
        let mut model = event.init_model_v2();
        line(model.reborrow().init_position(), 0.);
        let mut lanes = model.reborrow().init_lane_lines(4);
        for (index, y) in [(0, -5.4), (1, -1.8), (2, 1.8), (3, 5.4)] {
            line(lanes.reborrow().get(index), y);
        }
        let mut probabilities = model.reborrow().init_lane_line_probs(4);
        (0..4).for_each(|index| probabilities.set(index, 0.8));
        let mut edges = model.reborrow().init_road_edges(2);
        for (index, y) in [(0, -7.), (1, 7.)] {
            line(edges.reborrow().get(index), y);
        }
        model.reborrow().init_road_edge_stds(2);
        model.reborrow().init_acceleration().init_x(33);
        if let Some((distance, _)) = drive.lead {
            let mut lead = model.init_leads_v3(1).get(0);
            lead.set_prob(0.9);
            lead.init_x(1).set(0, distance + 1.52);
        }
    })
}
fn radar(drive: &Drive) -> Vec<u8> {
    packet(|event| {
        let mut radar = event.init_radar_state();
        let Some((distance, speed)) = drive.lead else {
            return;
        };
        let mut one = radar.reborrow().init_lead_one();
        one.set_status(true);
        one.set_radar(true);
        one.set_radar_track_id(7);
        one.set_d_rel(distance);
        one.set_v_lead_k(speed);
        let mut two = radar.reborrow().init_lead_two();
        two.set_status(true);
        two.set_radar(true);
        two.set_d_rel(distance + 20.);
        let mut left = radar.init_leads_left(1).get(0);
        left.set_radar(true);
        left.set_d_rel(18.);
        left.set_y_rel(3.5);
        left.set_v_lead_k(10.);
    })
}
fn car(drive: &Drive) -> Vec<u8> {
    packet(|event| {
        let mut car = event.init_car_state();
        car.set_gear_shifter(drive.gear);
        car.set_v_ego(drive.v_ego);
        car.set_v_ego_cluster(drive.v_ego);
    })
}
fn plan(drive: &Drive) -> Vec<u8> {
    packet(|event| {
        let mut plan = event.init_longitudinal_plan();
        plan.set_t_follow(drive.t_follow);
        plan.set_desired_distance(drive.desired_distance);
    })
}

/// Text (without its outline), lines, and the outlines of rounded boxes.
#[derive(Default)]
pub struct Recorder {
    pub texts: Vec<String>,
    pub lines: Vec<(Point, Point, f32)>,
    pub outlines: Vec<u32>,
}
impl Measure for Recorder {
    fn measure_default(&self, text: &str, _: i32) -> Result<i32, Error> {
        Ok(11 * i32::try_from(text.len()).unwrap())
    }
    fn measure(&self, _: Font, _: &str, size: f32, _: f32) -> Point {
        Point { x: size, y: size }
    }
}
impl Draw for Recorder {
    fn text(&mut self, text: TextDraw<'_>) -> Result<(), Error> {
        if self.texts.last().is_none_or(|last| last != text.text) {
            self.texts.push(text.text.into());
        }
        Ok(())
    }
    fn line(&mut self, start: Point, end: Point, thick: f32, _: u32) -> Result<(), Error> {
        self.lines.push((start, end, thick));
        Ok(())
    }
    fn rounded_outline(&mut self, _: Rect, style: RoundedOutline) -> Result<(), Error> {
        self.outlines.push(style.color);
        Ok(())
    }
    fn triangle_strip(&mut self, _: &[Point], _: u32) -> Result<(), Error> {
        Ok(())
    }
    fn shaded_strip(&mut self, _: &[Point], _: PolygonPaint<'_>) -> Result<(), Error> {
        Ok(())
    }
    fn circle(&mut self, _: Point, _: f32, _: u32) -> Result<(), Error> {
        Ok(())
    }
    fn rounded(&mut self, _: Rect, _: f32, _: u32) -> Result<(), Error> {
        Ok(())
    }
    fn border(&mut self, _: Rect, _: f32, _: u32) -> Result<(), Error> {
        Ok(())
    }
    fn image(&mut self, _: ImageDraw) -> Result<(), Error> {
        Ok(())
    }
    fn texture(&mut self, _: bool, _: Rect, _: Point, _: f32) -> Result<(), Error> {
        Ok(())
    }
    fn scissor(&mut self, _: Option<Rect>) -> Result<(), Error> {
        Ok(())
    }
}
