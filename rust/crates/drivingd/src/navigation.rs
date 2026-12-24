//! N16 navigation input for eGPU and Jetlink models: carrot's
//! `map_client.MapInput` `navigation` half. Subscribed only while such a
//! graph is connected: navInstructionCarrot is invalid without a route and
//! must not join modeld's ordinary input checks.
use crate::Error;
use openpilot_cereal::log_capnp::{event, nav_instruction};
use openpilot_mapsd::output::DEMAND_PATH;
use openpilot_messaging::{
    runtime::SubMaster,
    state::{Options as SubscriberOptions, Topic},
};
use openpilot_modeld::navigation::{navigation_input, Maneuver, NAVIGATION_LEN};
use openpilot_params::Params;
use std::time::Duration;

mod grid8;
pub use grid8::Grid8Navigation;

/// `NavModelCommand`: 1 sends the next maneuver (the original input), 2 the
/// NOO input v0 (`crate::noo`, only for models trained on it), otherwise
/// the command half stays zero and only the map (mapsd) carries the route.
/// Replays of 117 held-out drives: N16 reads the 47 floats as noise (each
/// command moves the plan 1-3 deg, left and right alike), and nav turns at 4 s
/// went 3.92 -> 3.60 m with desire and 4.11 -> 3.81 m without once zeroed.
const COMMAND_PARAM: &str = "NavModelCommand";
const INSTRUCTION: &str = "navInstructionCarrot";

struct Instruction<'a> {
    data: nav_instruction::Reader<'a>,
    age: f64,
}

fn read_instruction(slot: &mut Option<SubMaster>) -> Result<Option<Instruction<'_>>, Error> {
    let subscriber = match slot {
        Some(subscriber) => subscriber,
        None => slot.insert(SubMaster::for_runtime(
            &[INSTRUCTION],
            SubscriberOptions::default(),
        )?),
    };
    fresh_instruction(|| {
        subscriber.update(Duration::ZERO)?;
        Ok(subscriber.state.topic(INSTRUCTION)?)
    })
}

fn fresh_instruction<'a>(
    poll: impl FnOnce() -> Result<&'a Topic, Error>,
) -> Result<Option<Instruction<'a>>, Error> {
    let topic = poll()?;
    // SubMaster stamps newly received messages during update. Sampling earlier
    // gives every new instruction a negative age and blanks that frame.
    let age = crate::clock::monotonic() - topic.receive_time;
    if !topic.seen || !topic.valid || !(0. ..2.).contains(&age) {
        return Ok(None);
    }
    let event::Which::NavInstructionCarrot(data) = topic.event()?.which()? else {
        return Ok(None);
    };
    Ok(Some(Instruction { data: data?, age }))
}

#[derive(Default)]
pub struct NavigationInput {
    subscriber: Option<SubMaster>,
    demand_at: f64,
    params: Option<Params>,
    mode: i64,
}

impl NavigationInput {
    fn read_mode(&mut self) -> i64 {
        if self.params.is_none() {
            self.params = Params::for_runtime().ok();
        }
        self.params
            .as_ref()
            .and_then(|params| params.get(COMMAND_PARAM).ok().flatten())
            .and_then(|value| String::from_utf8_lossy(&value).trim().parse().ok())
            .filter(|mode| (1..=2).contains(mode))
            .unwrap_or(0)
    }

    /// The `NavModelCommand` last read (0 before the first navigation frame).
    pub fn mode(&self) -> i64 {
        self.mode
    }
}

impl NavigationInput {
    /// Zeros unless `wanted` and a fresh (< 2 s) valid instruction exists;
    /// with `NavModelCommand` 2 the NOO vector `noo` gives it instead.
    pub fn update(
        &mut self,
        wanted: bool,
        speed: f64,
        noo: impl FnOnce() -> [f32; NAVIGATION_LEN],
    ) -> Result<[f32; NAVIGATION_LEN], Error> {
        if !wanted {
            self.subscriber = None;
            return Ok([0.; NAVIGATION_LEN]);
        }
        let now = crate::clock::monotonic();
        if now - self.demand_at >= 1. {
            self.demand_at = now;
            let _ = std::fs::write(DEMAND_PATH, b"1");
            self.mode = self.read_mode();
        }
        if self.mode == 2 {
            self.subscriber = None;
            return Ok(noo());
        }
        if self.mode != 1 {
            self.subscriber = None;
            return Ok([0.; NAVIGATION_LEN]);
        }
        let Some(Instruction { data, age }) = read_instruction(&mut self.subscriber)? else {
            return Ok([0.; NAVIGATION_LEN]);
        };
        let maneuvers = data.get_all_maneuvers()?;
        let mut owned = Vec::with_capacity(maneuvers.len() as usize);
        for maneuver in maneuvers.iter() {
            owned.push((
                maneuver.get_distance(),
                maneuver.get_type()?.to_str().unwrap_or("").to_owned(),
                maneuver.get_modifier()?.to_str().unwrap_or("").to_owned(),
            ));
        }
        let traveled = (speed.max(0.) * age) as f32;
        Ok(navigation_input(
            owned.iter().map(|(distance, kind, modifier)| Maneuver {
                distance: *distance,
                kind,
                modifier,
            }),
            traveled,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openpilot_messaging::state::State;

    #[test]
    fn a_turn_received_during_each_poll_is_fresh_on_that_frame() -> Result<(), Error> {
        let mut state = State::new(&[INSTRUCTION], SubscriberOptions::default())?;
        for distance in [30., 15., 0.] {
            let mut msg = capnp::message::Builder::new_default();
            let mut root = msg.init_root::<event::Builder>();
            root.set_valid(true);
            let mut nav = root.init_nav_instruction_carrot();
            nav.set_maneuver_type("turn");
            nav.set_maneuver_modifier("left");
            nav.set_maneuver_distance(distance);
            let bytes = capnp::serialize::write_message_to_words(&msg);
            let turn = fresh_instruction(|| {
                state.update_with_clock(&[bytes], crate::clock::monotonic)?;
                Ok(state.topic(INSTRUCTION)?)
            })?
            .expect("newly received turn");
            assert_eq!(turn.data.get_maneuver_distance(), distance);
        }
        Ok(())
    }

    #[test]
    fn stale_future_and_invalid_instructions_are_still_rejected() -> Result<(), Error> {
        for (offset, valid) in [(-2., true), (10., true), (0., false)] {
            let mut state = State::new(&[INSTRUCTION], SubscriberOptions::default())?;
            let mut msg = capnp::message::Builder::new_default();
            let mut root = msg.init_root::<event::Builder>();
            root.set_valid(valid);
            root.init_nav_instruction_carrot();
            let bytes = capnp::serialize::write_message_to_words(&msg);
            state.update(crate::clock::monotonic() + offset, &[bytes])?;
            assert!(fresh_instruction(|| Ok(state.topic(INSTRUCTION)?))?.is_none());
        }
        Ok(())
    }
}
