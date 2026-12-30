use crate::{
    curve::ModelPath,
    navigation::v2,
    serv::{
        stock_turn::{Block, Junction, Matched, Observation},
        CarState, CarrotServ, GpsInput, InstructionInput,
    },
    Error,
};
use openpilot_cereal::{
    car_capnp::car_state,
    log_capnp::{event, nav_instruction, LaneChangeDirection, LaneChangeState},
};
use openpilot_messaging::state::State;
use openpilot_navd::{
    geometry::Coordinate,
    stock_turn::{lane_evidence, Candidate, Turn, CITY_AGE_NS, RAMP_AGE_NS},
};

#[path = "bus_v2.rs"]
mod navi;

pub struct Inputs {
    pub car: Option<CarState>,
    pub selfdrive_alive: bool,
    pub distance_traveled: f64,
    pub selfdrive_active: bool,
    pub model: ModelPath,
    pub model_usable: bool,
    pub model_stamp: u64,
    pub gps: GpsInput,
    pub v2: Option<v2::Payload>,
    pub v2_alive: bool,
    pub navd_route: Option<Vec<Coordinate>>,
    pub instruction: Option<InstructionInput>,
    pub x_state: i64,
    pub traffic_state: i64,
    pub network_connected: bool,
    /// preLaneChange side from modelV2.meta: 1 left, 2 right, 0 not waiting.
    pub lane_change_wait: u8,
}

macro_rules! topic {
    ($state:expr,$name:expr,$variant:ident) => {{
        let event::$variant(value) = $state.topic($name)?.event()?.which()? else {
            return Err(Error::Contract("cereal service union"));
        };
        value?
    }};
}

fn text(value: capnp::text::Reader<'_>) -> Result<String, Error> {
    value
        .to_str()
        .map(str::to_owned)
        .map_err(|_| Error::Contract("invalid cereal UTF-8"))
}

// Use the physical point for the whole countdown. A map match is evidence
// of the exit, but switching odometers when the driver takes over causes jumps.
fn fork_distance(
    car: car_state::Reader<'_>,
    now: u64,
    lanes: Option<openpilot_cereal::custom_capnp::noo_aux::Reader<'_>>,
    matched: Option<Junction>,
) -> Option<f64> {
    let side = car.get_vehicle_navi_junction_side();
    let distance = f64::from(car.get_vehicle_navi_fork_distance());
    if !car.get_can_valid()
        || car.get_can_timeout()
        || car.get_gear_shifter() != Ok(car_state::GearShifter::Drive)
        || !car.get_vehicle_navi_curve_road_allowed()
        || car.get_vehicle_navi_junction_type() != 1
        || !matches!(side, 1 | 2)
        || !(0. ..=600.).contains(&distance)
    {
        return None;
    }
    if car.get_vehicle_navi_fork_on_ramp()
        || matched.is_some_and(|j| {
            !j.turn.city && j.turn.side == side && (1. ..=600.).contains(&j.distance)
        })
    {
        return Some(distance);
    }

    // Frwinfo and the control point can disappear in the final metres.
    // A selected, same-side display point and live lane evidence are still
    // required on the mainline. This branch never returns a speed candidate.
    let lanes = lanes?;
    let route = car.get_vehicle_navi_display_route();
    let epoch = route.get_display_start_mono_time();
    let first = route.get_display_turn_mono_time();
    let last = route.get_display_turn_last_mono_time();
    let preview = f64::from(route.get_display_turn_distance());
    if !car.get_vehicle_navi_curve_route_active()
        || car.get_vehicle_navi_curve_route_state() != 1
        || route.get_status() != 2
        || route.get_start_mono_time() == 0
        || route.get_display_status() != 2
        || epoch < route.get_start_mono_time()
        || first < epoch
        || last < first
        || now.checked_sub(last)? > RAMP_AGE_NS
        || route.get_display_city_turn()
        || route.get_display_turn_side() != side
        || !(1. ..=2_000.).contains(&preview)
        || (preview - distance).abs() > 3.
    {
        return None;
    }
    // At <1 m card retires the control point and caps the preview at 1 m.
    // Only the independently measured, unpassed HUD point can show entry.
    if distance >= 1.
        && (!route.get_turn_connectable()
            || route.get_city_turn()
            || route.get_turn_side() != side
            || route.get_turn_mono_time() < epoch
            || now.checked_sub(route.get_turn_mono_time())? > RAMP_AGE_NS
            || f64::from(route.get_turn_distance()) != distance)
    {
        return None;
    }
    let confirmed = side == 2 && !car.get_left_blinker() && lanes.get_exit_signal_epoch() == epoch;
    let ambiguous = lanes.get_map_lane_count() > 1
        && lanes.get_leftmost_confirmed()
        && lanes.get_rightmost_confirmed();
    let signalling = !ambiguous
        && car.get_left_blinker() != car.get_right_blinker()
        && if side == 1 {
            car.get_left_blinker() && lanes.get_leftmost_confirmed()
        } else {
            car.get_right_blinker() && lanes.get_rightmost_confirmed()
        };
    (confirmed || signalling).then_some(distance)
}

pub fn car(reader: car_state::Reader<'_>) -> Result<CarState, Error> {
    Ok(CarState {
        v_ego: f64::from(reader.get_v_ego()),
        a_ego: f64::from(reader.get_a_ego()),
        v_clu_ratio: f64::from(reader.get_v_clu_ratio()),
        v_ego_cluster: f64::from(reader.get_v_ego_cluster()),
        v_cruise: f64::from(reader.get_v_cruise()),
        cruise_speed: f64::from(reader.get_cruise_state()?.get_speed()),
        log_carrot: text(reader.get_log_carrot()?)?,
        speed_limit: f64::from(reader.get_speed_limit()),
        speed_limit_distance: f64::from(reader.get_speed_limit_distance()),
        speed_bump_distance: f64::from(reader.get_speed_bump_distance()),
        school_zone_active: reader.get_school_zone_active(),
        vehicle_navi_active: reader.get_vehicle_navi_active(),
        vehicle_navi_speed: f64::from(reader.get_vehicle_navi_speed()),
        vehicle_navi_section_active: reader.get_vehicle_navi_section_active(),
        vehicle_navi_available: reader.get_vehicle_navi_available(),
        vehicle_navi_curve_distance: f64::from(reader.get_vehicle_navi_curve_distance()),
        vehicle_navi_curve_speed: f64::from(reader.get_vehicle_navi_curve_speed()),
        vehicle_navi_curve_curvature: f64::from(reader.get_vehicle_navi_curve_curvature()),
        vehicle_navi_curve_route_active: reader.get_vehicle_navi_curve_route_active(),
        vehicle_navi_curve_route_state: reader.get_vehicle_navi_curve_route_state(),
        vehicle_navi_curve_target_speed: f64::from(reader.get_vehicle_navi_curve_target_speed()),
        vehicle_navi_curve_is_ramp: reader.get_vehicle_navi_curve_is_ramp(),
        vehicle_navi_ramp_target_speed: f64::from(reader.get_vehicle_navi_ramp_target_speed()),
        vehicle_navi_curve_road_allowed: reader.get_vehicle_navi_curve_road_allowed(),
        vehicle_navi_junction_type: reader.get_vehicle_navi_junction_type(),
        vehicle_navi_junction_side: reader.get_vehicle_navi_junction_side(),
        vehicle_navi_junction_distance: f64::from(reader.get_vehicle_navi_junction_distance()),
        vehicle_navi_junction_lane: reader.get_vehicle_navi_junction_lane(),
        vehicle_navi_fork_distance: None,
        vehicle_navi_frw_info: reader.get_vehicle_navi_frw_info(),
        gas_pressed: reader.get_gas_pressed(),
        brake_pressed: reader.get_brake_pressed(),
        steering_pressed: reader.get_steering_pressed(),
        steering_torque: f64::from(reader.get_steering_torque()),
        steering_angle_deg: f64::from(reader.get_steering_angle_deg()),
        can_valid: reader.get_can_valid(),
        can_timeout: reader.get_can_timeout(),
        left_blindspot: reader.get_left_blindspot(),
        right_blindspot: reader.get_right_blindspot(),
    })
}

pub fn instruction(reader: nav_instruction::Reader<'_>) -> Result<InstructionInput, Error> {
    Ok(InstructionInput {
        distance_remaining: f64::from(reader.get_distance_remaining()),
        time_remaining: f64::from(reader.get_time_remaining()),
        speed_limit: f64::from(reader.get_speed_limit()),
        maneuver_distance: f64::from(reader.get_maneuver_distance()),
        primary_text: text(reader.get_maneuver_primary_text()?)?,
        kind: text(reader.get_maneuver_type()?)?,
        modifier: text(reader.get_maneuver_modifier()?)?,
    })
}
pub fn fallback(state: &State) -> Result<Option<nav_instruction::Reader<'_>>, Error> {
    let topic = state.topic("navInstruction")?;
    if !topic.alive || !topic.valid {
        return Ok(None);
    }
    Ok(Some(topic!(state, "navInstruction", NavInstruction)))
}

// A press that engaged cruise may be released after the first active tick.
// Suppress only its own release, never another press, a brake or a Cancel.
#[derive(Clone, Copy, PartialEq, Eq)]
struct EngagePress {
    turn: Turn,
    button: car_state::button_event::Type,
    at: u64,
}

fn speed_button(
    car: car_state::Reader<'_>,
    now: u64,
    held: &mut Option<EngagePress>,
) -> Result<bool, Block> {
    use car_state::button_event::Type;
    let mut intervention = car.get_cruise_cancel_state();
    for button in car.get_button_events().map_err(|_| Block::Invalid)? {
        match button.get_type() {
            // Hyundai CAN-FD reports RES/+ and SET/- as Accel and Decel.
            // A press is always an intervention here. Only apply_batch can
            // carry its release across an inactive -> active transition.
            Ok(
                kind @ (Type::SetCruise
                | Type::ResumeCruise
                | Type::MainCruise
                | Type::AccelCruise
                | Type::DecelCruise),
            ) => {
                let turn = Candidate::read(car, now).map(|c| c.turn).filter(|t| t.city);
                let previous = held.take();
                if button.get_pressed() {
                    *held = turn.map(|turn| EngagePress {
                        turn,
                        button: kind,
                        at: now,
                    });
                } else if previous.is_some_and(|p| {
                    Some(p.turn) == turn
                        && p.button == kind
                        && now
                            .checked_sub(p.at)
                            .is_some_and(|age| age <= 1_000_000_000)
                }) {
                    continue;
                }
                intervention = true;
            }
            Ok(Type::Cancel | Type::PaddleLeft | Type::PaddleRight) => {
                *held = None;
                intervention = true;
            }
            _ => {}
        }
    }
    Ok(intervention)
}

fn steering_override(car: car_state::Reader<'_>) -> bool {
    car.get_steering_pressed()
        || (car.get_turn_signal_driver_valid() && car.get_turn_signal_driver_direction() != 0)
}

/// carState is 100 Hz, while the owner samples only the latest state at
/// 20 Hz. Keep button edges and short overrides from the intervening frames.
#[derive(Default)]
pub(crate) struct StockInputs {
    pub(crate) speed: bool,
    pub(crate) steering: bool,
    fault: Option<Block>,
    held: Option<EngagePress>,
    speed_turn: Option<Turn>,
    retire: bool,
    steering_turn: Option<Turn>,
}

impl StockInputs {
    pub(crate) fn observe(&mut self, mut bytes: &[u8], serv: &CarrotServ) -> Result<(), Block> {
        let msg = capnp::serialize::read_message_from_flat_slice(&mut bytes, Default::default())
            .map_err(|_| Block::Invalid)?;
        let event = msg
            .get_root::<event::Reader>()
            .map_err(|_| Block::Invalid)?;
        let event::CarState(Ok(car)) = event.which().map_err(|_| Block::Invalid)? else {
            return Err(Block::Invalid);
        };
        if !event.get_valid() || !car.get_can_valid() || car.get_can_timeout() {
            self.fault = Some(Block::Invalid);
            return Ok(());
        }
        // A malformed button list must not hide an independent brake tap.
        let button =
            speed_button(car, event.get_log_mono_time(), &mut self.held).unwrap_or_else(|fault| {
                self.fault = Some(fault);
                false
            });
        let priority = car.get_brake_pressed() || button;
        let speed = priority || car.get_gas_pressed();
        let steering = steering_override(car);
        if speed || steering {
            let candidate = Candidate::read(car, event.get_log_mono_time());
            let turn = candidate.map(|c| c.turn);
            if speed {
                // Check every frame. A later gas sample must not downgrade a
                // button, a brake tap, or an override inside braking range.
                if turn.is_some() && self.speed_turn.is_some() && turn != self.speed_turn {
                    // A queued edge for the previous instruction cannot
                    // retire a distant gas-only sample on its successor.
                    self.retire = false;
                }
                // Gas can already be held when the first candidate appears
                // within this batch. Only classify it against its own turn.
                self.retire |= priority
                    || candidate.is_some_and(|c| {
                        !serv.distant_stock_gas(
                            c,
                            f64::from(car.get_v_ego()),
                            f64::from(car.get_v_clu_ratio()),
                        )
                    });
                self.speed = true;
                self.speed_turn = turn.or(self.speed_turn);
            }
            if steering && turn.is_none_or(|t| t.city) {
                self.steering = true;
                self.steering_turn = turn.or(self.steering_turn);
            }
        }
        Ok(())
    }

    pub(crate) fn apply(self, serv: &mut CarrotServ, mut observation: Observation) -> Observation {
        use Block::*;
        let mode = serv.settings.stock_atc_mode;
        let current = observation.ok().map(|m| m.junction.turn);
        let ramp = current.or(self.speed_turn).is_some_and(|turn| !turn.city);
        // A brake tap can also disengage longitudinal control on this tick.
        // Ramp speed control is independent of the city ATC setting.
        if !serv.settings.vehicle_route_drive
            || matches!(observation, Err(RouteOff | External | NonCity | NoRoute))
            || (!ramp && mode == 0)
        {
            return observation;
        }
        // Inactive is also the last sample before engagement. Only the
        // falling edge of this same active approach can cancel it here.
        if !ramp && matches!(observation, Err(Inactive)) {
            if let Some(turn) = self
                .speed_turn
                .filter(|&turn| self.retire && serv.tracking_stock_city(turn))
            {
                serv.cancel_stock_turn(turn, false);
            }
            return observation;
        }
        let same = |turn: Option<Turn>| turn.zip(current).is_none_or(|(a, b)| a == b);
        // If the whole burst lacked a candidate, retain the existing
        // Driver fallback for a previously matched turn or ramp.
        if self.speed && (self.retire || self.speed_turn.is_none()) && same(self.speed_turn) {
            if let Some(turn) = self.speed_turn {
                serv.cancel_stock_turn(turn, false);
            }
            return Err(Driver);
        }
        if self.steering && !ramp && matches!(mode, 1 | 2) && same(self.steering_turn) {
            if let Some(turn) = self.steering_turn {
                serv.cancel_stock_turn(turn, true);
            }
            match &mut observation {
                Ok(matched) => matched.turn_block = Some(Driver),
                Err(NoTurn(_)) => return Err(Driver),
                _ => {}
            }
        }
        if let Some(fault) = self.fault {
            return Err(fault);
        }
        if self.speed && same(self.speed_turn) {
            return Err(Accelerating);
        }
        observation
    }
}

#[derive(Default)]
pub(super) struct StockDriver {
    queue: Option<openpilot_msgq::MultiSubscriber>,
    packet: Vec<u8>,
    held: Option<EngagePress>,
}

impl StockDriver {
    fn drain(&mut self, serv: &CarrotServ) -> Result<StockInputs, Block> {
        if self.queue.is_none() {
            let service =
                openpilot_messaging::services::lookup("carState").ok_or(Block::Invalid)?;
            self.queue = Some(
                openpilot_msgq::MultiSubscriber::queued_for_runtime(&[
                    openpilot_msgq::Subscription {
                        endpoint: service.name,
                        capacity: service.queue_size,
                        polled: true,
                    },
                ])
                .map_err(|_| Block::Invalid)?,
            );
            // The reader starts at the writer's current position, so the
            // preceding interval is unknown. Wait for a full sampled tick.
            return Err(Block::Stale);
        }
        let queue = self.queue.as_mut().ok_or(Block::Invalid)?;
        let mut batch = StockInputs {
            held: self.held,
            ..Default::default()
        };
        // Normally five frames. Bound work after a stall and reject the
        // observation while the queue catches up.
        for _ in 0..32 {
            if !queue
                .receive_one_into(0, &mut self.packet)
                .map_err(|_| Block::Invalid)?
            {
                return Ok(batch);
            }
            if batch.observe(&self.packet, serv).is_err() {
                batch.fault = Some(Block::Invalid);
            }
        }
        // Reject this stale interval without discarding an override already read.
        batch.fault = Some(Block::Stale);
        Ok(batch)
    }

    pub(super) fn guard(
        &mut self,
        serv: &mut CarrotServ,
        onroad: bool,
        junction: Observation,
    ) -> Observation {
        if !onroad || !serv.settings.vehicle_route_drive {
            self.queue = None;
            self.held = None;
            return junction;
        }
        let batch = self.drain(serv);
        if (serv.settings.stock_atc_mode == 0 && junction.is_ok_and(|m| m.junction.turn.city))
            || matches!(
                junction,
                Err(Block::RouteOff | Block::External | Block::NonCity | Block::NoRoute)
            )
        {
            self.held = None;
            return junction;
        }
        self.apply_batch(serv, batch?, junction)
    }

    fn apply_batch(
        &mut self,
        serv: &mut CarrotServ,
        batch: StockInputs,
        junction: Observation,
    ) -> Observation {
        self.held = batch.held.filter(|p| {
            batch.fault.is_none()
                && (self.held == Some(*p)
                    || (matches!(junction, Err(Block::Inactive))
                        && !serv.tracking_stock_city(p.turn)))
        });
        batch.apply(serv, junction)
    }

    pub(super) fn stock_junction(&self, state: &State, now: f64, mode: u8) -> Observation {
        read_stock_junction(state, now, mode, self.held)
    }
}

fn read_stock_junction(
    state: &State,
    now: f64,
    mode: u8,
    mut held: Option<EngagePress>,
) -> Observation {
    use Block::*;
    // Do not reuse the last 800 ms match while mapsd withdraws it.
    if fallback(state)
        .map_err(|_| Invalid)?
        .is_some_and(|nav| !openpilot_navd::external::speed_limit_only(nav))
    {
        return Err(External);
    }
    let fresh = |name: &str, age| {
        let topic = state.topic(name).map_err(|_| Invalid)?;
        if !topic.seen || !(0. ..=age).contains(&(now - topic.receive_time)) {
            return Err(Stale);
        }
        if !topic.valid {
            return Err(Invalid);
        }
        Ok(topic)
    };
    if let Ok(topic) = fresh("carrotNavi", 1.) {
        let event = topic.event().map_err(|_| Invalid)?;
        let event::CarrotNavi(Ok(nav)) = event.which().map_err(|_| Invalid)? else {
            return Err(Invalid);
        };
        if openpilot_navd::external::v2_route_claim(nav, now).map_err(|_| Invalid)? {
            return Err(External);
        }
    }
    let car_state = fresh("carState", 0.25)?.event().map_err(|_| Invalid)?;
    let control = fresh("carControl", 0.25)?.event().map_err(|_| Invalid)?;
    let event::CarState(Ok(car)) = car_state.which().map_err(|_| Invalid)? else {
        return Err(Invalid);
    };
    let event::CarControl(Ok(control)) = control.which().map_err(|_| Invalid)? else {
        return Err(Invalid);
    };
    if car.get_gas_pressed() || car.get_brake_pressed() {
        return Err(Driver);
    }
    if !control.get_long_active() {
        return Err(Inactive);
    }
    let now_ns = (now * 1e9) as u64;
    let route = car.get_vehicle_navi_display_route();
    let city = route.get_city_turn() || route.get_turn_mono_time() == 0;
    if mode != 0 && city {
        if car.get_navi_motorway() || car.get_vehicle_navi_curve_road_allowed() {
            return Err(NonCity);
        }
        if car.get_vehicle_sensors_invalid() {
            return Err(Invalid);
        }
        if speed_button(car, car_state.get_log_mono_time(), &mut held)? {
            return Err(Driver);
        }
    }
    // Lateral health only gates the turn. Keep the verified speed profile
    // through a steering override or latActive transition.
    let turn_block = if city && matches!(mode, 1 | 2) {
        if car.get_steer_fault_permanent() || car.get_steer_fault_temporary() {
            Some(Invalid)
        } else if steering_override(car) {
            Some(Driver)
        } else if !control.get_lat_active() {
            Some(Inactive)
        } else {
            None
        }
    } else {
        None
    };
    let candidate = Candidate::read(car, now_ns).ok_or_else(|| {
        if !car.get_can_valid()
            || car.get_can_timeout()
            || car.get_gear_shifter() != Ok(car_state::GearShifter::Drive)
        {
            Invalid
        } else if route.get_status() != 2 || route.get_start_mono_time() == 0 {
            NoRoute
        } else if route.get_turn_mono_time() == 0
            && route.get_turn_side() == 0
            && route.get_turn_distance() == 0.
        {
            turn_block.unwrap_or(NoTurn(route.get_start_mono_time()))
        } else if now_ns
            .checked_sub(route.get_turn_mono_time())
            .is_none_or(|age| age > if city { CITY_AGE_NS } else { RAMP_AGE_NS })
        {
            Stale
        } else {
            Invalid
        }
    })?;
    let lanes = state
        .topic("nooAux")
        .ok()
        .filter(|t| t.seen)
        .and_then(|t| t.event().ok())
        .and_then(|e| lane_evidence(e, now_ns));
    if !candidate.turn.city && speed_button(car, car_state.get_log_mono_time(), &mut held)? {
        return Err(Driver);
    }
    if !candidate.allows_speed(car, lanes) {
        // Missing exit evidence can recover. It is not a driver cancellation.
        return Err(if candidate.turn.city { Driver } else { NoMatch });
    }
    Ok(Matched {
        junction: map_junction(state, now, candidate)?,
        turn_block,
    })
}

fn map_junction(state: &State, now: f64, candidate: Candidate) -> Result<Junction, Block> {
    use Block::*;
    let topic = state.topic("mapRenderState").map_err(|_| Invalid)?;
    if !topic.seen || !(0. ..=0.8).contains(&(now - topic.receive_time)) {
        return Err(Stale);
    }
    if !topic.valid {
        return Err(NoMatch);
    }
    let now_ns = (now * 1e9) as u64;
    let event = topic.event().map_err(|_| Invalid)?;
    let observed = event.get_log_mono_time();
    if observed < candidate.turn.stamp || now_ns.checked_sub(observed).ok_or(Stale)? > 800_000_000 {
        return Err(Stale);
    }
    let event::MapRenderState(Ok(map)) = event.which().map_err(|_| Invalid)? else {
        return Err(Invalid);
    };
    let matched = map.get_stock_junction();
    let turn = Turn {
        epoch: matched.get_route_start_mono_time(),
        stamp: matched.get_turn_mono_time(),
        side: matched.get_side(),
        city: matched.get_city_turn(),
    };
    let distance = candidate
        .remaining_with_lead(
            turn,
            f64::from(matched.get_distance()),
            f64::from(matched.get_stock_distance()),
            matched.get_proven_city_lead(),
        )
        .ok_or(NoMatch)?;
    Ok(Junction { turn, distance })
}

fn display_fork(state: &State, car: car_state::Reader<'_>, now: f64) -> Option<f64> {
    let now_ns = (now * 1e9) as u64;
    let lanes = state
        .topic("nooAux")
        .ok()
        .filter(|t| t.seen)
        .and_then(|t| t.event().ok())
        .and_then(|e| lane_evidence(e, now_ns));
    let matched = Candidate::read(car, now_ns)
        .filter(|candidate| !candidate.turn.city)
        .and_then(|candidate| map_junction(state, now, candidate).ok());
    fork_distance(car, now_ns, lanes, matched)
}

pub fn read(state: &State, gps_service: &str, now: f64) -> Result<Inputs, Error> {
    let car_topic = state.topic("carState")?;
    let car = if car_topic.alive {
        let reader = topic!(state, "carState", CarState);
        let mut sample = car(reader)?;
        sample.can_valid &= car_topic.valid;
        if sample.vehicle_navi_junction_type == 1 && car_topic.fresh(now, 0.25) {
            sample.vehicle_navi_fork_distance = display_fork(state, reader, now);
        }
        Some(sample)
    } else {
        None
    };
    let selfdrive_topic = state.topic("selfdriveState")?;
    let selfdrive_alive = selfdrive_topic.alive && selfdrive_topic.valid;
    let selfdrive = topic!(state, "selfdriveState", SelfdriveState);
    let model = topic!(state, "modelV2", ModelV2);
    let model_topic = state.topic("modelV2")?;
    let model_usable = car_topic.alive && car_topic.valid && model_topic.alive && model_topic.valid;
    let meta = model.get_meta()?;
    let lane_change_wait = if model_usable
        && meta.get_lane_change_state().ok() == Some(LaneChangeState::PreLaneChange)
    {
        match meta.get_lane_change_direction().ok() {
            Some(LaneChangeDirection::Left) => 1,
            Some(LaneChangeDirection::Right) => 2,
            _ => 0,
        }
    } else {
        0
    };
    let xyz = model.get_position()?;
    let model_path = ModelPath {
        x: xyz.get_x()?.iter().map(f64::from).collect(),
        y: xyz.get_y()?.iter().map(f64::from).collect(),
        z: xyz.get_z()?.iter().map(f64::from).collect(),
        velocity: model
            .get_velocity()?
            .get_x()?
            .iter()
            .map(f64::from)
            .collect(),
        yaw_rate: model
            .get_orientation_rate()?
            .get_z()?
            .iter()
            .map(f64::from)
            .collect(),
    };
    let gps = if gps_service == "gpsLocationExternal" {
        topic!(state, gps_service, GpsLocationExternal)
    } else {
        topic!(state, gps_service, GpsLocation)
    };
    let gps_topic = state.topic(gps_service)?;
    let vehicle = topic!(state, "carState", CarState).get_vehicle_gps()?;
    let gps = GpsInput {
        gps_alive: gps_topic.alive,
        gps_valid: gps_topic.valid,
        gps_received: gps_topic.receive_time,
        gps_speed: f64::from(gps.get_speed()),
        car_valid: car_topic.alive && car_topic.valid,
        vehicle_valid: vehicle.get_valid(),
        vehicle_latitude: vehicle.get_latitude(),
        vehicle_longitude: vehicle.get_longitude(),
        vehicle_stamp: vehicle.get_sample_mono_time() as f64 / 1e9,
        vehicle_heading: vehicle
            .get_heading_valid()
            .then(|| f64::from(vehicle.get_heading_deg())),
        car_updated: car_topic.updated,
        control_updated: state.topic("carControl")?.updated,
        gps_updated: state.topic(gps_service)?.updated,
        has_fix: gps.get_has_fix(),
        bearing_deg: f64::from(gps.get_bearing_deg()),
        latitude: gps.get_latitude(),
        longitude: gps.get_longitude(),
    };
    let navi_topic = state.topic("carrotNavi")?;
    let v2_alive = navi_topic.alive && navi_topic.valid;
    let v2 = if v2_alive && navi_topic.updated {
        Some(navi::read(topic!(state, "carrotNavi", CarrotNavi))?)
    } else {
        None
    };
    let navd_route = if state.topic("navRouteNavd")?.updated {
        Some(
            topic!(state, "navRouteNavd", NavRouteNavd)
                .get_coordinates()?
                .iter()
                .map(|p| Coordinate::new(f64::from(p.get_latitude()), f64::from(p.get_longitude())))
                .collect(),
        )
    } else {
        None
    };
    let instruction = fallback(state)?.map(instruction).transpose()?;
    let plan_topic = state.topic("longitudinalPlan")?;
    let plan = topic!(state, "longitudinalPlan", LongitudinalPlan);
    let device = topic!(state, "deviceState", DeviceState);
    Ok(Inputs {
        car,
        selfdrive_alive,
        distance_traveled: f64::from(selfdrive.get_distance_traveled()),
        selfdrive_active: selfdrive_alive && selfdrive.get_active(),
        model: model_path,
        model_usable,
        model_stamp: model_topic.log_mono_time,
        gps,
        v2,
        v2_alive,
        navd_route,
        instruction,
        x_state: if plan_topic.alive {
            i64::from(plan.get_x_state())
        } else {
            0
        },
        traffic_state: if plan_topic.alive {
            i64::from(plan.get_traffic_state())
        } else {
            0
        },
        network_connected: device.get_network_type()?
            != openpilot_cereal::log_capnp::device_state::NetworkType::None,
        lane_change_wait,
    })
}

#[cfg(test)]
mod stock_tests {
    use super::*;
    use crate::serv::{settings::Settings, TickInput};
    use car_state::button_event::Type;
    use openpilot_messaging::state::Options;
    use Block::*;

    fn stock_junction(state: &State, now: f64, mode: u8) -> Observation {
        StockDriver::default().stock_junction(state, now, mode)
    }

    fn frame(fill: impl FnOnce(event::Builder<'_>)) -> Vec<u8> {
        let mut msg = capnp::message::Builder::new_default();
        let mut e = msg.init_root::<event::Builder>();
        e.set_valid(true);
        e.set_log_mono_time(10_000_000_000);
        fill(e);
        capnp::serialize::write_message_to_words(&msg)
    }

    fn setup(mode: u8) -> Result<(CarrotServ, TickInput), Error> {
        let root = tempfile::tempdir()?;
        let params = openpilot_params::Params::open(root.path(), "d")?;
        params.put("AutoCurveSpeedLowerLimit", b"30")?;
        let mut settings = Settings::read(&params)?;
        settings.stock_atc_mode = mode;
        settings.vehicle_route_drive = true;
        settings.deceleration = 1.35;
        settings.road_limit_offset = -1.;
        let input = TickInput {
            now: 10.,
            car: Some(CarState {
                can_valid: true,
                v_ego: 16.,
                v_cruise: 80.,
                ..Default::default()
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
        Ok((CarrotServ::new(settings), input))
    }

    fn city_edge(
        distance: f32,
        speed: f32,
        change: impl FnOnce(car_state::Builder<'_>),
    ) -> Vec<u8> {
        frame(|e| {
            let mut car = e.init_car_state();
            car.set_can_valid(true);
            car.set_gear_shifter(car_state::GearShifter::Drive);
            car.set_vehicle_navi_map_turn_side(2);
            car.set_v_ego(speed);
            car.set_v_clu_ratio(1.);
            let mut route = car.reborrow().init_vehicle_navi_display_route();
            route.set_status(2);
            route.set_start_mono_time(100);
            route.set_turn_mono_time(200);
            route.set_turn_side(2);
            route.set_city_turn(true);
            route.set_turn_distance(distance);
            change(car);
        })
    }

    #[test]
    fn distant_gas_pauses_only_until_release_but_the_s06_cruise_edge_retires() -> Result<(), Error>
    {
        let (mut serv, mut input) = setup(2)?;
        serv.settings.stock_atc_turn_speed = 25.;
        serv.settings.stock_atc_turn_end = 2.;
        let mut j = Junction {
            turn: Turn {
                epoch: 100,
                stamp: 200,
                side: 2,
                city: true,
            },
            distance: 197.5,
        };
        input.car.as_mut().unwrap().v_ego = 7.;
        serv.tick_with_stock_junction(input.clone(), Some(j));
        let mut actual = serv.clone();
        let mut batch = StockInputs::default();
        batch
            .observe(
                &city_edge(211.4, 7., |c| {
                    c.init_button_events(1).get(0).set_type(Type::AccelCruise)
                }),
                &actual,
            )
            .unwrap();
        batch
            .observe(&city_edge(210., 7., |_| {}), &actual)
            .unwrap();
        assert_eq!(batch.apply(&mut actual, Err(NoMatch)).unwrap_err(), Driver);
        for stock in [207., 175., 150., 118.] {
            input.now += 0.05;
            input.car.as_mut().unwrap().gas_pressed = true;
            for s in [&mut serv, &mut actual] {
                let mut batch = StockInputs::default();
                batch
                    .observe(&city_edge(stock, 9.2, |mut c| c.set_gas_pressed(true)), s)
                    .unwrap();
                let obs = batch.apply(s, Err(Driver));
                let d = s.tick_with_stock_observation(input.clone(), obs);
                assert_ne!(d.source, "stock_turn");
            }
        }
        input.car.as_mut().unwrap().gas_pressed = false;
        input.car.as_mut().unwrap().v_ego = 10.;
        input.now += 0.1;
        j.distance = 32.;
        assert_eq!(
            serv.tick_with_stock_junction(input.clone(), Some(j)).source,
            "stock_turn"
        );
        assert_eq!(
            actual
                .tick_with_stock_junction(input, Some(j))
                .stock_atc_status,
            "driver"
        );
        Ok(())
    }

    #[test]
    fn gas_held_before_the_first_city_candidate_cannot_retire_it() -> Result<(), Error> {
        let (mut serv, mut input) = setup(2)?;
        let mut batch = StockInputs::default();
        for distance in [0., 0., 0., 177.6, 177.5] {
            batch
                .observe(
                    &city_edge(distance, 9.5, |mut c| c.set_gas_pressed(true)),
                    &serv,
                )
                .unwrap();
        }
        assert_eq!(batch.apply(&mut serv, Err(Inactive)).unwrap_err(), Inactive);
        input.now += 0.05;
        let j = Junction {
            turn: Turn {
                epoch: 100,
                stamp: 200,
                side: 2,
                city: true,
            },
            distance: 25.,
        };
        assert_eq!(
            serv.tick_with_stock_junction(input, Some(j)).source,
            "stock_turn"
        );
        Ok(())
    }

    #[test]
    fn inactive_braking_and_cruise_engagement_leave_the_city_turn_available() -> Result<(), Error> {
        let (serv, input) = setup(2)?;
        for button in [
            Type::SetCruise,
            Type::ResumeCruise,
            Type::MainCruise,
            Type::AccelCruise,
            Type::DecelCruise,
        ] {
            let (mut publisher, mut driver) = driver_queue()?;
            let mut s = serv.clone();
            let mut next = input.clone();
            for i in 0..4 {
                let bytes = city_edge(180.9, 0., |mut c| match i {
                    0 | 1 => c.set_brake_pressed(true),
                    3 => {
                        let mut edge = c.init_button_events(1).get(0);
                        edge.set_type(button);
                        edge.set_pressed(true);
                    }
                    _ => {}
                });
                publisher.send(&bytes).unwrap();
                let obs = driver.guard(&mut s, true, Err(Inactive));
                assert_eq!(
                    s.tick_with_stock_observation(next.clone(), obs)
                        .stock_atc_status,
                    "inactive"
                );
                next.now += 0.05;
            }
            // Both the latest-state reader and the queued reader see the
            // release on the first active tick. A second press is a veto.
            let mut state = State::new(
                &["carState", "carControl", "mapRenderState", "navInstruction"],
                Options::default(),
            )?;
            for pressed in [false, true] {
                let bytes = city_edge(180., 8., |c| {
                    let mut edge = c.init_button_events(1).get(0);
                    edge.set_type(button);
                    edge.set_pressed(pressed);
                });
                publisher.send(&bytes).unwrap();
                let control = frame(|e| {
                    let mut cc = e.init_car_control();
                    cc.set_long_active(true);
                    cc.set_lat_active(true);
                });
                let map = frame(|e| {
                    let mut j = e.init_map_render_state().init_stock_junction();
                    j.set_route_start_mono_time(100);
                    j.set_turn_mono_time(200);
                    j.set_side(2);
                    j.set_city_turn(true);
                    j.set_stock_distance(180.);
                    j.set_distance(175.);
                });
                state.update(next.now, &[bytes, control, map])?;
                let matched = driver.stock_junction(&state, next.now, 2);
                let obs = driver.guard(&mut s, true, matched);
                let result = s.tick_with_stock_observation(next.clone(), obs);
                assert_eq!(
                    result.stock_atc_status,
                    if pressed { "driver" } else { "approach" }
                );
                next.now += 0.05;
                if !pressed {
                    let mut approaching = s.clone();
                    let near = Junction {
                        distance: 25.,
                        ..obs.unwrap().junction
                    };
                    approaching.tick_with_stock_observation(next.clone(), Err(NoMatch));
                    assert_eq!(
                        approaching
                            .tick_with_stock_junction(next.clone(), Some(near))
                            .source,
                        "stock_turn"
                    );
                }
            }
        }
        Ok(())
    }

    #[test]
    fn canfd_engage_release_is_unique_and_bound_to_the_button_turn_and_second() {
        for kind in [Type::AccelCruise, Type::DecelCruise] {
            let event = |button, pressed, stamp, at, held: &mut Option<EngagePress>| {
                let bytes = city_edge(84.2, 6., |mut c| {
                    c.reborrow()
                        .get_vehicle_navi_display_route()
                        .set_turn_mono_time(stamp);
                    let mut edge = c.init_button_events(1).get(0);
                    edge.set_type(button);
                    edge.set_pressed(pressed);
                });
                let msg = capnp::serialize::read_message(&bytes[..], Default::default()).unwrap();
                let event::CarState(Ok(car)) =
                    msg.get_root::<event::Reader>().unwrap().which().unwrap()
                else {
                    panic!()
                };
                speed_button(car, at, held).unwrap()
            };
            let at = 10_000_000_000;
            let mut held = None;
            assert!(event(kind, true, 200, at, &mut held));
            let pressed = held;
            assert!(!event(kind, false, 200, at + 1_000_000_000, &mut held));
            assert!(event(kind, false, 200, at + 1_000_000_000, &mut held));
            for (button, stamp, release) in [
                (Type::MainCruise, 200, at),
                (kind, 201, at),
                (kind, 200, at - 1),
                (kind, 200, at + 1_000_000_001),
            ] {
                held = pressed;
                assert!(event(button, false, stamp, release, &mut held));
                assert!(held.is_none());
            }
        }
    }

    #[test]
    fn disengagement_retires_only_the_current_active_approach() -> Result<(), Error> {
        let (mut serv, mut input) = setup(2)?;
        let j = Junction {
            turn: Turn {
                epoch: 100,
                stamp: 200,
                side: 2,
                city: true,
            },
            distance: 25.,
        };
        assert_eq!(
            serv.tick_with_stock_junction(input.clone(), Some(j)).source,
            "stock_turn"
        );
        let brake = |s: &mut CarrotServ, stamp| {
            let mut b = StockInputs::default();
            b.observe(
                &city_edge(45., 8., |mut c| {
                    c.set_brake_pressed(true);
                    c.get_vehicle_navi_display_route().set_turn_mono_time(stamp);
                }),
                s,
            )
            .unwrap();
            b.apply(s, Err(Inactive))
        };
        let mut gap = serv.clone();
        input.now += 0.05;
        gap.tick_with_stock_observation(input.clone(), Err(NoMatch));
        let obs = brake(&mut gap, j.turn.stamp);
        gap.tick_with_stock_observation(input.clone(), obs);
        assert_eq!(
            gap.tick_with_stock_junction(input.clone(), Some(j))
                .stock_atc_status,
            "driver"
        );

        // A past start is not evidence of an active-to-inactive transition.
        serv.tick_with_stock_observation(input.clone(), Err(Inactive));
        let obs = brake(&mut serv, j.turn.stamp);
        serv.tick_with_stock_observation(input.clone(), obs);
        assert_eq!(
            serv.tick_with_stock_junction(input.clone(), Some(j)).source,
            "stock_turn"
        );
        let obs = brake(&mut serv, 201);
        serv.tick_with_stock_observation(input.clone(), obs);
        let next = Junction {
            turn: Turn {
                stamp: 201,
                ..j.turn
            },
            ..j
        };
        assert_eq!(
            serv.tick_with_stock_junction(input, Some(next)).source,
            "stock_turn"
        );
        Ok(())
    }

    #[test]
    fn distant_gas_reserves_the_closest_city_match_and_never_masks_a_queue_fault(
    ) -> Result<(), Error> {
        let (mut s, _) = setup(2)?;
        s.settings.stock_atc_turn_speed = 25.;
        s.settings.stock_atc_turn_end = 2.;
        for (distance, fault, reason) in [
            (69., None, Driver),
            (71., None, Accelerating),
            (200., Some(Stale), Stale),
            (200., Some(Invalid), Invalid),
        ] {
            let mut serv = s.clone();
            let mut batch = StockInputs {
                fault,
                ..Default::default()
            };
            batch
                .observe(
                    &city_edge(distance, 7., |mut c| c.set_gas_pressed(true)),
                    &serv,
                )
                .unwrap();
            assert_eq!(batch.apply(&mut serv, Err(NoMatch)).unwrap_err(), reason);
        }
        Ok(())
    }

    #[test]
    fn city_priority_edges_survive_gaps_inactive_ticks_and_later_gas() -> Result<(), Error> {
        let (serv, mut input) = setup(2)?;
        let j = Junction {
            turn: Turn {
                epoch: 100,
                stamp: 200,
                side: 2,
                city: true,
            },
            distance: 25.,
        };
        input.now += 0.05;
        for button in [
            None,
            Some(Type::MainCruise),
            Some(Type::Cancel),
            Some(Type::AccelCruise),
            Some(Type::DecelCruise),
            Some(Type::ResumeCruise),
            Some(Type::SetCruise),
        ] {
            let mut s = serv.clone();
            let mut previous = input.clone();
            previous.now -= 0.05;
            let far = Junction {
                distance: 190.,
                ..j
            };
            assert_eq!(
                s.tick_with_stock_junction(previous, Some(far))
                    .stock_atc_status,
                "approach"
            );
            let mut batch = StockInputs::default();
            for i in 0..5 {
                batch
                    .observe(
                        &city_edge(207., 8., |mut c| match i {
                            1 => {
                                if let Some(kind) = button {
                                    let mut edge = c.init_button_events(1).get(0);
                                    edge.set_type(kind);
                                    edge.set_pressed(true);
                                } else {
                                    c.set_brake_pressed(true)
                                }
                            }
                            2 => c.set_gas_pressed(true),
                            _ => {}
                        }),
                        &s,
                    )
                    .unwrap();
            }
            let obs = batch.apply(&mut s, Err(Inactive));
            assert_eq!(obs.unwrap_err(), Inactive);
            s.tick_with_stock_observation(input.clone(), obs);
            assert_eq!(
                s.tick_with_stock_junction(input.clone(), Some(j))
                    .stock_atc_status,
                "driver"
            );
            let next = Junction {
                turn: Turn {
                    epoch: 300,
                    stamp: 400,
                    ..j.turn
                },
                ..j
            };
            assert_eq!(
                s.tick_with_stock_junction(input.clone(), Some(next)).source,
                "stock_turn"
            );
        }
        for (started, distance, speed) in [(true, 207., 7.), (false, 55., 7.), (false, 140., 19.)] {
            let mut s = serv.clone();
            if started {
                assert_eq!(
                    s.tick_with_stock_junction(input.clone(), Some(j)).source,
                    "stock_turn"
                );
                s.tick_with_stock_observation(input.clone(), Err(Stale));
            }
            let mut batch = StockInputs::default();
            batch
                .observe(
                    &city_edge(distance, speed, |mut c| c.set_gas_pressed(true)),
                    &s,
                )
                .unwrap();
            assert_eq!(batch.apply(&mut s, Err(NoMatch)).unwrap_err(), Driver);
            assert_eq!(
                s.tick_with_stock_junction(input.clone(), Some(j))
                    .stock_atc_status,
                "driver"
            );
        }
        Ok(())
    }

    #[test]
    fn stock_driver_keeps_a_single_edge_between_latest_samples() -> Result<(), Error> {
        let (mut serv, input) = setup(2)?;
        let mut j = Junction {
            turn: Turn {
                epoch: 100,
                stamp: 200,
                side: 1,
                city: true,
            },
            distance: 26.,
        };
        let city = Matched {
            junction: j,
            turn_block: None,
        };
        let matched = Ok(city);
        let initial = serv.clone();
        let batch = |change: fn(car_state::Builder<'_>)| {
            let mut batch = StockInputs::default();
            for i in 0..5 {
                let packet = frame(|mut e| {
                    e.set_log_mono_time(9_960_000_000 + i * 10_000_000);
                    let mut c = e.init_car_state();
                    c.set_can_valid(true);
                    c.set_gear_shifter(car_state::GearShifter::Drive);
                    c.set_vehicle_navi_map_turn_side(1);
                    c.set_v_cruise(78. + i as f32);
                    let mut route = c.reborrow().init_vehicle_navi_display_route();
                    route.set_status(2);
                    route.set_start_mono_time(100);
                    route.set_turn_mono_time(200);
                    route.set_turn_side(1);
                    route.set_city_turn(true);
                    route.set_turn_distance(26.);
                    if i == 1 {
                        change(c);
                    }
                });
                batch.observe(&packet, &initial).unwrap();
            }
            batch
        };
        let automatic = batch(|_| {});
        assert!(!automatic.speed && !automatic.steering);
        assert!(automatic
            .apply(&mut serv, matched)
            .unwrap()
            .turn_block
            .is_none());
        let edge = || batch(|c| c.init_button_events(1).get(0).set_type(Type::AccelCruise));
        assert!(edge().speed);
        let mut original = serv.clone();
        original.settings.stock_atc_mode = 0;
        assert!(edge().apply(&mut original, matched).is_ok());
        // A queued edge for the old city turn must not retire a new ramp.
        let mut ramp = city;
        ramp.junction.turn.city = false;
        assert!(edge().apply(&mut serv, Ok(ramp)).is_ok());
        let mut steering = serv.clone();
        let short = batch(|mut c| c.set_steering_pressed(true));
        assert!(short.steering && !short.speed);
        let o = short.apply(&mut steering, matched);
        let d = steering.tick_with_stock_observation(input.clone(), o);
        assert_eq!(d.stock_atc_status, "driver_speed");
        assert_eq!(d.source, "stock_turn");
        assert!(d.stock_atc_turn.is_none());
        // A tap during a map gap cancels the same OEM turn even if the
        // match is first published after both the press and release.
        assert_eq!(edge().apply(&mut serv, Err(NoMatch)).unwrap_err(), Driver);
        let d = serv.tick_with_stock_junction(input.clone(), Some(j));
        assert_eq!(d.stock_atc_status, "driver");
        assert!(d.stock_atc_turn.is_none());
        assert_ne!(d.source, "stock_turn");
        j.turn.stamp += 1;
        let d = serv.tick_with_stock_junction(input, Some(j));
        assert!(d.stock_atc_turn.is_some());
        Ok(())
    }

    fn ramp_frame(i: u64, change: &dyn Fn(car_state::Builder<'_>)) -> Vec<u8> {
        frame(|mut e| {
            e.set_log_mono_time(9_960_000_000 + i * 10_000_000);
            let mut c = e.init_car_state();
            c.set_can_valid(true);
            c.set_gear_shifter(car_state::GearShifter::Drive);
            c.set_v_ego(25.);
            c.set_v_cruise(110.);
            c.set_vehicle_navi_curve_route_active(true);
            c.set_vehicle_navi_curve_route_state(1);
            c.set_vehicle_navi_curve_road_allowed(true);
            c.set_vehicle_navi_junction_type(1);
            c.set_vehicle_navi_junction_side(2);
            c.set_vehicle_navi_junction_distance(80.);
            c.set_vehicle_navi_fork_distance(80.);
            c.set_vehicle_navi_frw_info(2);
            let mut r = c.reborrow().init_vehicle_navi_display_route();
            r.set_status(2);
            r.set_start_mono_time(100);
            r.set_turn_mono_time(200);
            r.set_turn_side(2);
            r.set_turn_distance(80.);
            r.set_display_status(2);
            r.set_display_start_mono_time(100);
            r.set_display_turn_side(2);
            r.set_display_turn_distance(80.);
            r.set_display_turn_mono_time(200);
            r.set_display_turn_last_mono_time(210);
            if i == 1 {
                change(c);
            }
        })
    }

    #[test]
    fn fork_badge_needs_a_selected_exit_and_a_signal_at_the_matching_edge() {
        for side in [1, 2] {
            for fault in 0..=6 {
                let bytes = ramp_frame(1, &|mut car| {
                    car.set_vehicle_navi_junction_side(side);
                    car.set_left_blinker(if fault == 1 {
                        side == 2
                    } else {
                        side == 1 || fault == 2
                    });
                    car.set_right_blinker(if fault == 1 {
                        side == 1
                    } else {
                        side == 2 || fault == 2
                    });
                    let mut route = car.reborrow().get_vehicle_navi_display_route();
                    route.set_turn_side(side);
                    route.set_display_turn_side(side);
                    route.set_turn_connectable(fault != 3);
                    if fault == 4 {
                        route.set_status(3);
                    }
                });
                let msg = capnp::serialize::read_message_from_flat_slice(
                    &mut &bytes[..],
                    Default::default(),
                )
                .unwrap();
                let event::CarState(Ok(car)) =
                    msg.get_root::<event::Reader>().unwrap().which().unwrap()
                else {
                    panic!()
                };
                let mut aux = capnp::message::Builder::new_default();
                let mut lane = aux.init_root::<openpilot_cereal::custom_capnp::noo_aux::Builder>();
                lane.set_map_lane_count(3);
                lane.set_leftmost_confirmed((side == 1 && fault != 5) || fault == 6);
                lane.set_rightmost_confirmed((side == 2 && fault != 5) || fault == 6);
                let lane = lane.into_reader();
                assert_eq!(
                    fork_distance(car, 10_000_000_000, Some(lane), None).is_some(),
                    fault == 0
                );
                assert!(fork_distance(car, 200_000_000_000, Some(lane), None).is_none());
                if fault == 0 {
                    assert!(!Candidate::read(car, 10_000_000_000)
                        .unwrap()
                        .allows_map(car, Some(lane)));
                }
            }
        }
    }

    #[test]
    fn ramp_forks_and_latched_entry_are_display_only() -> Result<(), Error> {
        let (mut serv, mut input) = setup(2)?;
        for (ramp, epoch, distance, expected) in [
            (true, 0, 217., (1, 1, 217)),
            (true, 0, 0.8, (1, 1, 0)),
            (false, 0, 217., (0, 0, 0)),
            (false, 99, 40., (0, 0, 0)),
            (false, 100, 40., (1, 2, 40)),
            (false, 100, 0.8, (1, 2, 0)),
            (false, 100, 0., (1, 2, 0)),
            (false, 100, -1., (0, 0, 0)),
        ] {
            let mut state = State::new(
                &["carState", "nooAux", "mapRenderState"],
                Options::default(),
            )?;
            let sample = ramp_frame(1, &|mut c| {
                c.set_vehicle_navi_fork_on_ramp(ramp);
                c.set_vehicle_navi_fork_distance(distance);
                c.set_vehicle_navi_junction_side(if ramp { 1 } else { 2 });
                c.set_vehicle_navi_frw_info(0);
                c.set_vehicle_navi_junction_distance(distance.max(0.));
                let mut route = c.reborrow().get_vehicle_navi_display_route();
                route.set_display_turn_distance(distance.max(1.));
                route.set_turn_connectable(!ramp && distance >= 1.);
                route.set_turn_distance(distance);
                if distance < 1. {
                    route.set_turn_side(0);
                    route.set_turn_distance(0.);
                    route.set_turn_mono_time(0);
                }
            });
            let aux = frame(|e| {
                let mut lanes = e.init_noo_aux();
                lanes.set_lane_valid(true);
                lanes.set_exit_signal_epoch(epoch);
            });
            state.update(10., &[sample, aux])?;
            let reader = topic!(state, "carState", CarState);
            assert!(Candidate::read(reader, 10_000_000_000).is_none());
            let mut sample = car(reader)?;
            sample.vehicle_navi_fork_distance = display_fork(&state, reader, 10.);
            input.car = Some(sample);
            let d = serv.tick_with_stock_observation(input.clone(), Err(Inactive));
            assert_eq!(d.vehicle_junction_display, expected);
            assert_ne!(d.source, "stock_ramp");
            assert!(display_fork(&state, reader, 10.26).is_none() || ramp);
        }
        Ok(())
    }

    #[test]
    fn driver_and_inactive_longitudinal_keep_only_the_fresh_matched_badge() -> Result<(), Error> {
        let (mut serv, mut input) = setup(2)?;
        serv.settings.vehicle_curve_control = true;
        serv.settings.vehicle_ramp_curve_control = true;
        let mut state = State::new(
            &[
                "carState",
                "carControl",
                "navInstruction",
                "nooAux",
                "mapRenderState",
            ],
            Options::default(),
        )?;
        let map = |side, stamp, valid| {
            frame(|mut e| {
                e.set_valid(valid);
                let mut j = e.init_map_render_state().init_stock_junction();
                j.set_route_start_mono_time(100);
                j.set_turn_mono_time(stamp);
                j.set_side(side);
                j.set_stock_distance(80.);
                j.set_distance(80.);
            })
        };
        for (pressed, reason) in [(true, Driver), (false, Inactive)] {
            let latest = ramp_frame(1, &|c| {
                if pressed {
                    c.init_button_events(1).get(0).set_type(Type::MainCruise);
                }
            });
            let control = frame(|e| e.init_car_control().set_long_active(pressed));
            input.now += 0.02;
            state.update(input.now, &[latest, control, map(2, 200, true)])?;
            let reader = topic!(state, "carState", CarState);
            let mut sample = car(reader)?;
            sample.vehicle_navi_fork_distance = display_fork(&state, reader, input.now);
            input.car = Some(sample);
            let obs = stock_junction(&state, input.now, 2);
            assert_eq!(obs.unwrap_err(), reason);
            let d = serv.tick_with_stock_observation(input.clone(), obs);
            assert_eq!(d.vehicle_junction_display, (1, 2, 80));
            let bytes = crate::wire::carrot(&serv, &d, "", 1, "")?;
            let msg = capnp::serialize::read_message(&bytes[..], Default::default())?;
            let event::CarrotMan(Ok(man)) = msg.get_root::<event::Reader>()?.which()? else {
                panic!()
            };
            assert_eq!(man.get_vehicle_navi_junction_type(), 1);
            assert_eq!(man.get_stock_junction_target_speed(), 0.);
            assert!(display_fork(&state, reader, 10.9).is_none());
        }
        for invalid in [map(1, 200, true), map(2, 201, true), map(2, 200, false)] {
            input.now += 0.02;
            state.update(input.now, &[invalid])?;
            assert!(display_fork(&state, topic!(state, "carState", CarState), input.now).is_none());
        }
        Ok(())
    }

    // Exercise the real non-conflated reader without opening the carState endpoint.
    fn driver_queue() -> Result<(openpilot_msgq::Publisher, StockDriver), Error> {
        use openpilot_msgq::{MultiSubscriber, Publisher, Subscription};
        let endpoint = format!("stock_test_{}", uuid::Uuid::new_v4().simple());
        let capacity = 128 * 1024;
        let publisher = Publisher::for_runtime(&endpoint, capacity).unwrap();
        let queue = MultiSubscriber::queued_for_runtime(&[Subscription {
            endpoint: &endpoint,
            capacity,
            polled: true,
        }])
        .unwrap();
        // Both sides now own the mapping. Unlink only this test's unique files.
        let path = match std::env::var("OPENPILOT_PREFIX") {
            Ok(prefix) => format!("/dev/shm/msgq_{prefix}/{endpoint}"),
            Err(_) => format!("/dev/shm/msgq_{endpoint}"),
        };
        std::fs::remove_file(format!("{path}.rust-publisher-lock"))?;
        std::fs::remove_file(path)?;
        Ok((
            publisher,
            StockDriver {
                queue: Some(queue),
                ..Default::default()
            },
        ))
    }

    #[test]
    fn ramp_single_frame_overrides_retire_the_exit_with_city_atc_off() -> Result<(), Error> {
        let (mut serv, mut input) = setup(0)?;
        serv.settings.vehicle_curve_control = true;
        serv.settings.vehicle_ramp_curve_control = true;
        let mut state = State::new(
            &[
                "carState",
                "carControl",
                "mapRenderState",
                "nooAux",
                "navInstruction",
            ],
            Options::default(),
        )?;
        // Only the final, released frame is visible to the 20 Hz reader.
        let latest = ramp_frame(4, &|_| {});
        let control = frame(|e| e.init_car_control().set_long_active(true));
        let map = frame(|e| {
            let mut j = e.init_map_render_state().init_stock_junction();
            j.set_route_start_mono_time(100);
            j.set_turn_mono_time(200);
            j.set_side(2);
            j.set_stock_distance(80.);
            j.set_distance(80.);
        });
        state.update(10., &[latest, control, map])?;
        assert_eq!(stock_junction(&state, 10., 0).unwrap_err(), NoMatch);
        let lanes = frame(|e| {
            let mut l = e.init_noo_aux();
            l.set_lane_valid(true);
            l.set_exit_signal_epoch(100);
        });
        state.update(10., &[lanes])?;
        input.car = Some(car(topic!(state, "carState", CarState))?);
        let matched = stock_junction(&state, 10., 0);
        let (mut publisher, mut driver) = driver_queue()?;
        let mut guard =
            |s: &mut CarrotServ, observation, change: &dyn Fn(car_state::Builder<'_>)| {
                for i in 0..5 {
                    publisher.send(&ramp_frame(i, change)).unwrap();
                }
                let result = driver.guard(s, true, observation);
                assert!(publisher.readers_caught_up());
                result
            };
        let o = guard(&mut serv, matched, &|mut c| c.set_steering_pressed(true));
        assert_eq!(
            serv.tick_with_stock_observation(input.clone(), o).source,
            "stock_ramp"
        );
        let mut check = |observation, change: &dyn Fn(car_state::Builder<'_>)| {
            let mut s = serv.clone();
            let mut next = input.clone();
            next.now += 0.05;
            let o = guard(&mut s, observation, change);
            assert_eq!(o.unwrap_err(), Driver);
            assert_ne!(
                s.tick_with_stock_observation(next.clone(), o).source,
                "stock_ramp"
            );
            next.now += 0.05;
            let released = guard(&mut s, matched, &|_| {});
            assert_ne!(
                s.tick_with_stock_observation(next, released).source,
                "stock_ramp"
            );
        };
        for button in [
            Type::MainCruise,
            Type::AccelCruise,
            Type::DecelCruise,
            Type::SetCruise,
            Type::ResumeCruise,
            Type::PaddleLeft,
            Type::PaddleRight,
        ] {
            check(matched, &|c| {
                c.init_button_events(1).get(0).set_type(button)
            });
        }
        check(Err(NoMatch), &|mut c| c.set_gas_pressed(true));
        check(Err(Inactive), &|mut c| c.set_brake_pressed(true));
        // A stalled reader still fails closed at its drain limit. Preserve
        // the button from that batch, including during a map gap.
        for i in 0..32 {
            publisher.send(&ramp_frame(i, &|_| {})).unwrap();
        }
        assert_eq!(driver.guard(&mut serv, true, matched).unwrap_err(), Stale);
        for i in 0..32 {
            publisher
                .send(&ramp_frame(i, &|c| {
                    c.init_button_events(1).get(0).set_type(Type::SetCruise)
                }))
                .unwrap();
        }
        let mut first_match = CarrotServ::new(serv.settings.clone());
        let o = driver.guard(&mut first_match, true, Err(NoMatch));
        assert_eq!(o.unwrap_err(), Driver);
        assert_ne!(
            first_match
                .tick_with_stock_observation(input, matched)
                .source,
            "stock_ramp"
        );
        Ok(())
    }

    #[test]
    fn s07_proven_city_lead_keeps_a_continuous_speed_profile_at_fifty_kph() -> Result<(), Error> {
        let (mut serv, mut input) = setup(2)?;
        serv.settings.stock_atc_turn_speed = 25.;
        serv.settings.stock_atc_turn_end = 2.;
        serv.settings.deceleration = 1.;
        let speed = 50. / 3.6;
        input.car.as_mut().unwrap().v_ego = speed;
        let mut state = State::new(
            &["carState", "carControl", "mapRenderState", "navInstruction"],
            Options::default(),
        )?;
        let mut started = false;
        for i in 0..160 {
            let bias = [15., 23., 31., 34., 37., 32., 35., 31.][i / 20];
            let elapsed = i as f64 * 0.05;
            let stock = 168. - speed * elapsed;
            input.distance_traveled = elapsed * speed;
            input.now = 10. + elapsed;
            let mut messages = vec![
                city_edge(stock as f32, speed as f32, |_| {}),
                frame(|e| {
                    let mut control = e.init_car_control();
                    control.set_long_active(true);
                    control.set_lat_active(true);
                }),
            ];
            if i % 10 == 0 {
                messages.push(frame(|mut e| {
                    e.set_log_mono_time((input.now * 1e9) as u64);
                    let mut j = e.init_map_render_state().init_stock_junction();
                    j.set_route_start_mono_time(100);
                    j.set_turn_mono_time(200);
                    j.set_side(2);
                    j.set_city_turn(true);
                    j.set_distance((stock - bias) as f32);
                    j.set_stock_distance(stock as f32);
                    j.set_proven_city_lead(i >= 20);
                }));
            }
            state.update(input.now, &messages)?;
            let observation = stock_junction(&state, input.now, 2);
            let distance = observation.unwrap().junction.distance;
            assert!((distance - (stock - bias)).abs() < 0.01);
            let d = serv.tick_with_stock_observation(input.clone(), observation);
            if started || distance < 85. {
                assert_eq!(d.source, "stock_turn");
            }
            started |= d.source == "stock_turn";
            assert_eq!(d.stock_atc_turn.is_some(), distance < 30.);
        }
        assert!(started);
        Ok(())
    }

    #[test]
    fn stock_atc_requires_the_same_fresh_city_candidate_and_map_branch() {
        let mut state = State::new(
            &[
                "carState",
                "carControl",
                "mapRenderState",
                "carrotNavi",
                "navInstruction",
            ],
            Options::default(),
        )
        .unwrap();
        let car = |change: fn(car_state::Builder<'_>)| {
            frame(|e| {
                let mut car = e.init_car_state();
                car.set_can_valid(true);
                car.set_gear_shifter(car_state::GearShifter::Drive);
                car.set_vehicle_navi_map_turn_side(1);
                let mut route = car.reborrow().init_vehicle_navi_display_route();
                route.set_status(2);
                route.set_start_mono_time(100);
                route.set_turn_mono_time(200);
                route.set_turn_side(1);
                route.set_city_turn(true);
                route.set_turn_distance(26.);
                change(car);
            })
        };
        let map = |stamp, side, distance| {
            frame(|mut e| {
                e.set_log_mono_time(stamp);
                let mut j = e.init_map_render_state().init_stock_junction();
                j.set_route_start_mono_time(100);
                j.set_turn_mono_time(200);
                j.set_side(side);
                j.set_city_turn(true);
                j.set_stock_distance(30.);
                j.set_distance(distance);
            })
        };
        let control = frame(|e| {
            let mut cc = e.init_car_control();
            cc.set_long_active(true);
            cc.set_lat_active(true);
        });
        let good = map(10_000_000_000, 1, 32.);
        state
            .update(10., &[car(|_| {}), control, good.clone()])
            .unwrap();
        assert_eq!(
            stock_junction(&state, 10., 2).unwrap().junction.distance,
            28.
        );
        assert_eq!(stock_junction(&state, 10.26, 2).unwrap_err(), Stale);
        let mut now = 10.;
        for (message, reason) in [
            (map(10_000_000_000, 2, 32.), NoMatch),
            (map(10_000_000_000, 1, 61.), NoMatch),
            (map(9_000_000_000, 1, 32.), Stale),
            (
                frame(|mut e| {
                    e.set_valid(false);
                    e.init_map_render_state();
                }),
                NoMatch,
            ),
        ] {
            now += 0.01;
            state.update(now, &[message]).unwrap();
            assert_eq!(stock_junction(&state, now, 2).unwrap_err(), reason);
        }
        now += 0.01;
        state.update(now, &[good]).unwrap();
        for (messages, reason) in [
            (vec![car(|mut c| c.set_steering_pressed(true))], Driver),
            (
                vec![car(|mut c| c.set_steer_fault_temporary(true))],
                Invalid,
            ),
            (
                vec![
                    car(|_| {}),
                    frame(|e| e.init_car_control().set_long_active(true)),
                ],
                Inactive,
            ),
        ] {
            now += 0.01;
            state.update(now, &messages).unwrap();
            assert_eq!(
                stock_junction(&state, now, 2).unwrap().turn_block,
                Some(reason)
            );
            assert_eq!(stock_junction(&state, now, 3).unwrap().turn_block, None);
        }
        now += 0.01;
        state
            .update(
                now,
                &[frame(|e| {
                    let mut cc = e.init_car_control();
                    cc.set_long_active(true);
                    cc.set_lat_active(true);
                })],
            )
            .unwrap();
        for (message, reason) in [
            (car(|mut c| c.set_right_blinker(true)), Driver),
            (
                car(|c| {
                    c.init_button_events(1)
                        .get(0)
                        .set_type(car_state::button_event::Type::AccelCruise)
                }),
                Driver,
            ),
            (car(|mut c| c.set_navi_motorway(true)), NonCity),
            (car(|mut c| c.set_can_timeout(true)), Invalid),
            (
                car(|c| c.get_vehicle_navi_display_route().set_status(3)),
                NoRoute,
            ),
            (
                car(|c| {
                    let mut route = c.get_vehicle_navi_display_route();
                    route.set_turn_mono_time(0);
                    route.set_turn_side(0);
                    route.set_turn_distance(0.);
                }),
                NoTurn(100),
            ),
        ] {
            now += 0.01;
            state.update(now, &[message]).unwrap();
            assert_eq!(stock_junction(&state, now, 2).unwrap_err(), reason);
        }
        now += 0.01;
        state
            .update(
                now,
                &[
                    car(|_| {}),
                    frame(|e| e.init_nav_instruction().set_maneuver_type("turn")),
                ],
            )
            .unwrap();
        assert_eq!(stock_junction(&state, now, 2).unwrap_err(), External);
    }
}
