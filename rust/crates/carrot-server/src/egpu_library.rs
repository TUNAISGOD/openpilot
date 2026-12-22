//! Model library API and offroad maintenance from carrot's
//! `server/features/egpu_model.py` (`api_library`, `library_maintenance`).
use crate::http::{Body, RequestBody};
use http_body_util::BodyExt;
use hyper::{Method, Request, Response, StatusCode};
use openpilot_jetlink::{jetson_pick, parallax, status as jetlink_status};
use openpilot_params::Params;
use openpilot_usbgpu::library::Library;
use std::path::Path;

pub const ROUTE: &str = "/api/egpu/model/library";

pub fn monotonic() -> f64 {
    let t = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    t.tv_sec as f64 + t.tv_nsec as f64 * 1e-9
}

/// jetlinkd's model cache (`JETLINK_MODEL_CACHE`), where the App pick lives.
fn jetlink_cache() -> std::path::PathBuf {
    std::env::var_os("JETLINK_MODEL_CACHE")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("/data/jetlink"))
}

/// A Jetlink App switches models whenever asked, so a choice made here is
/// handed to it as a pick at the next connection while parked instead of
/// waiting for a reboot (the eGPU keeps its next-boot rule).
fn pick_for_app(library: &Library, key: &str) -> Result<(), String> {
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_secs_f64();
    write_pick(library, key, at)
}

/// The pick an untouched model library stands for: the card shows its
/// choice (N16 by default) as the model, but no pick was sent until one was
/// made here, so an App with no model loaded waited forever ("No such file
/// or directory" from the missing link socket). Dated 1970, it is older than
/// any pick made in the App, so a model chosen there still wins.
pub fn ensure_default_app_pick(repository: &Path) {
    let cache = jetlink_cache();
    if cache.join(openpilot_jetlink::app_pick::FILE).exists() {
        return;
    }
    let library = Library::for_runtime(repository);
    let result = library
        .preferred()
        .map_err(|e| e.to_string())
        .and_then(|key| write_pick(&library, &key, 1.));
    if let Err(error) = result {
        eprintln!("model library: default App pick not saved: {error}");
    }
}

fn write_pick(library: &Library, key: &str, at: f64) -> Result<(), String> {
    let catalog = library.catalog().map_err(|e| e.to_string())?;
    let spec = library.model_spec(key).map_err(|e| e.to_string())?;
    let spec = openpilot_jetlink::model_spec::ModelSpec::parse(
        &serde_json::to_vec(&spec).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    let pick = openpilot_jetlink::app_pick::AppPick {
        model: key.into(),
        name: catalog[key]["name"].as_str().unwrap_or(key).into(),
        url: library.onnx_url(key).map_err(|e| e.to_string())?,
        at,
        spec,
    };
    openpilot_jetlink::app_pick::write(&jetlink_cache(), &pick).map_err(|e| e.to_string())
}

/// The comma's own driving model (explicit, stable InternalDrivingModel values).
/// drivingd reads it when it starts, so a change applies from the next drive.
/// Index 5 is retired and must never select another model.
const INTERNAL_KEY: &str = "InternalDrivingModel";
const SCARAB_ROOT: &str = "driving-models-scarab";
const INTERNAL_MODELS: [(usize, &str, &str, &str); 6] = [
    (0, "cd210", "CD210", "driving-models"),
    (1, "cheddar", "Cheddar", "driving-models-cheddar"),
    (2, "popv2", "POPv2", "driving-models-popv2"),
    (3, "nd", "North Dakota", "driving-models-nd"),
    (4, "dtr6", "DTR6", "driving-models-dtr6"),
    (6, "scarab", "Scarab 1.0", SCARAB_ROOT),
];

fn internal_status(repository: &Path, params: Option<&Params>) -> serde_json::Value {
    let read = |key| params.and_then(|params| params.get(key).ok().flatten());
    let value = read(INTERNAL_KEY).unwrap_or_default();
    let index = std::str::from_utf8(value.trim_ascii())
        .ok()
        .and_then(|text| text.parse::<usize>().ok())
        .unwrap_or(0);
    let selected = INTERNAL_MODELS
        .iter()
        .find(|model| model.0 == index)
        .unwrap_or(&INTERNAL_MODELS[0]);
    // What drivingd actually loaded on the last start: {selected, running,
    // error}. Missing until the first drive after the comma starts.
    let last = read("InternalDrivingModelStatus")
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .filter(|last| {
            [
                jetson_pick::T6W5_ID,
                jetson_pick::SPRINGBOK_ID,
                jetson_pick::LS2_ID,
                jetson_pick::PARALLAX_ID,
                "parallax407",
                "parallax420",
                jetson_pick::PARALLAX421_ID,
                jetson_pick::NOO_V8_ID,
                jetson_pick::R2_ID,
            ]
            .iter()
            .all(|key| last["selected"] != *key && last["running"] != *key)
        })
        .unwrap_or(serde_json::Value::Null);
    let models: Vec<_> = INTERNAL_MODELS
        .iter()
        .map(|&(_, id, name, directory)| {
            let root = repository.join("rust/bin").join(directory);
            if id == "scarab" {
                let available = openpilot_model_runtime::catalog::scarab_available(&root, false);
                return serde_json::json!({
                    "id": id, "name": name, "available": available, "noo": false,
                    "blocked_reason": (!available).then_some("scarab_qcom_unavailable"),
                });
            }
            let available = root.join("current.json").is_file();
            serde_json::json!({"id": id, "name": name, "available": available})
        })
        .collect();
    serde_json::json!({
        "selected": selected.1,
        "models": models,
        "last": last,
    })
}

fn select_internal(repository: &Path, key: &str) -> Result<(), String> {
    if matches!(
        key,
        jetson_pick::PARALLAX_ID
            | "parallax407"
            | "parallax420"
            | jetson_pick::PARALLAX421_ID
            | jetson_pick::NOO_V8_ID
            | jetson_pick::R2_ID
    ) {
        return Err("parallax_jetson_only".into());
    }
    if key == jetson_pick::LS2_ID {
        return Err("ls2_jetson_only".into());
    }
    if key == jetson_pick::SPRINGBOK_ID {
        return Err("springbok_jetson_only".into());
    }
    if key == jetson_pick::T6W5_ID {
        return Err("t6w5_jetson_only".into());
    }
    let &(index, _, _, directory) = INTERNAL_MODELS
        .iter()
        .find(|model| model.1 == key)
        .ok_or("unknown internal model")?;
    if key == "scarab"
        && !openpilot_model_runtime::catalog::scarab_available(
            &repository.join("rust/bin").join(directory),
            true,
        )
    {
        return Err("scarab_qcom_unavailable".into());
    }
    Params::for_runtime()
        .and_then(|params| params.put(INTERNAL_KEY, index.to_string().as_bytes()))
        .map_err(|error| error.to_string())
}

pub(crate) fn fresh_jetlink_status() -> serde_json::Value {
    jetlink_status::read_fresh(Path::new(jetlink_status::LINK_STATUS), monotonic())
}

fn orin_parked() -> bool {
    openpilot_jetlink::park::offroad() || openpilot_jetlink::park::in_park()
}

// Only the base host can validate its engine inventory. The startup snapshot is a
// hint for the picker, never authority to load an engine. Forget pending requests
// on restart and serialize cancellation with the final preference write.
#[derive(Default)]
struct Switch {
    pending: Option<(String, std::time::Instant)>,
    error: Option<String>,
}
static SWITCH: std::sync::Mutex<Switch> = std::sync::Mutex::new(Switch {
    pending: None,
    error: None,
});

fn via_base(link: &serde_json::Value, key: &str) -> bool {
    matches!(
        key,
        jetson_pick::LS2_ID | jetson_pick::SPRINGBOK_ID | jetson_pick::T6W5_ID
    ) && link["orin_nx4_local"] == true
        && link["state"] == "ready"
        && link["transport"] == "usb"
        && (link["sha256"] == jetson_pick::PARALLAX_SHA || link["sha256"] == jetson_pick::R2_SHA)
        && link["orin_hello_error"] != true
        && link["severity"] != "error"
        && link["telemetry"]["carrot_health"]["severity"] != "error"
}

fn finish_base(
    cache: &Path,
    key: &str,
    link: &serde_json::Value,
    parked: bool,
) -> Result<bool, String> {
    if !parked {
        return Err("orin_park_required".into());
    }
    if link["state"] != "ready"
        || link["transport"] != "usb"
        || link["orin_nx4_local"] != true
        || link["orin_hello_error"] == true
        || link["severity"] == "error"
        || link["telemetry"]["carrot_health"]["severity"] == "error"
        || !link["sha256"]
            .as_str()
            .is_some_and(|sha| !sha.is_empty() && !openpilot_jetlink::px420_wire::grid8_model(sha))
    {
        return Ok(false);
    }
    if parallax::profile(cache).requested {
        return Err("orin_pending".into());
    }
    save_orin(cache, key, link, parked)?;
    Ok(true)
}

fn request_orin(cache: &Path, action: &str, key: &str) -> Result<(), String> {
    let mut state = SWITCH.lock().map_err(|_| "orin_pending")?;
    let link = &fresh_jetlink_status();
    if !orin_parked() {
        return Err("orin_park_required".into());
    }
    if action == "restore_orin"
        && matches!(
            key,
            jetson_pick::PARALLAX_ID
                | "parallax407"
                | "parallax420"
                | jetson_pick::PARALLAX421_ID
                | jetson_pick::NOO_V8_ID
                | jetson_pick::R2_ID
        )
    {
        parallax::save(cache, false, true).map_err(|e| e.to_string())?;
    } else if action == "verify_ls2" && key == jetson_pick::LS2_ID {
        // Older clients use this action to save LS2. It must also supersede
        // any pending choice, under the same lock as the maintenance worker.
        let profile = parallax::profile(cache);
        if profile.current || profile.requested {
            return Err("parallax_reboot".into());
        }
        jetson_pick::request_ls2_verification(cache, link, orin_parked()).map_err(|e| match e {
            openpilot_jetlink::Error::Contract(reason) => reason.to_owned(),
            _ => e.to_string(),
        })?;
    } else if (action == "orin_nx4_r2" && key == jetson_pick::R2_ID)
        || (action == "orin_nx4_421" && key != jetson_pick::R2_ID)
    {
        select_local(cache, key, link, true)?;
    } else if action == "orin" && via_base(link, key) {
        parallax::save(cache, false, orin_parked()).map_err(|e| e.to_string())?;
        state.pending = Some((key.to_owned(), std::time::Instant::now()));
        state.error = None;
        return Ok(());
    } else if action == "orin" {
        save_orin(cache, key, link, true)?;
    } else {
        return Err("invalid model action".into());
    }
    *state = Switch::default();
    Ok(())
}

fn advance_switch() {
    let Ok(mut state) = SWITCH.lock() else { return };
    let Some((target, started)) = &state.pending else {
        return;
    };
    let result = if started.elapsed().as_secs() >= 60 {
        Err("orin_engine_timeout".into())
    } else {
        finish_base(
            &jetlink_cache(),
            target,
            &fresh_jetlink_status(),
            orin_parked(),
        )
    };
    if result == Ok(false) {
        return;
    }
    state.error = result.err();
    state.pending = None;
}
mod noo_diagnostic;

fn add_model_choices(value: &mut serde_json::Value, repository: &Path, cache: &Path) {
    let params = Params::for_runtime().ok();
    value["internal_model"] = internal_status(repository, params.as_ref());
    let parked = orin_parked();
    let profile = parallax::profile(cache);
    let base = jetson_pick::base_choice(cache).ok();
    value["orin_model"] = if profile.requested {
        serde_json::json!(profile.requested_id.unwrap_or(jetson_pick::PARALLAX_ID))
    } else {
        serde_json::json!(base)
    };
    let link = fresh_jetlink_status();
    let (pending, error) = SWITCH
        .lock()
        .map(|s| (s.pending.as_ref().map(|(k, _)| k.clone()), s.error.clone()))
        .unwrap_or_default();
    if let Some(key) = &pending {
        value["orin_model"] = serde_json::json!(key);
    }
    value["parallax"] = serde_json::json!({
        "park_switch":true, "failed":profile.failed, "legacy_official": link["orin_legacy_official"]==true, "pending_base":pending,"switch_error":error, "local":pending.is_some() || profile.local || link["orin_nx4_local"]==true,
        "current_id":profile.current_id,"requested_id":profile.requested_id,"current": profile.current, "requested": profile.requested, "base": base,
        "parked": parked,
    });
    value["orin_models"] = orin_models(&link, parked);
    value["noo_diagnostic"] = noo_diagnostic::snapshot(&link);
}

fn orin_models(link: &serde_json::Value, parked: bool) -> serde_json::Value {
    let blocked_reason = jetson_pick::t6w5_blocked_reason(link);
    let pending = jetson_pick::springbok_blocked_reason(link, parked);
    let ls2 = jetson_pick::ls2_blocked_reason(link, parked);
    let blocked_r2 = jetson_pick::grid8_blocked_reason(link, true, jetson_pick::R2_ID);
    let blocked = |id| jetson_pick::grid8_blocked_reason(link, parked, id);
    let mut models = serde_json::json!([
        {"id": "default", "available": true},
        {"id": "n16", "name": "N16 Nav", "sha256": jetson_pick::N16_SHA, "available": true, "noo": true},
        {"id": "n16-kr-v8", "name": "N16 KR v8", "sha256": jetson_pick::KR_V8_SHA, "available": true, "noo": true},
        {"id": jetson_pick::T6W5_ID, "name": jetson_pick::T6W5_NAME, "sha256": jetson_pick::T6W5_SHA,
         "available": blocked_reason.is_none(), "blocked_reason": blocked_reason},
        {"id":jetson_pick::SPRINGBOK_ID, "name":jetson_pick::SPRINGBOK_NAME,
          "sha256":jetson_pick::SPRINGBOK_SHA, "noo":false, "available":pending.is_none(),"blocked_reason":pending},
        {"id":jetson_pick::PARALLAX421_ID,"name":jetson_pick::PARALLAX421_NAME,"sha256":jetson_pick::PARALLAX_SHA,
         "noo":false,"available":blocked(jetson_pick::PARALLAX421_ID).is_none(),"blocked_reason":blocked(jetson_pick::PARALLAX421_ID)},
        {"id":jetson_pick::NOO_V8_ID,"name":jetson_pick::NOO_V8_NAME,"sha256":jetson_pick::PARALLAX_SHA,
         "noo":true,"available":blocked(jetson_pick::NOO_V8_ID).is_none(),"blocked_reason":blocked(jetson_pick::NOO_V8_ID)},
        {"id":jetson_pick::R2_ID,"name":jetson_pick::R2_NAME,"sha256":jetson_pick::R2_SHA,
         "noo":true, "installed":blocked_r2.is_none(),"available":parked && blocked_r2.is_none(),"blocked_reason":blocked(jetson_pick::R2_ID)},
        {"id": jetson_pick::LS2_ID, "name": jetson_pick::LS2_NAME,
         "sha256": jetson_pick::LS2_SHA, "noo": true, "available": ls2.is_none(),
         "blocked_reason": ls2, "stage": link["orin_ls2_stage"],
         // Older clients checked this flag for a separate verification button.
         "can_verify": false,
         "preparation_error": link["orin_ls2_error"].as_str().filter(|reason|
             matches!(*reason, "orin_cache_full" | "orin_download_failed" | "orin_warmup_failed"))},
    ]);
    let entries = models.as_array_mut().unwrap();
    if blocked_r2.is_none() {
        entries.retain(|model| model["id"] != jetson_pick::NOO_V8_ID);
    }
    for entry in entries {
        let key = entry["id"].as_str().unwrap_or_default();
        if !parked {
            entry["available"] = false.into();
            entry["blocked_reason"] = "orin_park_required".into();
        } else if via_base(link, key) {
            let cached = link["orin_boot_cached"]
                .as_array()
                .is_some_and(|ids| ids.iter().any(|id| id == key));
            entry["via_base"] = true.into();
            entry["boot_cached"] = cached.into();
            entry["available"] = true.into();
            entry["blocked_reason"] = serde_json::Value::Null;
        }
    }
    models
}

fn select_local(
    cache: &Path,
    key: &str,
    link: &serde_json::Value,
    parked: bool,
) -> Result<(), String> {
    if openpilot_jetlink::px420_wire::Profile::from_id(key).is_none() {
        return Err("nx4_link_required".into());
    }
    if let Some(reason) = jetson_pick::grid8_blocked_reason(link, parked, key) {
        return Err(reason.into());
    }
    parallax::save_grid8(cache, key, parked).map_err(|e| e.to_string())
}

fn save_orin(
    cache: &Path,
    key: &str,
    link: &serde_json::Value,
    parked: bool,
) -> Result<(), String> {
    if !parked {
        return Err("orin_park_required".into());
    }
    let error = |error: openpilot_jetlink::Error| match error {
        openpilot_jetlink::Error::Contract(reason) => reason.to_owned(),
        _ => error.to_string(),
    };
    if matches!(
        key,
        jetson_pick::PARALLAX_ID
            | "parallax407"
            | "parallax420"
            | jetson_pick::PARALLAX421_ID
            | jetson_pick::NOO_V8_ID
            | jetson_pick::R2_ID
    ) {
        // A stale browser must never trigger an official host replacement.
        return Err("nx4_link_required".into());
    }
    let profile = parallax::profile(cache);
    match key {
        jetson_pick::LS2_ID => jetson_pick::save_ls2(cache, link, parked),
        jetson_pick::SPRINGBOK_ID => jetson_pick::save_springbok(cache, link, parked),
        jetson_pick::T6W5_ID => jetson_pick::save_t6w5(cache, link),
        _ => jetson_pick::save(cache, key).map_err(Into::into),
    }
    .map_err(error)?;
    if profile.requested {
        parallax::save(cache, false, parked).map_err(error)?;
    }
    Ok(())
}

/// `model_library.status()` for the status payload, with the App pick.
pub fn status(repository: &Path) -> serde_json::Value {
    let mut value = Library::for_runtime(repository)
        .status(monotonic())
        .unwrap_or_else(|error| serde_json::json!({"error": error.to_string()}));
    let cache = jetlink_cache();
    add_model_choices(&mut value, repository, &cache);
    if let Some(pick) = openpilot_jetlink::app_pick::read(&cache) {
        let failed = openpilot_jetlink::app_pick::current(&cache).is_none();
        value["app_pick"] =
            serde_json::json!({"model": pick.model, "sha256": pick.spec.sha256, "failed": failed});
    }
    value
}

fn reply(code: StatusCode, value: serde_json::Value) -> Response<Body> {
    let mut response = Response::new(Body::from(value.to_string()));
    *response.status_mut() = code;
    response.headers_mut().insert(
        hyper::header::CONTENT_TYPE,
        hyper::header::HeaderValue::from_static("application/json; charset=utf-8"),
    );
    response
}

pub async fn handle(request: Request<RequestBody>, repository: &Path) -> Response<Body> {
    if request.method() != Method::POST {
        return reply(
            StatusCode::METHOD_NOT_ALLOWED,
            serde_json::json!({"ok": false, "error": "405"}),
        );
    }
    let Ok(collected) = request.into_body().collect().await else {
        return reply(
            StatusCode::CONFLICT,
            serde_json::json!({"ok": false, "error": "invalid body"}),
        );
    };
    let bytes = collected.to_bytes();
    let repository = repository.to_owned();
    let result = tokio::task::spawn_blocking(move || -> Result<serde_json::Value, String> {
        let body: serde_json::Value =
            serde_json::from_slice(&bytes).map_err(|_| "invalid model action")?;
        let fields = body.as_object().ok_or("invalid model action")?;
        if fields.len() != 2 || !fields.contains_key("action") || !fields.contains_key("model") {
            return Err("invalid model action".into());
        }
        let library = Library::for_runtime(&repository);
        let key = body["model"].as_str().unwrap_or_default();
        // Require a current confirmation dialog even for the unchanged NOO v8 id.
        if let Some(
            action @ ("orin" | "orin_nx4_421" | "orin_nx4_r2" | "restore_orin" | "verify_ls2"),
        ) = body["action"].as_str()
        {
            request_orin(&jetlink_cache(), action, key)?;
            return Ok(serde_json::json!({"ok":true,"library":status(&repository)}));
        }
        if body["action"] == "internal" {
            select_internal(&repository, key)?;
            let mut status = library.status(monotonic()).map_err(|e| e.to_string())?;
            add_model_choices(&mut status, &repository, &jetlink_cache());
            return Ok(serde_json::json!({"ok": true, "library": status}));
        }
        let available = library.available().map_err(|e| e.to_string())?;
        if body["action"] != "select"
            || matches!(
                key,
                jetson_pick::T6W5_ID
                    | jetson_pick::SPRINGBOK_ID
                    | jetson_pick::LS2_ID
                    | jetson_pick::PARALLAX_ID
                    | "parallax407"
                    | "parallax420"
                    | jetson_pick::PARALLAX421_ID
                    | jetson_pick::NOO_V8_ID
                    | jetson_pick::R2_ID
            )
            || !available.contains_key(key)
        {
            return Err("unknown model action".into());
        }
        library.select(key).map_err(|e| e.to_string())?;
        let app_pick = pick_for_app(&library, key);
        if let Err(error) = &app_pick {
            eprintln!("model library: App pick not saved: {error}");
        }
        let mut status = library.status(monotonic()).map_err(|e| e.to_string())?;
        add_model_choices(&mut status, &repository, &jetlink_cache());
        if app_pick.is_ok() {
            status["app_pick"] = serde_json::json!({"model": key});
        }
        Ok(serde_json::json!({"ok": true, "library": status, "app_pick_error": app_pick.err()}))
    })
    .await;
    match result {
        Ok(Ok(value)) => reply(StatusCode::OK, value),
        Ok(Err(error)) => reply(
            StatusCode::CONFLICT,
            serde_json::json!({"ok": false, "error": error}),
        ),
        Err(error) => reply(
            StatusCode::CONFLICT,
            serde_json::json!({"ok": false, "error": error.to_string()}),
        ),
    }
}

/// `library_maintenance`: apply catalog retirements every 30 s offroad.
pub fn start_maintenance(repository: &Path, params: Option<openpilot_params::Params>) {
    let Some(params) = params else {
        return;
    };
    openpilot_jetlink::park::spawn();
    let library = Library::for_runtime(repository);
    let _ = std::thread::Builder::new()
        .name("model-library".into())
        .spawn(move || loop {
            let offroad = || {
                params.get_bool("IsOffroad").unwrap_or(false)
                    && !params.get_bool("IsOnroad").unwrap_or(false)
            };
            library.reconcile_retired(&offroad);
            for _ in 0..120 {
                std::thread::sleep(std::time::Duration::from_millis(250));
                advance_switch();
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parked_px_picker_rechecks_inventory_after_base_returns() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path();
        let ls2 = jetson_pick::LS2_ID;
        let mut link = serde_json::json!({"state":"ready","transport":"usb","orin_nx4_local":true,
            "sha256":jetson_pick::PARALLAX_SHA,"orin_boot_cached":[ls2]});
        let menu = orin_models(&link, true);
        for id in [ls2, jetson_pick::SPRINGBOK_ID, jetson_pick::T6W5_ID] {
            let row = menu
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["id"] == id)
                .unwrap();
            assert_eq!(row["via_base"], true);
            assert_eq!(row["available"], true);
            assert_eq!(row["boot_cached"], id == ls2);
        }
        assert!(orin_models(&link, false)
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["available"] == false));
        save_orin(cache, "n16-kr-v8", &link, true).unwrap();
        assert!(!finish_base(cache, ls2, &link, true).unwrap());
        link["sha256"] = jetson_pick::KR_V8_SHA.into();
        assert!(finish_base(cache, ls2, &link, true).is_err());
        link["orin_ls2_cached"] = true.into();
        link["orin_ls2_stage"] = "ready".into();
        assert_eq!(
            finish_base(cache, ls2, &link, false).unwrap_err(),
            "orin_park_required"
        );
        assert_eq!(jetson_pick::base_choice(cache).unwrap(), "n16-kr-v8");
        assert!(finish_base(cache, ls2, &link, true).unwrap());
        assert_eq!(jetson_pick::base_choice(cache).unwrap(), ls2);
    }

    #[test]
    fn no_park_no_jetson_preference_change() {
        let dir = tempfile::tempdir().unwrap();
        for key in ["default", "n16", "n16-kr-v8", jetson_pick::T6W5_ID] {
            assert_eq!(
                save_orin(dir.path(), key, &serde_json::Value::Null, false).unwrap_err(),
                "orin_park_required"
            );
        }
        assert!(!dir.path().join("orin-model").exists());
    }
    #[test]
    fn retired_internal_t6w5_selection_reports_cd210() {
        let repository = tempfile::tempdir().unwrap();
        let params = Params::open(repository.path(), "params").unwrap();
        params.put(INTERNAL_KEY, b"5").unwrap();
        params
            .put(
                "InternalDrivingModelStatus",
                br#"{"selected":"n16-kr-t6w5","running":"n16-kr-t6w5"}"#,
            )
            .unwrap();

        let status = internal_status(repository.path(), Some(&params));
        assert_eq!(status["selected"], "cd210");
        assert!(status["last"].is_null());
        let models = status["models"].as_array().unwrap();
        let ids: Vec<_> = models.iter().map(|model| model["id"].as_str()).collect();
        assert_eq!(
            ids,
            ["cd210", "cheddar", "popv2", "nd", "dtr6", "scarab"].map(Some)
        );
    }

    #[test]
    fn scarab_keeps_index_six_and_rejects_missing_or_incomplete_qcom_packages() {
        let repository = tempfile::tempdir().unwrap();
        let params = Params::open(repository.path(), "params").unwrap();
        params.put(INTERNAL_KEY, b"6").unwrap();
        params
            .put(
                "InternalDrivingModelStatus",
                br#"{"selected":"scarab","running":"cd210","error":"missing"}"#,
            )
            .unwrap();
        let root = repository.path().join("rust/bin").join(SCARAB_ROOT);
        std::fs::create_dir_all(&root).unwrap();
        for pointer in [None, Some("{}")] {
            if let Some(contents) = pointer {
                std::fs::write(root.join("current.json"), contents).unwrap();
            }
            let status = internal_status(repository.path(), Some(&params));
            assert_eq!(status["selected"], "scarab");
            assert_eq!(status["last"]["running"], "cd210");
            let model = &status["models"][5];
            assert_eq!(model["id"], "scarab");
            assert_eq!(model["available"], false);
            assert_eq!(model["noo"], false);
            assert_eq!(model["blocked_reason"], "scarab_qcom_unavailable");
            assert_eq!(
                select_internal(repository.path(), "scarab").unwrap_err(),
                "scarab_qcom_unavailable"
            );
        }
    }

    #[test]
    fn ls2_preparation_preserves_v8_and_post_rechecks_usb_and_park() {
        let cache = tempfile::tempdir().unwrap();
        let dir = cache.path();
        let id = jetson_pick::LS2_ID;
        let mut link = serde_json::json!({"state":"ready","transport":"usb",
            "orin_ls2_cached":false,"orin_ls2_stage":"downloading"});
        save_orin(dir, "n16-kr-v8", &link, true).unwrap();
        let entry = |state: &serde_json::Value| {
            orin_models(state, true)
                .as_array()
                .unwrap()
                .iter()
                .find(|m| m["id"] == id)
                .unwrap()
                .clone()
        };
        assert_eq!(entry(&link)["stage"], "downloading");
        assert_eq!(entry(&link)["available"], false);
        assert!(save_orin(dir, id, &link, true).is_err());
        let mut full = link.clone();
        full["orin_ls2_stage"] = serde_json::json!("failed");
        full["orin_ls2_error"] = serde_json::json!("orin_cache_full");
        assert_eq!(entry(&full)["preparation_error"], "orin_cache_full");
        assert!(save_orin(dir, id, &full, true).is_err());
        full["orin_ls2_error"] = serde_json::json!("orin_download_failed");
        assert_eq!(entry(&full)["preparation_error"], "orin_download_failed");
        link["orin_ls2_cached"] = serde_json::json!(true);
        link["orin_ls2_stage"] = serde_json::json!("cached");
        assert_eq!(entry(&link)["available"], true);
        assert_eq!(entry(&link)["can_verify"], false);
        assert!(save_orin(dir, id, &link, false).is_err());
        assert!(jetson_pick::request_ls2_verification(dir, &link, false).is_err());
        let mut error = link.clone();
        error["orin_ls2_error"] = serde_json::json!("orin_engine_error");
        assert_eq!(entry(&error)["available"], false);
        assert!(save_orin(dir, id, &error, true).is_err());
        assert!(jetson_pick::request_ls2_verification(dir, &error, true).is_err());
        assert_eq!(jetson_pick::read(dir).unwrap(), "n16-kr-v8");
        let direct = tempfile::tempdir().unwrap();
        link["state"] = serde_json::json!("loading");
        assert_eq!(entry(&link)["available"], true);
        assert_eq!(entry(&link)["can_verify"], false);
        save_orin(direct.path(), "n16", &link, true).unwrap();
        save_orin(direct.path(), id, &link, true).unwrap();
        assert_eq!(jetson_pick::read(direct.path()).unwrap(), id);
        let pending = tempfile::tempdir().unwrap();
        jetson_pick::request_ls2_verification(pending.path(), &link, true).unwrap();
        assert_eq!(jetson_pick::read(pending.path()).unwrap(), id);
        link["orin_ls2_stage"] = serde_json::json!("ready");
        assert_eq!(entry(&link)["available"], true);
        assert_eq!(entry(&link)["sha256"], jetson_pick::LS2_SHA);
        assert!(save_orin(dir, id, &link, false).is_err());
        let mut stale = link.clone();
        stale["transport"] = serde_json::json!("tcp");
        assert!(save_orin(dir, id, &stale, true).is_err());
        assert_eq!(select_internal(dir, id).unwrap_err(), "ls2_jetson_only");
        assert_eq!(jetson_pick::read(dir).unwrap(), "n16-kr-v8");
        save_orin(dir, id, &link, true).unwrap();
        assert_eq!(jetson_pick::read(dir).unwrap(), id);
    }

    #[test]
    fn springbok_listing_and_post_require_park_and_recheck_the_live_usb_engine() {
        let cache = tempfile::tempdir().unwrap();
        let dir = cache.path();
        let id = jetson_pick::SPRINGBOK_ID;
        let link = serde_json::json!({"state":"ready","transport":"usb",
            "orin_t6w5_cached":true,"orin_springbok_cached":true});
        save_orin(dir, jetson_pick::T6W5_ID, &link, true).unwrap();
        let entry = |state: &serde_json::Value, parked| {
            orin_models(state, parked)
                .as_array()
                .unwrap()
                .iter()
                .find(|m| m["id"] == id)
                .unwrap()
                .clone()
        };
        let choice = entry(&link, true);
        assert_eq!(choice["available"], true);
        assert_eq!(choice["noo"], false);
        assert_eq!(choice["sha256"], jetson_pick::SPRINGBOK_SHA);
        let mut unhealthy = link.clone();
        unhealthy["telemetry"]["carrot_health"]["severity"] = serde_json::json!("error");
        let mut timeout = link.clone();
        timeout["orin_springbok_error"] = serde_json::json!("orin_engine_timeout");
        for (state, parked, reason) in [
            (&link, false, "orin_park_required"),
            (&serde_json::Value::Null, true, "orin_engine_unavailable"),
            (&unhealthy, true, "orin_engine_unavailable"),
            (&timeout, true, "orin_engine_timeout"),
        ] {
            assert_eq!(entry(state, parked)["blocked_reason"], reason);
            assert_eq!(save_orin(dir, id, state, parked).unwrap_err(), reason);
            assert_eq!(jetson_pick::read(dir).unwrap(), jetson_pick::T6W5_ID);
        }
        save_orin(dir, id, &link, true).unwrap();
        assert_eq!(jetson_pick::read(dir).unwrap(), id);
        assert_eq!(
            select_internal(cache.path(), id).unwrap_err(),
            "springbok_jetson_only"
        );
        save_orin(dir, jetson_pick::T6W5_ID, &link, true).unwrap();
        assert_eq!(jetson_pick::read(dir).unwrap(), jetson_pick::T6W5_ID);
    }

    #[test]
    fn r2_requires_a_ready_host_and_explicit_choice_and_can_return_to_base() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path();
        let id = jetson_pick::R2_ID;
        let mut link = serde_json::json!({"transport":"usb","state":"ready","orin_nx4_local":true,"orin_nx4_mode":"base","orin_grid8_ready":[jetson_pick::NOO_V8_ID]});
        let row = |link: &serde_json::Value, parked| {
            orin_models(link, parked)
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["id"] == id)
                .unwrap()
                .clone()
        };
        assert_eq!(row(&link, true)["installed"], false);
        assert!(orin_models(&link, true)
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["id"] == jetson_pick::NOO_V8_ID));
        assert!(select_local(cache, id, &link, true).is_err());
        assert!(!parallax::profile(cache).requested);
        link["orin_grid8_ready"] = serde_json::json!([id, jetson_pick::NOO_V8_ID]);
        assert_eq!(row(&link, false)["available"], false);
        assert_eq!(row(&link, true)["available"], true);
        assert!(select_local(cache, id, &link, false).is_err());
        assert!(save_orin(cache, id, &link, true).is_err());
        select_local(cache, id, &link, true).unwrap();
        assert_eq!(parallax::profile(cache).requested_id, Some(id));
        link["sha256"] = jetson_pick::R2_SHA.into();
        assert!(via_base(&link, jetson_pick::LS2_ID));
        assert!(!finish_base(cache, jetson_pick::LS2_ID, &link, true).unwrap());
        for parked in [true, false] {
            let models = orin_models(&link, parked);
            let rows = models.as_array().unwrap();
            assert!(!rows.iter().any(|m| m["id"] == jetson_pick::NOO_V8_ID));
            assert!(rows
                .iter()
                .any(|m| m["id"] == jetson_pick::LS2_ID && m["available"] == parked));
        }
        assert!(select_local(cache, jetson_pick::NOO_V8_ID, &link, true).is_err());
        assert_eq!(parallax::profile(cache).requested_id, Some(id));
    }

    #[test]
    fn parallax_is_parked_usb_only_and_keeps_the_previous_ls2_chain() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path();
        let previous = "ls2-nav-v2-a0:springbok-1-0:n16-kr-v8";
        std::fs::write(cache.join("orin-model"), previous).unwrap();
        let mut link = serde_json::json!({"transport":"usb","state":"ready","orin_nx4_local":true,"orin_nx4_mode":"base","orin_grid8_ready":[jetson_pick::PARALLAX421_ID,jetson_pick::NOO_V8_ID]});
        for id in [jetson_pick::PARALLAX421_ID, jetson_pick::NOO_V8_ID] {
            assert!(select_internal(cache, id).is_err());
            assert!(save_orin(cache, id, &link, true).is_err());
            assert!(select_local(cache, id, &link, false).is_err());
            let menu = orin_models(&link, true);
            let rows = menu.as_array().unwrap();
            assert!(!rows.iter().any(|m| m["id"] == jetson_pick::PARALLAX_ID));
            let row = rows.iter().find(|m| m["id"] == id).unwrap();
            assert_eq!(row["available"], true);
            assert_eq!(row["noo"], id == jetson_pick::NOO_V8_ID);
            select_local(cache, id, &link, true).unwrap();
            assert_eq!(parallax::profile(cache).requested_id, Some(id));
        }
        link["orin_grid8_ready"] = serde_json::json!([]);
        assert!(select_local(cache, jetson_pick::PARALLAX421_ID, &link, true).is_err());
        assert_eq!(
            parallax::profile(cache).requested_id,
            Some(jetson_pick::NOO_V8_ID)
        );
        assert_eq!(jetson_pick::read(cache).unwrap(), jetson_pick::LS2_ID);
        parallax::save(cache, false, true).unwrap();
        assert!(!parallax::profile(cache).requested);
        assert_eq!(
            std::fs::read_to_string(cache.join("orin-model")).unwrap(),
            previous
        );
    }

    #[test]
    fn internal_action_rejects_t6w5() {
        assert_eq!(
            select_internal(Path::new("."), jetson_pick::T6W5_ID).unwrap_err(),
            "t6w5_jetson_only"
        );
    }
}

#[cfg(test)]
#[test]
fn local_choice_does_not_fall_through_to_an_official_update() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path();
    let id = jetson_pick::PARALLAX_ID;
    let mut link = serde_json::json!({"transport":"usb","state":"ready","orin_parallax_ready":true,"orin_nx4_local":true});
    assert!(save_orin(cache, id, &link, true).is_err());
    assert!(select_local(cache, id, &link, false).is_err());
    assert!(select_local(cache, jetson_pick::LS2_ID, &link, true).is_err());
    assert!(!parallax::profile(cache).requested);
    assert!(select_local(cache, id, &link, true).is_err());
    link["orin_nx4_local"] = false.into();
    assert!(select_local(cache, id, &link, true).is_err());
    assert!(save_orin(cache, id, &link, true).is_err());
    parallax::save(cache, false, true).unwrap();
    assert_eq!(parallax::profile(cache), parallax::Profile::default());
}
