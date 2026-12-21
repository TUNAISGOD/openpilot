//! Manual Pull progress. Observation never decides whether an update is valid.
use super::{context::Context, policy::Action};
use crate::{json_fields::set, Error, Value};
use std::{future::Future, os::unix::fs::MetadataExt, path::Path, time::Duration};

pub(super) const COMMA: &str = "comma_update";
pub(super) const JETSON: &str = "jetson_progress";

pub(super) fn manual(action: &Value, payload: &Value) -> bool {
    matches!(payload.get("jetson_update"), Value::Bool(true))
        && matches!(Action::parse(action), Ok(Action::Pull))
}

fn state(phase: &str, percent: u64) -> Value {
    Value::object([
        ("phase", Value::text(phase)),
        ("percent", Value::integer(percent)),
    ])
}

pub(super) fn start(job: &mut Value, paired: bool) -> Result<(), Error> {
    set(job, COMMA, state("checking", 0))?;
    set(
        job,
        JETSON,
        state(if paired { "waiting" } else { "unpaired" }, 0),
    )
}

pub(super) fn copy(from: &Value, to: &mut Value) -> Result<(), Error> {
    for key in [COMMA, JETSON] {
        if matches!(from.get(key), Value::Object(_)) {
            set(to, key, from.get(key).clone())?;
        }
    }
    Ok(())
}

fn stop(job: &mut Value, key: &str, phase: &str) -> Result<(), Error> {
    let mut prior = job.get(key).clone();
    if matches!(prior, Value::Object(_)) {
        set(&mut prior, "phase", Value::text(phase))?;
        set(job, key, prior)?;
    }
    Ok(())
}

pub(super) fn interrupt(job: &mut Value) -> Result<(), Error> {
    if !job.has(COMMA) {
        return Ok(());
    }
    let comma = job.get(COMMA).get("phase");
    if !comma.text_eq("staged") && !comma.text_eq("current") {
        stop(job, COMMA, "failed")?;
    }
    let jetson = job.get(JETSON).get("phase");
    if jetson.text_eq("waiting") {
        stop(job, JETSON, "deferred")?;
    } else if jetson.text_eq("reconnecting") {
        stop(job, JETSON, "unknown")?;
    } else if !["done", "current", "unpaired", "deferred", "unknown"]
        .iter()
        .any(|s| jetson.text_eq(s))
    {
        stop(job, JETSON, "failed")?;
    }
    Ok(())
}

fn update(
    job: &mut Value,
    key: &str,
    phase: &str,
    percent: u64,
    counts: Option<(u64, u64)>,
) -> Result<(), Error> {
    if matches!(phase, "failed" | "deferred" | "unknown") {
        return stop(job, key, phase);
    }
    let percent = if matches!(phase, "staged" | "current" | "done") {
        100
    } else {
        percent.min(99)
    };
    let mut status = state(phase, percent);
    if let Some((bytes, total)) = counts {
        set(&mut status, "bytes", Value::integer(bytes))?;
        set(&mut status, "total", Value::integer(total))?;
    }
    set(job, key, status)?;
    // Keep legacy clients below 100 until Store::finish commits the result.
    let overall = if job.get(JETSON).get("phase").text_eq("unpaired") {
        if key == JETSON {
            99
        } else {
            percent
        }
    } else if key == COMMA {
        percent / 2
    } else {
        50 + percent / 2
    }
    .min(99);
    set(job, "step_current", Value::integer(overall))?;
    set(job, "step_total", Value::integer(100))?;
    set(job, "progress", Value::integer(overall))
}

impl Context {
    pub(super) fn pull_progress(
        &self,
        key: &str,
        phase: &str,
        percent: u64,
        counts: Option<(u64, u64)>,
    ) {
        if let Some(id) = &self.id {
            if let Err(error) = self
                .jobs
                .change(id, |job| update(job, key, phase, percent, counts))
            {
                eprintln!("Tools pull progress: {error}");
            }
        }
    }
}

pub(super) fn scaled(bytes: u64, total: u64, span: u64) -> u64 {
    (u128::from(bytes.min(total)) * u128::from(span) / u128::from(total.max(1))) as u64
}

// Ignore a leftover file until the current helper creates or changes it.
async fn sample(path: &Path) -> Option<(u64, i64, i64, u64)> {
    let m = tokio::fs::symlink_metadata(path).await.ok()?;
    m.is_file()
        .then(|| (m.ino(), m.mtime(), m.mtime_nsec(), m.len()))
}

pub(super) async fn observe<T>(
    path: &Path,
    work: impl Future<Output = T>,
    mut report: impl FnMut(u64),
) -> T {
    let mut previous = sample(path).await;
    tokio::pin!(work);
    loop {
        tokio::select! {
            result = &mut work => return result,
            _ = tokio::time::sleep(Duration::from_millis(300)) => {
                let current = sample(path).await;
                if current != previous {
                    if let Some((_, _, _, bytes)) = current {
                        report(bytes);
                    }
                    previous = current;
                }
            }
        }
    }
}

pub(super) async fn comma_size(ctx: &Context, target: &str) -> Option<u64> {
    let result = ctx
        .git(
            &["show", &format!("{target}:rust/tuna-c4-manifest.json")],
            10,
            false,
        )
        .await
        .ok()?;
    if result.code != 0 {
        return None;
    }
    let manifest: serde_json::Value = serde_json::from_str(&result.output).ok()?;
    manifest["archive"]["size"]
        .as_u64()
        .filter(|size| *size > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::jobs::Store;

    #[tokio::test(flavor = "current_thread")]
    async fn observes_only_this_download_and_returns_helper_result() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("download.part");
        std::fs::write(&path, b"leftover").unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let helper = async {
            std::fs::write(&path, b"new").unwrap();
            rx.recv().await
        };
        let watched = observe(&path, helper, |bytes| tx.send(bytes).unwrap());
        let result = tokio::time::timeout(Duration::from_secs(5), watched)
            .await
            .unwrap();
        assert_eq!(result, Some(3));
    }

    #[test]
    fn manual_only_and_unpaired() {
        let action = Value::text("git_pull");
        let payload = Value::object([("jetson_update", Value::Bool(true))]);
        assert!(manual(&action, &payload));
        assert!(!manual(&action, &Value::object([])));
        assert!(!manual(&Value::text("git_reset"), &payload));
        let mut job = Value::object([]);
        start(&mut job, false).unwrap();
        update(&mut job, COMMA, "current", 100, None).unwrap();
        let snapshot = Store::snapshot(job);
        assert!(snapshot.get(COMMA).get("percent").number_eq(100));
        assert!(snapshot.get(JETSON).get("phase").text_eq("unpaired"));
        assert!(snapshot.get("progress").number_eq(99));
    }

    #[test]
    fn paired_transfer_and_restart_preserve_staging() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("jobs.json");
        let store = Store::new(path.clone());
        let id = store
            .create(
                Value::text("git_pull"),
                Value::object([("jetson_update", Value::Bool(true))]),
                None,
            )
            .unwrap();
        store
            .change(&id, |job| {
                start(job, true)?;
                update(job, COMMA, "staged", 100, None)?;
                update(job, JETSON, "transferring", 70, Some((512, 1024)))
            })
            .unwrap();
        store.persist();
        let job = Store::new(path).get(&id).unwrap().unwrap();
        assert!(job.get("status").text_eq("failed"));
        assert!(job.get(COMMA).get("phase").text_eq("staged"));
        assert!(job.get(JETSON).get("phase").text_eq("failed"));
        assert!(job.get(JETSON).get("percent").number_eq(70));
        assert!(job.get(JETSON).get("bytes").number_eq(512));
        assert!(job.get(JETSON).get("total").number_eq(1024));
        assert!(job.get("progress").number_eq(85));

        store
            .change(&id, |job| update(job, JETSON, "deferred", 100, None))
            .unwrap();
        store
            .finish(
                &id,
                true,
                Value::object([
                    ("ok", Value::Bool(true)),
                    ("jetson_pending", Value::Bool(true)),
                ]),
            )
            .unwrap();
        let held = store.get(&id).unwrap().unwrap();
        assert!(held.get(JETSON).get("phase").text_eq("deferred"));
        assert!(held.get("progress").number_eq(85));
    }

    #[test]
    fn interrupted_reconnect_preserves_last_percent_and_pending_status() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().join("jobs.json"));
        let id = store
            .create(
                Value::text("git_pull"),
                Value::object([("jetson_update", Value::Bool(true))]),
                None,
            )
            .unwrap();
        store
            .change(&id, |job| {
                start(job, true)?;
                update(job, COMMA, "staged", 100, None)?;
                update(job, JETSON, "reconnecting", 95, None)?;
                let mut restarted = job.clone();
                interrupt(&mut restarted)?;
                assert!(restarted.get(JETSON).get("phase").text_eq("unknown"));
                update(job, JETSON, "unknown", 0, None)
            })
            .unwrap();
        store
            .finish(
                &id,
                true,
                Value::object([
                    ("ok", Value::Bool(true)),
                    ("jetson_pending", Value::Bool(true)),
                ]),
            )
            .unwrap();
        let job = store.get(&id).unwrap().unwrap();
        assert!(job.get("result").get("jetson_pending").truth());
        assert!(job.get(JETSON).get("phase").text_eq("unknown"));
        assert!(job.get(JETSON).get("percent").number_eq(95));
        assert!(job.get("progress").number_eq(97));
    }

    #[test]
    fn only_confirmed_states_reach_100() {
        assert_eq!(scaled(50, 100, 80), 40);
        assert_eq!(scaled(u64::MAX, u64::MAX, 85), 85);
        assert_eq!(scaled(1, 0, 85), 0);
        let mut job = Value::object([]);
        start(&mut job, true).unwrap();
        update(&mut job, COMMA, "verifying", 100, Some((100, 100))).unwrap();
        interrupt(&mut job).unwrap();
        assert!(job.get(COMMA).get("phase").text_eq("failed"));
        assert!(job.get(COMMA).get("percent").number_eq(99));
        assert!(job.get(JETSON).get("phase").text_eq("deferred"));
        start(&mut job, true).unwrap();
        update(&mut job, COMMA, "staged", 100, None).unwrap();
        for phase in [
            "downloading",
            "verifying",
            "transferring",
            "installing",
            "reconnecting",
        ] {
            update(&mut job, JETSON, phase, 100, None).unwrap();
            assert!(job.get(JETSON).get("percent").number_eq(99));
        }
        for phase in ["done", "current"] {
            update(&mut job, JETSON, phase, 100, None).unwrap();
            assert!(job.get(JETSON).get("percent").number_eq(100));
            assert!(job.get("progress").number_eq(99));
        }
    }
}
