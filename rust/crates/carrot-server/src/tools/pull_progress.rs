//! Manual Pull progress. Observation never decides whether an update is valid.
use super::{context::Context, policy::Action};
use crate::{json_fields::set, Error, Value};
use std::{future::Future, os::unix::fs::MetadataExt, path::Path, time::Duration};

pub(super) const COMMA: &str = "comma_update";
pub(super) const JETSON: &str = "jetson_progress";

// Optional display fields. They never decide whether an install may start.
const START_MODE: &str = "start_mode";
const NOTICE: &str = "notice";
const REASON: &str = "reason";
// Only these park reasons come from fresh vehicle state. Missing or late state,
// a lock failure and JetlinkMode say nothing about how the car was standing.
const MOVING: [&str; 4] = [
    "P단 아님",
    "standstill=false",
    "|vEgo|>=0.01",
    "주행 보조 활성",
];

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

pub(super) fn started(job: &mut Value, parked: bool, reason: &str) -> Result<(), Error> {
    let mut status = job.get(JETSON).clone();
    if matches!(status, Value::Object(_)) {
        let mode = if parked && reason == openpilot_jetlink::park::OFFROAD {
            "offroad"
        } else if parked {
            "parked"
        } else if MOVING.contains(&reason) {
            "driving"
        } else {
            "unknown"
        };
        set(&mut status, START_MODE, Value::text(mode))?;
        set(job, JETSON, status)?;
    }
    note(job, None, (!parked).then_some(reason))
}

pub(super) fn note(
    job: &mut Value,
    notice: Option<&str>,
    reason: Option<&str>,
) -> Result<(), Error> {
    let mut status = job.get(JETSON).clone();
    if matches!(status, Value::Object(_)) {
        for (key, value) in [(NOTICE, notice), (REASON, reason)] {
            set(&mut status, key, value.map_or(Value::Null, Value::text))?;
        }
        set(job, JETSON, status)?;
    }
    Ok(())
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
    if !["staged", "current", super::offline_pull::SKIPPED]
        .iter()
        .any(|s| comma.text_eq(s))
    {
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

pub(super) fn update(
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
    let prior = job.get(key);
    for field in [START_MODE, NOTICE, REASON] {
        if prior.has(field) {
            set(&mut status, field, prior.get(field).clone())?;
        }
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
        self.pull_change(|job| update(job, key, phase, percent, counts));
    }

    pub(super) fn pull_started(&self, parked: bool, reason: &str) {
        self.pull_change(|job| started(job, parked, reason));
    }

    pub(super) fn pull_note(&self, notice: Option<&str>, reason: Option<&str>) {
        self.pull_change(|job| note(job, notice, reason));
    }

    fn pull_change(&self, change: impl FnOnce(&mut Value) -> Result<(), Error>) {
        if let Some(id) = &self.id {
            if let Err(error) = self.jobs.change(id, change) {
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

async fn comma_size(ctx: &Context, target: &str) -> Option<u64> {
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

const ARCHIVE: &str = "tuna-c4.tar.gz";

#[derive(serde::Deserialize)]
struct Transfer {
    target: String,
    file: String,
    completed: u64,
    size: u64,
    total: u64,
}

impl Transfer {
    fn valid(&self, target: &str) -> bool {
        self.target == target
            && self.size > 0
            && self.size <= self.total.saturating_sub(self.completed)
            && (self.file == ARCHIVE
                || self.file.strip_suffix(".part").is_some_and(|hash| {
                    hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit())
                }))
    }

    async fn counts(&self, directory: &Path) -> (u64, u64) {
        let bytes = sample(&directory.join(&self.file))
            .await
            .map_or(0, |m| m.3.min(self.size));
        (self.completed + bytes, self.total)
    }
}

#[derive(Default)]
struct DownloadProgress {
    last: Option<(u64, u64)>,
    percent: u64,
}

impl DownloadProgress {
    fn advance(&mut self, bytes: u64, total: u64) -> Option<u64> {
        // A range restart can truncate a part. A full fallback extends the
        // total by the archive size. Neither should move the bar backwards.
        if self
            .last
            .is_some_and(|(prev, limit)| bytes < prev || (bytes, total) == (prev, limit))
        {
            return None;
        }
        self.last = Some((bytes, total));
        self.percent = self.percent.max(5 + scaled(bytes, total, 85));
        Some(self.percent)
    }
}

// Only the installer knows which local binaries passed verification. It
// atomically replaces the counter at part boundaries and on full fallback.
pub(super) async fn observe_comma<T>(
    ctx: &Context,
    target: &str,
    work: impl Future<Output = T>,
) -> T {
    let directory = ctx
        .config
        .paths
        .repository
        .join("rust/.runtime-packages/tuna-c4/download");
    let progress = directory.join("progress.json");
    let archive = directory.join(ARCHIVE);
    let full = comma_size(ctx, target).await;
    let mut prior = sample(&progress).await;
    let mut legacy = sample(&archive).await;
    let mut transfer: Option<Transfer> = None;
    let mut display = DownloadProgress::default();
    tokio::pin!(work);
    loop {
        tokio::select! {
            result = &mut work => return result,
            _ = tokio::time::sleep(Duration::from_millis(300)) => {}
        }
        let current = sample(&progress).await;
        if current != prior {
            prior = current;
            transfer = if current.is_some_and(|m| m.3 <= 512) {
                tokio::fs::read(&progress)
                    .await
                    .ok()
                    .and_then(|data| serde_json::from_slice::<Transfer>(&data).ok())
                    .filter(|t| t.valid(target))
            } else {
                None
            };
        }
        let (bytes, total) = if let Some(active) = &transfer {
            active.counts(&directory).await
        } else {
            // Older helpers only create the archive. Ignore stale downloads.
            let now = sample(&archive).await;
            if now == legacy {
                continue;
            }
            legacy = now;
            let Some(metadata) = now else { continue };
            let Some(total) = full else {
                ctx.pull_progress(COMMA, "downloading", 5, None);
                continue;
            };
            (metadata.3.min(total), total)
        };
        let Some(percent) = display.advance(bytes, total) else {
            continue;
        };
        let phase = if bytes == total {
            "verifying"
        } else {
            "downloading"
        };
        ctx.pull_progress(COMMA, phase, percent, display.last);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::jobs::Store;

    #[test]
    fn restarting_a_part_or_switching_to_full_keeps_progress_monotonic() {
        let mut display = DownloadProgress::default();
        assert_eq!(display.advance(10, 20), Some(47));
        assert_eq!(display.advance(10, 20), None);
        assert_eq!(display.advance(2, 20), None);
        assert_eq!(display.advance(10, 110), Some(47));
        assert_eq!(display.last, Some((10, 110)));
        assert_eq!(display.advance(88, 110), Some(73));
        assert_eq!(display.advance(110, 110), Some(90));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn counts_verified_parts_and_constrains_the_active_filename() {
        let dir = tempfile::tempdir().unwrap();
        let mut transfer = Transfer {
            target: "new".to_owned(),
            file: format!("{}.part", "a".repeat(64)),
            completed: 10,
            size: 5,
            total: 20,
        };
        assert!(transfer.valid("new"));
        assert!(!transfer.valid("old"));
        assert_eq!(transfer.counts(dir.path()).await, (10, 20));
        std::fs::write(dir.path().join(&transfer.file), b"abc").unwrap();
        assert_eq!(transfer.counts(dir.path()).await, (13, 20));
        transfer.file = "../elsewhere".to_owned();
        assert!(!transfer.valid("new"));
        transfer.file = ARCHIVE.to_owned();
        transfer.size = 100;
        assert!(!transfer.valid("new"));
        transfer.total = 110;
        assert!(transfer.valid("new"));
        std::fs::write(dir.path().join(ARCHIVE), b"xyz").unwrap();
        assert_eq!(transfer.counts(dir.path()).await, (13, 110));
    }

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
    fn start_mode_notice_and_reason_survive_updates_stop_interrupt_and_reload() {
        let shown = |job: &Value, mode: &str, notice: &str, reason: &str| {
            let j = job.get(JETSON);
            assert!(j.get("start_mode").text_eq(mode));
            assert!(j.get("notice").text_eq(notice));
            assert!(j.get("reason").text_eq(reason));
        };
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
                // A job without these fields never gains them from an update.
                update(job, JETSON, "checking", 1, None)?;
                assert!(!job.get(JETSON).has("start_mode"));
                started(job, true, "OK")?;
                assert!(job.get(JETSON).get("start_mode").text_eq("parked"));
                assert!(matches!(job.get(JETSON).get("notice"), Value::Null));
                assert!(matches!(job.get(JETSON).get("reason"), Value::Null));
                note(job, Some("usb_pending"), Some("USB"))?;
                for phase in ["checking", "downloading", "verifying"] {
                    update(job, JETSON, phase, 20, Some((1, 2)))?;
                    shown(job, "parked", "usb_pending", "USB");
                }
                for phase in ["deferred", "failed", "unknown"] {
                    let mut stopped = job.clone();
                    update(&mut stopped, JETSON, phase, 0, None)?;
                    shown(&stopped, "parked", "usb_pending", "USB");
                    assert!(stopped.get(JETSON).get("percent").number_eq(20));
                }
                update(job, COMMA, "staged", 100, None)?;
                assert!(!job.get(COMMA).has("start_mode"));
                started(job, false, "P단 아님")?;
                assert!(job.get(JETSON).get("reason").text_eq("P단 아님"));
                note(job, Some("park_lost"), Some("P단 아님"))
            })
            .unwrap();
        store.persist();
        // Reloading a running job after a restart runs interrupt().
        let job = Store::new(path).get(&id).unwrap().unwrap();
        assert!(job.get(JETSON).get("phase").text_eq("failed"));
        shown(&job, "driving", "park_lost", "P단 아님");
    }

    #[test]
    fn only_fresh_vehicle_state_records_a_driving_start() {
        for (parked, reason, mode) in [
            (true, "OK", "parked"),
            (true, openpilot_jetlink::park::OFFROAD, "offroad"),
            (false, "P단 아님", "driving"),
            (false, "standstill=false", "driving"),
            (false, "|vEgo|>=0.01", "driving"),
            (false, "주행 보조 활성", "driving"),
            (false, "carState 없음/무효", "unknown"),
            (false, "carState 지연(>=500ms)", "unknown"),
            (false, "selfdriveState 없음/무효", "unknown"),
            (false, "selfdriveState 지연(>=500ms)", "unknown"),
            (false, "park-lock", "unknown"),
            (false, openpilot_jetlink::park::r2::MODE_BLOCKED, "unknown"),
        ] {
            let mut job = Value::object([]);
            start(&mut job, true).unwrap();
            started(&mut job, parked, reason).unwrap();
            let jetson = job.get(JETSON);
            assert!(jetson.get(START_MODE).text_eq(mode), "{reason}");
            assert_eq!(jetson.get(REASON).text_eq(reason), !parked, "{reason}");
        }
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
        // An offline Pull never tried the comma, so it did not fail either.
        update(
            &mut job,
            COMMA,
            crate::tools::offline_pull::SKIPPED,
            0,
            None,
        )
        .unwrap();
        assert!(job.get(COMMA).get("percent").number_eq(0));
        interrupt(&mut job).unwrap();
        assert!(job.get(COMMA).get("phase").text_eq("skipped"));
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
