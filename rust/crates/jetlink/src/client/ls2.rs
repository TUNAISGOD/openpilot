//! Parked LS2 provisioning is independent of the saved driving model.
use super::{model_cache, Client, OrinEngine, Transport};
use crate::{
    jetson_pick::{self, LS2_NAME, LS2_SHA, LS2_URL},
    model_spec::ModelSpec,
    Deadline, Error,
};
use serde_json::{json, Value};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{mpsc, Arc},
    time::Duration,
};

// Older hosts only list models with valid sidecars. That inventory cannot
// reveal hidden .plan files, so also check the artifact count when offered.
const KEEP_PLANS: usize = 6;

pub(super) fn cache_full(hello: &Value, models: &[Value]) -> bool {
    models.len() >= KEEP_PLANS
        || hello
            .get("cached_artifact_count")
            .is_some_and(|n| n.as_u64().is_none_or(|count| count >= KEEP_PLANS as u64))
}

pub(super) const BUILD_TIMEOUT: Duration = Duration::from_secs(900);
#[cfg(not(test))]
pub(super) const LOAD_TIMEOUT: Duration = Duration::from_secs(180);
#[cfg(test)]
pub(super) const LOAD_TIMEOUT: Duration = Duration::from_millis(200);
// Keep the original marker name for builds interrupted before an upgrade.
const INSTALLING: &str = "ls2-install-boot";
const RESTORED: &str = "ls2-restored-boot";

/// Pauses before asking again for an engine the host had no memory for. On
/// the NX4 Orin three loads in the 3 s after a build all failed and the same
/// engine loaded 13 s later. Only used while parked.
#[cfg(not(test))]
pub(super) const MEMORY_WAITS: [Duration; 3] = [
    Duration::from_secs(3),
    Duration::from_secs(5),
    Duration::from_secs(8),
];
#[cfg(test)]
pub(super) const MEMORY_WAITS: [Duration; 3] = [Duration::from_millis(1); 3];

/// TensorRT reports a load it cannot allocate as a failed deserialization.
pub(super) fn memory_failure(state: &Value) -> bool {
    state["detail"].as_str().is_some_and(|detail| {
        let detail = detail.to_ascii_lowercase();
        detail.contains("failed to deserialize engine")
            || detail.contains("out of memory")
            || detail.contains("outofmemory")
            || detail.contains("memoryerror")
            || detail.contains("memory allocation failed")
            || detail.contains("cudaerrormemoryallocation")
            || detail.contains("cannot allocate memory")
    })
}

pub(super) fn preparing(state: &Value) -> bool {
    matches!(
        state["state"].as_str(),
        Some("loading" | "building" | "warming")
    )
}

pub(super) fn healthy(telemetry: &Value) -> bool {
    let health = &telemetry["carrot_health"];
    telemetry["severity"] != "error"
        && matches!(health["severity"].as_str(), Some("ok" | "warning"))
        && health
            .get("age_s")
            .is_none_or(|age| age.as_f64().is_some_and(|age| (0.0..3.0).contains(&age)))
}

/// An unhealthy HELLO held back a plan the host lists. Offer it again once
/// the host itself reports that it recovered; any other LS2 outcome stands.
pub(super) fn release_health_hold(status: &mut Value) {
    if status["orin_ls2_health_hold"] != true || !healthy(&status["telemetry"]) {
        return;
    }
    if status["orin_ls2_error"] == "orin_warmup_failed" {
        // Restore the manual retry option only. The warmup fault still stands.
        status["orin_ls2_cached"] = json!(true);
        status["orin_ls2_health_hold"] = json!(false);
    } else if status["orin_ls2_error"] == "orin_engine_unavailable" {
        status["orin_ls2_cached"] = json!(true);
        status["orin_ls2_stage"] = json!("cached");
        status["orin_ls2_error"] = Value::Null;
        status["orin_ls2_health_hold"] = json!("released");
    }
}

/// jetlinkd holds the exclusive owner lock. Persist before ENGINE_REQ: the
/// server can build from its own ONNX and keeps building across disconnects.
fn first_attempt(cache: &Path, boot: &str, parked: bool) -> io::Result<bool> {
    if boot.is_empty() {
        return Err(io::Error::other("unknown Jetlink boot"));
    }
    let tag = format!("{boot} {LS2_SHA}");
    for marker in [INSTALLING, RESTORED] {
        match fs::read_to_string(cache.join(marker)) {
            Ok(old) if old == tag => return Ok(false),
            Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err),
            _ => {}
        }
    }
    if parked {
        fs::create_dir_all(cache)?;
        let mut file = tempfile::NamedTempFile::new_in(cache)?;
        file.write_all(tag.as_bytes())?;
        file.as_file().sync_all()?;
        file.persist(cache.join(INSTALLING))?;
        fs::File::open(cache)?.sync_all()?;
    }
    Ok(true)
}

/// Only a verified, warmed Orin session settles an outstanding attempt.
/// Renaming preserves its original boot ID for the one-attempt limit.
pub(super) fn finish_restore(cache: &Path) -> io::Result<()> {
    let pending = cache.join(INSTALLING);
    if pending.try_exists()? {
        fs::rename(pending, cache.join(RESTORED))?;
        fs::File::open(cache)?.sync_all()?;
    }
    Ok(())
}

#[test]
fn ls2_does_not_claim_an_attempt_while_moving_and_retries_on_a_new_boot() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path();
    assert!(first_attempt(cache, "first", false).unwrap());
    assert!(first_attempt(cache, "first", true).unwrap());
    assert!(!first_attempt(cache, "first", false).unwrap());
    assert!(!first_attempt(cache, "first", true).unwrap());
    finish_restore(cache).unwrap();
    assert!(!first_attempt(cache, "first", true).unwrap());
    assert!(first_attempt(cache, "next", true).unwrap());
    assert!(!first_attempt(cache, "next", true).unwrap());
    assert!(first_attempt(cache, "", true).is_err());
}

impl<T: Transport> Client<T> {
    /// The saved pick is LS2 but the HELLO was unhealthy, so another engine
    /// is driving. Rejoin once the host has recovered (parked callers only).
    pub(super) fn ls2_resumable(&self) -> bool {
        self.app.as_ref().is_some_and(|app| {
            app.orin_key.as_deref() == Some(jetson_pick::LS2_ID) && !app.ls2_retry && app.parked()
        }) && self
            .session
            .as_ref()
            .is_some_and(|session| session.spec.sha256 != LS2_SHA)
            && self.status.lock().is_ok_and(|status| {
                status["orin_ls2_health_hold"] == "released"
                    && status["orin_ls2_stage"] == "cached"
                    && status["orin_ls2_error"].is_null()
                    && healthy(&status["telemetry"])
            })
    }

    /// Keep the park guard through the retry, its reply and warmup. The
    /// owner must also be able to stop us within its two-second budget.
    pub(super) fn wait_parked(
        &mut self,
        wait: Duration,
        deadline: Deadline,
    ) -> Result<bool, Error> {
        self.app.as_mut().ok_or(Error::Closed)?.parked_setup = true;
        self.require_setup()?;
        if deadline.remaining()? <= wait {
            return Ok(false);
        }
        let until = Deadline::after(wait)?;
        while let Ok(left) = until.remaining() {
            std::thread::sleep(left.min(Duration::from_millis(100)));
            self.require_setup()?;
        }
        Ok(deadline.remaining().is_ok())
    }

    /// A Jetson build can outlive a comma reboot. Check for unfinished work
    /// before health or capability checks can skip the parked recovery guard.
    pub(super) fn ls2_restore_deadline(
        &mut self,
        hello: &Value,
    ) -> Result<Option<Deadline>, Error> {
        let app = self.app.as_mut().ok_or(Error::Closed)?;
        if hello["loaded"].as_str().is_some_and(super::valid_sha)
            || !app.cache.join(INSTALLING).try_exists()?
        {
            return Ok(None);
        }
        if !app.parked() {
            return Err(Error::Contract("park before restoring the Orin model"));
        }
        if !self.jetson_peer
            || hello["backend"] != "trt"
            || !crate::physical::legacy_usb_peer(hello)
            || !hello["cached_models"].is_array()
        {
            return Err(Error::Contract("invalid Orin recovery HELLO"));
        }
        app.parked_setup = true;
        self.ls2_stage("building");
        Ok(Some(Deadline::after(BUILD_TIMEOUT)?))
    }

    fn recovery_hello(&mut self, payload: &[u8], until: Deadline) -> Result<Value, Error> {
        self.require_upload()?;
        let deadline = Deadline(until.0.min(Deadline::after(Duration::from_secs(2))?.0));
        deadline.remaining()?;
        let seq = self.send(1, payload, deadline)?;
        let hello: Value = serde_json::from_slice(&self.expect_setup(2, seq, deadline)?.payload)?;
        if hello["protocol"].as_u64() != Some(self.transport.version() as u64)
            || hello["carrot_host"] != "jetson"
            || hello["backend"] != "trt"
            || !crate::physical::legacy_usb_peer(&hello)
            || hello["carrot_boot_update_v1"] == true
            || !hello["cached_models"].is_array()
        {
            return Err(Error::Contract("invalid Orin recovery HELLO"));
        }
        if let Some(check) = &self.hello_check {
            check(&hello)?;
        }
        Ok(hello)
    }

    // HELLO resets Session.request, so "none" does not prove that a worker
    // stopped. tools/jetlink/model_library.py returns an inventory only when
    // the worker is idle. Query it offroad with an empty deletion list.
    fn recovery_idle(&mut self, hello: &Value, until: Deadline) -> Result<bool, Error> {
        if hello["engine_state"] != "none"
            || hello["carrot_model_library_v1"] != true
            || !self.app.as_ref().is_some_and(|app| (app.parked)())
        {
            return Ok(false);
        }
        self.require_upload()?;
        let deadline = Deadline(until.0.min(Deadline::after(Duration::from_secs(2))?.0));
        deadline.remaining()?;
        let seq = self.send(0x4040, br#"{"delete":[]}"#, deadline)?;
        let reply = self.expect_setup(0x4041, seq, deadline)?;
        let inventory: Value = serde_json::from_slice(&reply.payload)?;
        Ok(inventory["error"].is_null()
            && inventory["models"].is_object()
            && inventory["deleted"].as_array().is_some_and(Vec::is_empty))
    }

    // An interrupted build can still own the GPU without a finished sidecar.
    // Do not queue Springbok behind it or restart an unlisted build. A new
    // HELLO reads the inventory without asking the host to load any engine.
    pub(super) fn wait_ls2_inventory(
        &mut self,
        payload: &[u8],
        hello: &mut Value,
        until: Deadline,
    ) -> Result<(), Error> {
        let app = self.app.as_ref().ok_or(Error::Closed)?;
        if app.orin_key.as_deref() != Some(jetson_pick::LS2_ID)
            || jetson_pick::ls2_warmup_blocked(&app.cache)?
        {
            return Ok(());
        }
        let mut refreshed = false;
        while hello["loaded"].is_null()
            && hello["stateful_v2"] == true
            && hello["carrot_nav_u8_v1"] == true
            && hello["engine_state"] != "failed"
            && !jetson_pick::health_error(hello)
            && !jetson_pick::ls2_listed_on_peer(hello)
        {
            if refreshed && !self.wait_parked(Duration::from_secs(2), until)? {
                return Err(Error::Deadline);
            }
            let idle = self.recovery_idle(hello, until)?;
            // Recheck after the idle observation: the job may just have
            // finished and published a plan since the previous inventory.
            *hello = self.recovery_hello(payload, until)?;
            let app = self.app.as_ref().ok_or(Error::Closed)?;
            if app.orin_changed() {
                return Err(Error::Contract("Orin selection changed during recovery"));
            }
            self.report("loading", "hello", Some(hello), None);
            if !jetson_pick::health_error(hello) {
                if idle
                    && hello["engine_state"] == "none"
                    && !jetson_pick::ls2_listed_on_peer(hello)
                {
                    self.ls2_failed("orin_engine_unavailable");
                    break;
                }
                self.ls2_stage("building");
            }
            refreshed = true;
        }
        Ok(())
    }

    /// The worker reports the outcome for the queued driving model, even if
    /// LS2 failed. Only a fresh inventory tells us whether the plan landed.
    pub(super) fn refresh_ls2_cache(
        &mut self,
        payload: &[u8],
        spec: &ModelSpec,
        until: Deadline,
        held_on_hello: bool,
    ) -> Result<(), Error> {
        let hello = self.recovery_hello(payload, until)?;
        if hello["loaded"] != spec.sha256 {
            return Err(Error::Contract("invalid Orin recovery HELLO"));
        }
        let cached = jetson_pick::ls2_cached_on_peer(&hello);
        if spec.sha256 == LS2_SHA && !cached && jetson_pick::ls2_listed_on_peer(&hello) {
            return Err(self.ls2_host_recovering(&hello));
        }
        if let Ok(mut status) = self.status.lock() {
            status["orin_ls2_cached"] = json!(cached);
            if status["orin_ls2_error"].is_null()
                || status["orin_ls2_error"] == "orin_warmup_failed"
            {
                status["orin_ls2_health_hold"] =
                    json!(!cached && jetson_pick::ls2_listed_on_peer(&hello));
            }
            if status["orin_ls2_error"].is_null() {
                if cached && held_on_hello {
                    status["orin_ls2_health_hold"] = json!("released");
                }
                status["orin_ls2_stage"] = json!(if cached { "cached" } else { "failed" });
                status["orin_ls2_error"] = json!((!cached).then_some("orin_engine_unavailable"));
            }
        }
        // Session._greet clears Session.request. Rebind only the confirmed
        // resident engine before the first warmup frame, never restart LS2.
        if spec.sha256 == LS2_SHA {
            if !cached {
                return Err(Error::Contract("LS2 unavailable after recovery HELLO"));
            }
            self.ls2_stage("building");
        }
        let (seq, mut state) = self.request_parked_engine(spec, Some(until))?;
        if spec.sha256 == LS2_SHA {
            state = self.wait_parked_engine(spec, state, Some(seq), until)?;
        }
        if !matches!(Self::verified_orin(state, spec)?, OrinEngine::Ready(_)) {
            return Err(Error::Contract("Orin model changed after recovery HELLO"));
        }
        Ok(())
    }

    pub(super) fn ls2_host_recovering(&self, hello: &Value) -> Error {
        if let Ok(mut status) = self.status.lock() {
            // The web displays the preparing model by SHA. This is never ready.
            status["sha256"] = json!(LS2_SHA);
            status["model"] = json!(LS2_NAME);
            status["orin_hello_error"] = json!(true);
            status["orin_springbok_cached"] = json!(jetson_pick::springbok_cached_on_peer(hello));
            status["orin_ls2_cached"] = json!(false);
            status["orin_ls2_stage"] = json!("waiting");
            status["orin_ls2_error"] = Value::Null;
            status["orin_ls2_health_hold"] = json!(true);
            status["preparation"] = json!({"stage":"waiting","message":"Jetson 상태 회복 대기 중"});
        }
        Error::Contract("orin_ls2_host_recovering")
    }

    pub(super) fn ls2_stage(&self, stage: &str) {
        if let Ok(mut status) = self.status.lock() {
            status["orin_ls2_stage"] = json!(stage);
            status["orin_ls2_error"] = Value::Null;
            status["orin_ls2_health_hold"] = json!(false);
            if stage == "ready" {
                status["orin_ls2_cached"] = json!(true);
            } else {
                status["preparation"] = json!({"stage":stage,"message":LS2_NAME});
            }
        }
    }

    pub(super) fn ls2_failed(&self, reason: &'static str) {
        if let Ok(mut status) = self.status.lock() {
            status["orin_ls2_stage"] = json!("failed");
            status["orin_ls2_error"] = json!(reason);
            if reason != "orin_warmup_failed" || status["orin_ls2_health_hold"] != true {
                status["orin_ls2_health_hold"] = json!(false);
            }
        }
    }

    /// Called only after the physical check and boot gate, on an Orin USB
    /// runtime. A cache hit costs no engine switch. A manual pick must still
    /// pass prepare_orin's full contract check and the normal session warmup.
    pub(super) fn ensure_ls2(
        &mut self,
        hello: &mut Value,
        parked: bool,
    ) -> Result<Option<Value>, Error> {
        let Some(models) = hello["cached_models"].as_array() else {
            return Ok(None);
        };
        // A listed plan needs no provisioning. choices() checks whether
        // this peer and its current health permit using it.
        if models.iter().any(|sha| sha == LS2_SHA)
            || !self.transport.gadget()
            || !self.jetson_peer
            || !jetson_pick::ls2_capable_peer(hello)
            || jetson_pick::health_error(hello)
        {
            return Ok(None);
        }
        let cache = &self.app.as_ref().ok_or(Error::Closed)?.cache;
        if cache_full(hello, models) {
            self.ls2_failed("orin_cache_full");
            return Ok(None);
        }
        if !models
            .iter()
            .all(|sha| sha.as_str().is_some_and(super::valid_sha))
        {
            self.ls2_failed("orin_engine_unavailable");
            return Ok(None);
        }
        let Ok(spec) = jetson_pick::ls2_spec() else {
            self.ls2_failed("orin_contract_unverified");
            return Ok(None);
        };
        if parked {
            // A malformed saved fallback must not leave the host on LS2.
            jetson_pick::resolve(cache)?;
            self.require_upload()?;
        }
        let app = self.app.as_mut().ok_or(Error::Closed)?;
        let attempt = fs::read_to_string("/proc/sys/kernel/random/boot_id")
            .and_then(|boot| first_attempt(&app.cache, boot.trim(), parked));
        if !matches!(attempt, Ok(true)) {
            self.ls2_failed("orin_engine_unavailable");
            return Ok(None);
        }
        if !parked {
            app.orin_pending = true;
            return Ok(None);
        }
        app.parked_setup = true;
        // Never let the saved choice rely on a stale "loaded" after our probe.
        hello["loaded"] = Value::Null;
        self.ls2_stage("building");
        self.app.as_mut().ok_or(Error::Closed)?.ls2_installing = true;
        let result = self.install_ls2(&spec, LS2_URL);
        let app = self.app.as_mut().ok_or(Error::Closed)?;
        app.ls2_installing = false;
        // Apply a pick made during the install without another reconnect.
        app.orin_key = Some(jetson_pick::read(&app.cache)?);
        self.require_upload()?;
        match result {
            Ok(OrinEngine::Ready(state)) => {
                hello["loaded"] = json!(LS2_SHA);
                hello["cached_models"]
                    .as_array_mut()
                    .ok_or(Error::Closed)?
                    .push(json!(LS2_SHA));
                // A completed build can fill the last slot before our next HELLO.
                if let Some(count) = hello["cached_artifact_count"].as_u64() {
                    hello["cached_artifact_count"] = json!(count.saturating_add(1));
                }
                if let Ok(mut status) = self.status.lock() {
                    super::parallax_inventory(&mut status, hello);
                }
                self.ls2_stage("ready");
                Ok(Some(state))
            }
            Ok(OrinEngine::Unavailable(reason)) => {
                self.ls2_failed(reason);
                Ok(None)
            }
            Err(Error::Contract("preparation peer error")) => {
                self.ls2_failed("orin_engine_error");
                Ok(None)
            }
            // A broken or partially written USB message requires a fresh HELLO.
            Err(err) => Err(err),
        }
    }

    fn request_parked_engine(
        &mut self,
        spec: &ModelSpec,
        until: Option<Deadline>,
    ) -> Result<(u32, Value), Error> {
        self.require_upload()?;
        let deadline = Deadline::after(if spec.sha256 == LS2_SHA {
            LOAD_TIMEOUT
        } else {
            Duration::from_secs(60)
        })?;
        let deadline = until.map_or(deadline, |until| Deadline(until.0.min(deadline.0)));
        let request =
            json!({"sha256":spec.sha256,"nbytes":spec.nbytes,"frame_skip":spec.frame_skip});
        deadline.remaining()?;
        let seq = self.send(
            3,
            &serde_json::to_vec(&request)?,
            Deadline(deadline.0.min(Deadline::after(Duration::from_secs(2))?.0)),
        )?;
        let reply = self.expect_setup(4, seq, deadline)?;
        Ok((seq, serde_json::from_slice(&reply.payload)?))
    }

    pub(super) fn engine_progress(&self, payload: &[u8]) {
        if let Ok(progress) = serde_json::from_slice::<Value>(payload) {
            if let Some(fraction) = progress["frac"].as_f64() {
                if let Ok(mut status) = self.status.lock() {
                    status["preparation"]["fraction"] = json!(fraction.clamp(0., 1.));
                }
            }
        }
    }

    // A queued request can first report another engine's preload. New
    // hosts start the requested engine themselves. Older ones may only
    // announce the preload's completion. Reassert once within budget.
    pub(super) fn wait_parked_engine(
        &mut self,
        spec: &ModelSpec,
        mut state: Value,
        mut seq: Option<u32>,
        until: Deadline,
    ) -> Result<Value, Error> {
        let mut reissued = false;
        while preparing(&state) {
            self.require_upload()?;
            let msg = self.receive_setup(until)?;
            match msg.header.kind {
                4 if msg.header.sequence == 0 || Some(msg.header.sequence) == seq => {
                    let next: Value = serde_json::from_slice(&msg.payload)?;
                    if next["sha256"] == spec.sha256 {
                        state = next;
                    } else if !reissued
                        && next["state"] == "ready"
                        && next["sha256"].as_str().is_some_and(super::valid_sha)
                        && next["sha256"] == state["sha256"]
                    {
                        let (retry, reply) = self.request_parked_engine(spec, Some(until))?;
                        seq = Some(retry);
                        state = reply;
                        reissued = true;
                    } else if Some(msg.header.sequence) == seq {
                        state = next;
                    }
                }
                7 => self.engine_progress(&msg.payload),
                14 => return Err(Error::Contract("preparation peer error")),
                _ => {}
            }
        }
        Ok(state)
    }

    pub(super) fn install_ls2(&mut self, spec: &ModelSpec, url: &str) -> Result<OrinEngine, Error> {
        let (seq, mut state) = self.request_parked_engine(spec, None)?;
        let mut reply_seq = Some(seq);
        let mut downloaded = None;
        let mut deadline = Deadline::after(BUILD_TIMEOUT)?;
        loop {
            state = self.wait_parked_engine(spec, state, reply_seq, deadline)?;
            self.require_upload()?;
            if state["sha256"] != spec.sha256 {
                return Ok(OrinEngine::Unavailable("orin_engine_rejected"));
            }
            match state["state"].as_str() {
                Some("ready") => {
                    let engine = Self::verified_orin(state, spec)?;
                    if matches!(engine, OrinEngine::Ready(_)) {
                        if let Some(path) = downloaded {
                            let _ = fs::remove_file(path);
                        }
                    }
                    return Ok(engine);
                }
                Some("need_upload") if downloaded.is_none() => {
                    self.ls2_stage("downloading");
                    let path = match self.ls2_file(spec, url) {
                        Ok(path) => path,
                        Err(Error::Contract("LS2 download failed")) => {
                            return Ok(OrinEngine::Unavailable("orin_download_failed"))
                        }
                        Err(err) => return Err(err),
                    };
                    // Reconfirm after a long download. Never upload into a
                    // different request, or restart a build already in flight.
                    let (seq, reply) = self.request_parked_engine(spec, None)?;
                    reply_seq = Some(seq);
                    state = reply;
                    if state["sha256"] == spec.sha256 && state["state"] == "need_upload" {
                        self.ls2_stage("uploading");
                        state = self.upload_model(&path, spec, &state)?;
                        reply_seq = None;
                    }
                    downloaded = Some(path);
                    self.ls2_stage("building");
                    deadline = Deadline::after(BUILD_TIMEOUT)?;
                }
                _ => return Ok(OrinEngine::Unavailable("orin_engine_unavailable")),
            }
        }
    }

    /// The installed host keeps its USB IN request pending while idle. Leave
    /// the transport with the owner and keep it cancellable even if a NAS
    /// connect/read blocks longer than the owner's two-second shutdown budget.
    fn ls2_file(&mut self, spec: &ModelSpec, url: &str) -> Result<PathBuf, Error> {
        self.require_upload()?;
        let cache = self.app.as_ref().ok_or(Error::Closed)?.cache.clone();
        let spec = spec.clone();
        let url = url.to_owned();
        let live = Arc::new(());
        let session = Arc::downgrade(&live);
        let (send, recv) = mpsc::channel();
        let status = Arc::clone(&self.status);
        std::thread::Builder::new()
            .name("jetlink-ls2".into())
            .spawn(move || {
                crate::platform::background();
                let result = model_cache::model_file_from(
                    &cache,
                    &spec,
                    &url,
                    || {
                        if session.strong_count() != 0 {
                            Ok(())
                        } else {
                            Err(Error::Closed)
                        }
                    },
                    |_, fraction| {
                        if let Ok(mut status) = status.lock() {
                            if session.strong_count() != 0
                                && status["orin_ls2_stage"] == "downloading"
                            {
                                status["preparation"]["fraction"] = json!(fraction);
                            }
                        }
                    },
                );
                // Do not forward HTTP errors (which may contain the private URL).
                let _ = send.send(result.map_err(|_| Error::Contract("LS2 download failed")));
            })?;
        let deadline = Deadline::after(Duration::from_secs(1800))?;
        loop {
            deadline.remaining()?;
            self.require_upload()?;
            self.provision_wifi(false)?;
            match recv.recv_timeout(Duration::from_millis(200)) {
                Ok(result) => return result,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err(Error::Closed),
            }
        }
    }
}
