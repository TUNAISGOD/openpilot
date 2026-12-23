//! Shared by Carrot Web and native 6999 recovery. The caller holds the repo lock.
//!
//! A fetch killed at its time limit leaves the pack it was receiving, 100-300
//! MB each. Git itself removes these only in `git gc`, which is off here.
use super::identity;
use num_traits::ToPrimitive;
use std::{
    fs::{self, Metadata},
    os::unix::fs::MetadataExt,
    path::Path,
    time::Duration,
};

/// A Git that is alive keeps writing to the pack it receives.
const ABANDONED_SECONDS: f64 = 300.;

/// Removes the regular files `tmp_pack_*` that nobody wrote to for five
/// minutes, while `idle` says that no Git runs. Finished packs, their indexes
/// and .keep files have other names and stay. Returns the count and bytes.
pub(super) fn remove_abandoned(
    packs: &Path,
    now: f64,
    pause: impl FnOnce(Duration),
    idle: impl Fn() -> bool,
) -> (usize, u64) {
    let mut removed = (0, 0);
    let Ok(entries) = fs::read_dir(packs) else {
        return removed;
    };
    let old = |file: &Metadata| {
        let modified = file.mtime().to_f64().unwrap_or(f64::INFINITY);
        file.is_file() && now - modified >= ABANDONED_SECONDS
    };
    // This metadata does not follow a link.
    let found: Vec<_> = entries
        .flatten()
        .filter(|entry| {
            let name = entry.file_name();
            name.as_encoded_bytes().starts_with(b"tmp_pack_")
        })
        .filter_map(|entry| Some((entry.path(), entry.metadata().ok()?)))
        .filter(|(_, file)| old(file))
        .collect();
    if found.is_empty() || !idle() {
        return removed;
    }
    pause(Duration::from_millis(100));
    for (path, before) in found {
        let same = fs::symlink_metadata(&path)
            .is_ok_and(|after| after.is_file() && identity(&before) == identity(&after));
        if same && idle() && fs::remove_file(&path).is_ok() {
            removed.0 += 1;
            removed.1 += before.size();
        }
    }
    if removed.0 > 0 {
        println!(
            "[repo_update] removed {} abandoned tmp_pack files ({} MB) after checking Git processes",
            removed.0,
            removed.1 / 1_000_000
        );
    }
    removed
}
