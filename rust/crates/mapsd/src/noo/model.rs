//! The Jetlink model report used by the HUD, Carrot Web and mapsd.
//! Jetlink depends on mapsd. Its status tests exercise these display rules
//! against the registered model hashes and profiles.
use serde_json::Value;
use std::path::Path;

pub const MODEL_STATUS: &str = "/dev/shm/carrot-jetlink-model.json";

const SPRINGBOK: &str = "833d8f965c5db6dcfdf4ef6a5ac29e1470283b3e10bb6c0fd9094c3cca5b6432";
pub(super) const PARALLAX: &str =
    "74830595ed4276e9b897b3a38bb214f93fa58e684e1d1ccd3ee47241813e8be9";
const R2: &str = "0e42a00ec008efcce119cbafecf3f4924102316671b2625ca919a4bf8f5ba030";

/// A concurrent atomic replacement can be slightly newer than the clock
/// sampled by the reader. The status file lives in tmpfs for this boot.
pub fn fresh(value: &Value, now: f64) -> bool {
    let stamp = &value["updated"];
    stamp
        .as_f64()
        .or_else(|| stamp.as_bool().map(|v| if v { 1. } else { 0. }))
        .is_some_and(|updated| (-1. ..3.).contains(&(now - updated)))
}

/// Fresh demand can briefly outlive the model that requested the map.
pub fn noo_model_active(path: &Path, now: f64) -> bool {
    let Some(model) = std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
    else {
        return false;
    };
    fresh(&model, now)
        && model["active"] == true
        && model["sha256"] != SPRINGBOK
        && (model["sha256"] != PARALLAX || model["grid8_profile"] == "springbock_noo_v8")
        && (model["sha256"] != R2 || model["grid8_profile"] == "springbock_noo_v8_r2")
}
