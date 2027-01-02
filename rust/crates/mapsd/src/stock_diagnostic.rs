//! Observation-only output. Neither the model nor junction publisher reads it.
use super::{car_state, log_site, Logger, Record, Value};
use openpilot_mapsd::stock_route::{MatchFailure, MatchTrace};
use openpilot_navd::stock_turn::{CITY_AGE_NS, RAMP_AGE_NS};
use std::{
    fs,
    io::{self, Write},
    path::Path,
};

const PATH: &str = "/dev/shm/tuna-stock-match.json";

/// Only a selected route with usable coordinates can provide a nonzero
/// external route id to Grid8. A destination or a stock turn cannot.
pub(super) fn source(external: bool, car: Option<car_state::Reader<'_>>) -> &'static str {
    if external {
        "external"
    } else if car.is_some_and(|car| {
        let route = car.get_vehicle_navi_display_route();
        !car.get_can_timeout()
            && route.get_status() == 2
            && route.get_start_mono_time() != 0
            && route.get_display_status() == 2
            && route.get_display_start_mono_time() >= route.get_start_mono_time()
    }) {
        "stock"
    } else {
        "none"
    }
}

pub(super) fn rejection(failure: MatchFailure) -> &'static str {
    match failure {
        MatchFailure::TileCoverage => "stock_tile_coverage",
        MatchFailure::RoadPosition => "stock_road_position",
        MatchFailure::RoadContinuation => "stock_road_continuation",
        MatchFailure::CompetingJunction => "stock_competing_junction",
        MatchFailure::BranchMismatch => "stock_branch_mismatch",
        MatchFailure::DistanceMismatch => "stock_distance_mismatch",
        _ => "stock_path_invalid",
    }
}

#[derive(Default)]
pub(super) struct Diagnostic {
    last: Option<(&'static str, &'static str, u64)>,
    render_failed: bool,
    pub(super) trace: MatchTrace,
    candidate: Option<(u64, u64, u64)>,
    low_speed: bool,
    candidate_expired: bool,
}

impl Diagnostic {
    pub(super) fn start(&mut self, car: Option<car_state::Reader<'_>>, now: f64, slow: bool) {
        self.trace = MatchTrace::default();
        self.low_speed = slow || car.is_some_and(|c| c.get_standstill());
        self.candidate_expired = false;
        let old = self.candidate.take();
        let Some(car) = car else { return };
        let route = car.get_vehicle_navi_display_route();
        let epoch = route.get_start_mono_time();
        let selection = route.get_display_start_mono_time();
        if route.get_status() != 2
            || route.get_display_status() != 2
            || epoch == 0
            || selection < epoch
        {
            return;
        }
        let now = (now * 1e9) as u64;
        let stamp = route.get_turn_mono_time();
        // card clears the candidate at expiry even when stopped. Retain
        // just its deadline, never the turn, across that transition.
        self.candidate = if stamp >= epoch && stamp <= now {
            let age = if route.get_city_turn() {
                CITY_AGE_NS
            } else {
                RAMP_AGE_NS
            };
            stamp.checked_add(age).map(|end| (epoch, selection, end))
        } else {
            old.filter(|&(e, s, end)| {
                e == epoch && s == selection && now >= end && now - end <= 60_000_000_000
            })
        };
        self.candidate_expired = self.candidate.is_some_and(|(_, _, end)| now > end)
            || route.get_display_recheck_until_mono_time() > now;
    }

    fn fields(&self, reason: &str, source: &str, mono_ns: u64) -> serde_json::Value {
        let mut value = if self.trace.stage.is_empty() {
            serde_json::json!({"stage":"outside_graph", "end":reason})
        } else {
            serde_json::json!(self.trace)
        };
        value["reason"] = reason.into();
        value["source"] = source.into();
        value["mono_ns"] = mono_ns.into();
        value["low_speed"] = self.low_speed.into();
        value["candidate_expired"] = self.candidate_expired.into();
        value
    }

    /// A successful geometry lookup cannot clear a render failure. Between
    /// render attempts let the original failure age out on its own timestamp.
    pub(super) fn before_render(
        &self,
        ready: bool,
        reason: Option<&'static str>,
    ) -> Option<&'static str> {
        if self.render_failed && ready {
            None
        } else {
            reason
        }
    }

    pub(super) fn rendered(
        &mut self,
        reason: Option<&'static str>,
        failure: Option<&'static str>,
    ) -> Option<&'static str> {
        self.render_failed = failure.is_some();
        failure.or(reason)
    }

    fn due(&mut self, reason: &'static str, source: &'static str, mono_ns: u64) -> bool {
        if self.last.is_some_and(|(old, previous, at)| {
            mono_ns < at || (old == reason && previous == source && mono_ns - at < 1_000_000_000)
        }) {
            return false;
        }
        self.last = Some((reason, source, mono_ns));
        true
    }

    pub(super) fn observe(
        &mut self,
        reason: Option<&'static str>,
        source: &'static str,
        now: f64,
        logger: Option<&mut Logger>,
    ) {
        // A skipped lookup supplies no evidence. Never refresh a previous failure.
        let Some(reason) = reason else { return };
        let mono_ns = (now * 1e9) as u64;
        let unchanged_disabled = reason == "stock_disabled"
            && self
                .last
                .is_some_and(|(old, previous, _)| old == reason && previous == source);
        if !self.due(reason, source, mono_ns) {
            return;
        }
        let data = self.fields(reason, source, mono_ns);
        let _ = write_snapshot(Path::new(PATH), &data, mono_ns);
        if unchanged_disabled {
            return;
        }
        if let Some(logger) = logger {
            let Ok(Value::Object(fields)) = Value::from_json(data) else {
                return;
            };
            if let Ok(record) = Record::event("mapsdStockMatch", Vec::new(), fields) {
                let _ = logger.emit(log_site!(), record);
            }
        }
    }
}

fn write_snapshot(path: &Path, data: &serde_json::Value, mono_ns: u64) -> io::Result<()> {
    let temp = path.with_extension(format!("{}.{mono_ns}.tmp", std::process::id()));
    let mut file = fs::File::create_new(&temp)?;
    let result = (|| {
        file.write_all(data.to_string().as_bytes())?;
        drop(file);
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expiry_during_standstill_keeps_legacy_reason_and_clears_with_the_route() {
        let mut message = capnp::message::Builder::new_default();
        let mut car = message.init_root::<car_state::Builder>();
        car.set_standstill(true);
        let mut nav = car.reborrow().init_vehicle_navi_display_route();
        nav.set_status(2);
        nav.set_display_status(2);
        nav.set_start_mono_time(1);
        nav.set_display_start_mono_time(1);
        nav.set_city_turn(true);
        nav.set_turn_mono_time(1_000_000_000);
        let mut diagnostic = Diagnostic::default();
        diagnostic.start(Some(car.reborrow_as_reader()), 361., false);
        assert!(diagnostic.low_speed && !diagnostic.candidate_expired);
        car.reborrow()
            .get_vehicle_navi_display_route()
            .set_turn_mono_time(0);
        diagnostic.start(Some(car.reborrow_as_reader()), 361.01, false);
        let json = diagnostic.fields("stock_low_speed", "stock", 1);
        assert_eq!(json["reason"], "stock_low_speed");
        assert_eq!(json["low_speed"], true);
        assert_eq!(json["candidate_expired"], true);
        car.reborrow()
            .get_vehicle_navi_display_route()
            .set_status(3);
        diagnostic.start(Some(car.reborrow_as_reader()), 361.02, true);
        assert!(!diagnostic.candidate_expired);
    }

    #[test]
    fn skipped_lookup_does_not_refresh_or_replay_failure() {
        let mut diagnostic = Diagnostic::default();
        assert!(diagnostic.due("stock_timeout", "stock", 1));
        diagnostic.observe(None, "stock", 2., None);
        assert_eq!(diagnostic.last, Some(("stock_timeout", "stock", 1)));
        assert!(!diagnostic.due("stock_timeout", "stock", 500_000_000));
        assert!(diagnostic.due("stock_timeout", "stock", 1_000_000_001));
        assert!(diagnostic.due("stock_matched", "stock", 1_100_000_000));
        assert!(!diagnostic.due("stock_timeout", "stock", 1));
    }

    #[test]
    fn only_a_new_render_can_clear_an_image_failure_for_an_active_match() {
        let mut diagnostic = Diagnostic::default();
        for error in ["stock_tile_error", "stock_render_timeout"] {
            let matched = Some("stock_matched");
            assert_eq!(diagnostic.rendered(matched, Some(error)), Some(error));
            assert_eq!(diagnostic.before_render(true, matched), None);
            assert_eq!(
                diagnostic.before_render(false, Some("route")),
                Some("route")
            );
            assert_eq!(diagnostic.rendered(matched, None), matched);
            assert_eq!(diagnostic.before_render(true, matched), matched);
        }
    }

    #[test]
    fn snapshot_replaces_only_the_public_fields() {
        let path = std::env::temp_dir().join(format!("mapsd-diag-{}.json", std::process::id()));
        let mut diagnostic = Diagnostic::default();
        let before = diagnostic.fields("stock_position", "none", 23);
        write_snapshot(&path, &before, 23).unwrap();
        let old = fs::File::open(&path).unwrap();
        diagnostic.trace.stage = "after_branch";
        diagnostic.trace.end = "complete";
        let after = diagnostic.fields("stock_matched", "stock", 45);
        assert_eq!(after["stage"], "after_branch");
        assert!(after.get("route_id").is_none() && after.get("position").is_none());
        write_snapshot(&path, &after, 45).unwrap();
        assert_eq!(
            serde_json::from_reader::<_, serde_json::Value>(old).unwrap(),
            before
        );
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&fs::read(&path).unwrap()).unwrap(),
            after
        );
        fs::remove_file(path).unwrap();
    }
}
