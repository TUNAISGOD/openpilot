//! Observation-only output. Neither the model nor junction publisher reads it.
use super::{car_state, log_site, Fields, Logger, Record, Value};
use openpilot_mapsd::stock_route::MatchFailure;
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
}

impl Diagnostic {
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
        let _ = write_snapshot(Path::new(PATH), reason, source, mono_ns);
        if unchanged_disabled {
            return;
        }
        if let Some(logger) = logger {
            let mut fields = Fields::default();
            fields.insert("reason".into(), Value::Text(reason.into()));
            fields.insert("source".into(), Value::Text(source.into()));
            fields.insert("mono_ns".into(), Value::Integer(mono_ns.into()));
            if let Ok(record) = Record::event("mapsdStockMatch", Vec::new(), fields) {
                let _ = logger.emit(log_site!(), record);
            }
        }
    }
}

fn write_snapshot(path: &Path, reason: &str, source: &str, mono_ns: u64) -> io::Result<()> {
    let temp = path.with_extension(format!("{}.{mono_ns}.tmp", std::process::id()));
    let mut file = fs::File::create_new(&temp)?;
    let result = (|| {
        let data = serde_json::json!({"reason":reason,"source":source,"mono_ns":mono_ns});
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
        write_snapshot(&path, "stock_position", "none", 23).unwrap();
        let old = fs::File::open(&path).unwrap();
        write_snapshot(&path, "stock_matched", "stock", 45).unwrap();
        assert_eq!(
            serde_json::from_reader::<_, serde_json::Value>(old).unwrap(),
            serde_json::json!({"reason":"stock_position","source":"none","mono_ns":23})
        );
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&fs::read(&path).unwrap()).unwrap(),
            serde_json::json!({"reason":"stock_matched","source":"stock","mono_ns":45})
        );
        fs::remove_file(path).unwrap();
    }
}
