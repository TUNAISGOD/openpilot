//! Whether a navigation model is driving and the route reaches it, for the
//! NOO badge of the C3 and C4 screens and of Carrot Web. `drivingd` touches
//! the map demand while such a model is connected, `mapsd` writes the map it
//! is given and why there is none. Display only.
use crate::{output, preview};
use std::path::Path;

pub mod model;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// The model is driving on the route map.
    Active,
    /// It drives without one: no route is set.
    Waiting,
    /// Guidance is running, but no map of it reaches the model.
    NoMap,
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
