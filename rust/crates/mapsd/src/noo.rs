//! Whether a navigation model is driving and the route reaches it, for the
//! NOO badge of the C3 and C4 screens and of Carrot Web. `drivingd` touches
//! the map demand while such a model is connected, `mapsd` writes the map it
//! is given and why there is none. Display only.
use crate::{output, preview};
use std::path::Path;

pub mod model;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Legacy render availability (including HOLD), not evidence of model use.
    Active,
    /// It drives without one: no route is set.
    Waiting,
    /// Guidance is running, but no map of it reaches the model.
    NoMap,
}

/// Display-only confirmation from the latest model result. No instructions,
/// route identifiers, keys or positions are exposed by this snapshot.
pub const INPUT_PATH: &str = "/dev/shm/tuna-noo-input.json";
const MAX_FRAME_NS: u64 = 150_000_000;

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
pub struct Evidence {
    pub frame_ns: u64,
    pub until_ns: u64,
    pub connection: u64,
    pub generation: String,
    pub used: bool,
    pub current: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Badge {
    Model,
    Stock,
    Released,
    Waiting,
    NoMap,
}

impl Badge {
    pub fn text(self) -> &'static str {
        match self {
            Self::Model => "NOO",
            Self::Stock => "순정 지도",
            Self::Released => "입력 해제",
            Self::Waiting => "NOO 대기",
            Self::NoMap => "NOO 지도 없음",
        }
    }
}

impl Evidence {
    pub fn read(now: u64) -> Option<Self> {
        let sample: Self = serde_json::from_slice(&std::fs::read(INPUT_PATH).ok()?).ok()?;
        (sample.frame_ns > 0
            && now.checked_sub(sample.frame_ns)? < MAX_FRAME_NS
            && sample.until_ns > now
            && sample.until_ns <= sample.frame_ns.checked_add(MAX_FRAME_NS)?)
        .then_some(sample)
    }

    /// The model may have consumed pixels and still returned an unusable
    /// proposal. Never apply the old two-second render hold to this result.
    fn classify(&self, header: Option<(bool, u64)>, same: bool) -> Badge {
        match (self.used, header) {
            (true, Some((false, _))) if self.current && self.connection != 0 && same => {
                Badge::Model
            }
            (true, _) => Badge::Released,
            (false, Some((true, _))) => Badge::Stock,
            _ => Badge::Waiting,
        }
    }
}

/// Re-read both the render header and active generation on every presentation.
/// Only a validated response for this connection can earn a green badge.
pub fn badge(now: f64, legacy: State, connection: Option<u64>) -> (Badge, u64) {
    let ns = (now * 1e9).round() as u64;
    let fallback = if legacy == State::NoMap {
        Badge::NoMap
    } else {
        Badge::Waiting
    };
    let Some(sample) = Evidence::read(ns) else {
        return (fallback, 0);
    };
    let header = output::display_header(Path::new(output::PATH), ns);
    let same = sample.current
        && connection.is_none_or(|c| c == sample.connection)
        && std::fs::read(model::MODEL_STATUS)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
            .is_some_and(|m| {
                model::fresh(&m, now)
                    && m["active"] == true
                    && m["validated"] == true
                    && !sample.generation.is_empty()
                    && m["generation"] == sample.generation
            });
    let status = sample.classify(header, same);
    let until = header.map_or(sample.until_ns, |(_, end)| sample.until_ns.min(end));
    (
        if status == Badge::Waiting {
            fallback
        } else {
            status
        },
        until.saturating_sub(ns) / 1_000_000,
    )
}

#[cfg(feature = "native")]
pub fn observe(state: &openpilot_messaging::state::State, now: f64) -> Option<Evidence> {
    use openpilot_cereal::log_capnp::{event, jetlink_frame_status::Grid8Profile};
    use openpilot_messaging::parallax::{NooValidity, Session};
    let ns = (now * 1e9).round() as u64;
    let topic = state.topic("modelV2").ok()?;
    let frame_ns = topic.log_mono_time;
    if !topic.valid || !topic.seen || frame_ns == 0 || ns.checked_sub(frame_ns)? >= MAX_FRAME_NS {
        return None;
    }
    let event::ModelV2(Ok(model)) = topic.event().ok()?.which().ok()? else {
        return None;
    };
    let action = model.get_action().ok()?;
    let used = action.get_noo_map_used();
    let validity = NooValidity {
        key: action.get_noo_guidance_key(),
        expires_ns: action.get_noo_expires_mono_time(),
    };
    let connection = Session::read(model)
        .filter(|s| s.profile == Grid8Profile::SpringbockNooV8Px420)
        .map_or(0, |s| s.connection);
    let mut until_ns = frame_ns.checked_add(MAX_FRAME_NS)?;
    let car = state.topic("carState").ok()?;
    let current = used
        && connection != 0
        && car.fresh(now, 0.15)
        && car.log_mono_time > 0
        && ns
            .checked_sub(car.log_mono_time)
            .is_some_and(|age| age < MAX_FRAME_NS)
        && matches!(car.event().ok()?.which().ok()?, event::CarState(Ok(c))
            if c.get_parallax_connection() == connection
                && c.get_parallax_profile() == Grid8Profile::SpringbockNooV8Px420 as u8)
        && validity.current(state, now);
    if current {
        let carrot = state.topic("carrotMan").ok()?;
        let received = (carrot.receive_time * 1e9).round() as u64;
        until_ns = until_ns
            .min(validity.expires_ns)
            .min(car.log_mono_time.checked_add(MAX_FRAME_NS)?)
            .min(
                received
                    .min(carrot.log_mono_time)
                    .checked_add(300_000_000)?,
            );
    }
    Some(Evidence {
        frame_ns,
        until_ns,
        connection,
        used,
        current,
        generation: model
            .get_jetlink()
            .ok()?
            .get_generation()
            .ok()?
            .to_str()
            .ok()?
            .to_owned(),
    })
}

/// A slow render or a short gap in the tiles must not blink the badge.
const HOLD: f64 = 2.0;

/// What is known while a navigation model drives.
struct Inputs<'a> {
    map: output::Availability,
    /// mapsd's `reason`; `None` when it has stopped writing one.
    reason: Option<&'a str>,
    /// The navigation app is guiding to a destination.
    guided: bool,
}

#[derive(Debug, Default)]
pub struct Tracker {
    mapped: Option<f64>,
}

impl Tracker {
    pub const fn new() -> Self {
        Self { mapped: None }
    }

    /// `now` is the monotonic clock in seconds; `external` says whether an
    /// eGPU or Jetlink model drives: one can be connected while the internal
    /// model still does. `None` hides the badge.
    pub fn read(
        &mut self,
        now: f64,
        external: impl FnOnce() -> bool,
        guided: bool,
    ) -> Option<State> {
        self.read_from(
            now,
            external,
            guided,
            Path::new(output::DEMAND_PATH),
            Path::new(output::PATH),
            Path::new(preview::STATUS_PATH),
        )
    }

    fn read_from(
        &mut self,
        now: f64,
        external: impl FnOnce() -> bool,
        guided: bool,
        demand: &Path,
        map: &Path,
        status: &Path,
    ) -> Option<State> {
        if !preview::fresh(demand) || !external() {
            self.mapped = None;
            return None;
        }
        let reason = preview::fresh(status)
            .then(|| preview::reason(status))
            .flatten();
        Some(self.step(
            &Inputs {
                map: output::availability(map, (now * 1e9) as u64),
                reason: reason.as_deref(),
                guided,
            },
            now,
        ))
    }

    fn step(&mut self, inputs: &Inputs<'_>, now: f64) -> State {
        match inputs.map {
            output::Availability::Live => self.mapped = Some(now),
            output::Availability::Withdrawn => self.mapped = None,
            output::Availability::Missing => {}
        }
        if self.mapped.is_some_and(|at| now - at < HOLD) {
            State::Active
        } else if matches!(inputs.reason, Some("route" | "idle")) && !inputs.guided {
            State::Waiting
        } else {
            State::NoMap
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(noo: &mut Tracker, now: f64, map: bool, reason: Option<&str>, guided: bool) -> State {
        noo.step(
            &Inputs {
                map: if map {
                    output::Availability::Live
                } else {
                    output::Availability::Missing
                },
                reason,
                guided,
            },
            now,
        )
    }

    #[test]
    fn only_current_response_with_an_external_live_map_and_same_session_is_green() {
        let mut sample = Evidence {
            frame_ns: 1,
            until_ns: 2,
            connection: 3,
            generation: "test".into(),
            used: false,
            current: false,
        };
        let stock = Some((true, 2));
        let external = Some((false, 2));
        assert_eq!(sample.classify(stock, true), Badge::Stock);
        assert_eq!(sample.classify(external, true), Badge::Waiting);
        sample.used = true;
        assert_eq!(sample.classify(external, true), Badge::Released);
        sample.current = true;
        assert_eq!(sample.classify(external, true), Badge::Model);
        assert_eq!(sample.classify(external, false), Badge::Released);
        assert_eq!(sample.classify(stock, true), Badge::Released);
        assert_eq!(sample.classify(None, true), Badge::Released);
        sample.connection = 0;
        assert_eq!(sample.classify(external, true), Badge::Released);
    }

    #[test]
    fn a_display_request_cannot_activate_noo_without_a_live_navigation_model() {
        let dir = std::env::temp_dir().join(format!("noo-inputs-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let demand = dir.join("demand");
        let map = dir.join("map");
        let status = dir.join("status");
        let model = dir.join("model");
        let mut tracker = Tracker::new();
        let mut state = |now, usb| {
            tracker.read_from(
                now,
                || usb || model::noo_model_active(&model, now),
                true,
                &demand,
                &map,
                &status,
            )
        };
        let report = |profile| {
            let value = serde_json::json!({
                "active": true, "updated": 10., "sha256": model::PARALLAX,
                "grid8_profile": profile,
            });
            std::fs::write(&model, value.to_string()).unwrap();
        };
        report("springbock_noo_v8");
        assert_eq!(state(10., false), None);
        std::fs::write(&demand, []).unwrap();
        assert_eq!(state(10., false), Some(State::NoMap));
        output::write(
            &map,
            &output::Map {
                rendered_ns: 10_000_000_000,
                route_id: 0,
                valid: true,
                image: vec![1; output::MAP_BYTES],
            },
        )
        .unwrap();
        report("parallax421");
        assert_eq!(state(10.1, false), None);
        assert_eq!(state(10.1, true), Some(State::Active));
        assert_eq!(state(10.2, false), None);
        report("springbock_noo_v8");
        assert_eq!(state(10.25, false), Some(State::Active));
        assert_eq!(state(12.24, false), Some(State::Active));
        assert_eq!(state(12.25, false), Some(State::NoMap));
        assert_eq!(state(13., false), None);
        std::fs::remove_file(demand).unwrap();
        std::fs::remove_file(map).unwrap();
        std::fs::remove_file(model).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn the_map_reaching_the_model_is_noo_and_a_gap_does_not_blink() {
        let mut noo = Tracker::new();
        assert_eq!(
            step(&mut noo, 10.0, true, Some("ready"), true),
            State::Active
        );
        assert_eq!(
            step(&mut noo, 11.9, false, Some("slow"), true),
            State::Active
        );
        assert_eq!(
            step(&mut noo, 12.1, false, Some("slow"), true),
            State::NoMap
        );
    }

    #[test]
    fn withdrawing_a_stock_turn_ends_the_badge_hold_immediately() {
        let mut tracker = Tracker::new();
        assert_eq!(
            step(&mut tracker, 10., true, Some("ready"), false),
            State::Active
        );
        let cleared = Inputs {
            map: output::Availability::Withdrawn,
            reason: Some("route"),
            guided: false,
        };
        assert_eq!(tracker.step(&cleared, 10.1), State::Waiting);
        assert_eq!(
            step(&mut tracker, 10.2, false, Some("route"), false),
            State::Waiting
        );
        assert_eq!(
            step(&mut tracker, 10.3, true, Some("ready"), false),
            State::Active
        );
    }

    #[test]
    fn without_a_route_it_waits_but_guidance_without_a_map_is_a_fault() {
        let mut noo = Tracker::new();
        assert_eq!(
            step(&mut noo, 1.0, false, Some("route"), false),
            State::Waiting
        );
        // A navigation app that sends no road geometry: carrot guides, no map.
        assert_eq!(
            step(&mut noo, 2.0, false, Some("route"), true),
            State::NoMap
        );
        assert_eq!(
            step(&mut noo, 3.0, false, Some("tiles"), false),
            State::NoMap
        );
        // mapsd stopped.
        assert_eq!(step(&mut noo, 4.0, false, None, false), State::NoMap);
    }
}
