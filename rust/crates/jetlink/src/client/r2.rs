//! Requalify a previously parked r2 without selecting a runtime or loading a plan.
use super::{
    grid8_inventory, ls2, negotiate_grid8, nx4_available, nx4_mode, AppSelection, Client, Grid8,
    OrinEngine, Transport, PROBE_KEY,
};
use crate::{
    jetson_pick,
    model_spec::ModelSpec,
    parallax::{self, LocalBoot, LocalRequest},
    px420_wire as px, selection, Deadline, Error,
};
use serde_json::{json, Value};
use std::{
    fs::File,
    io::{Read, Write},
    net::Ipv4Addr,
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

const R2: Grid8 = Grid8::NooV8R2;
const PARK: &str = "park before changing the Orin model";
const APPROVAL: &str = "nx4-r2-parked-v1.json";
const RELEASE: &str = include_str!("../../../../../tools/jetlink/nx4_ccnc/jetson-release.json");
const SIGNATURE: &str =
    include_str!("../../../../../tools/jetlink/nx4_ccnc/jetson-release.json.sig");

// The USB capability, plan and source are shared by releases 7, 8 and 9.
// Bind the parked choice (including its inode/mtime) to the exact paired release.
fn approval(request: LocalRequest) -> Value {
    json!({"request":request,"profile":R2.id(),"capability":R2.capability(),
        "source":R2.source(),"model":R2.model(),"spec":R2.spec_sha(),
        "plan":px::R2_PLAN_SHA,"release":RELEASE.trim()})
}

fn healthy(telemetry: &Value) -> bool {
    ls2::healthy(telemetry) && telemetry["carrot_health"]["severity"] == "ok"
}

fn eligible(hello: &Value) -> bool {
    nx4_available(hello)
        && nx4_mode(hello) == Some(R2.id())
        && jetson_pick::orin_peer(hello)
        && hello["carrot_nav_u8_v1"] == true
        && hello.get(PROBE_KEY).is_none()
        && hello["cached_models"] == json!([R2.model()])
        && matches!(
            hello["engine_state"].as_str(),
            Some("none" | "ready" | "loading" | "warming")
        )
        && hello.get("loaded").is_some()
        && (hello["loaded"].is_null() || hello["loaded"] == R2.model())
        && grid8_inventory(hello).is_some_and(|ids| ids.contains(&R2.id()))
        && negotiate_grid8(R2, hello).is_ok()
}

impl AppSelection {
    fn approved_r2(&self) -> Result<bool, Error> {
        let Some(request) = self.nx4_request else {
            return Ok(false);
        };
        let saved = parallax::profile(&self.cache);
        if self.isolated_probe()
            || !request.to_px
            || self.orin_selection_changed()
            || saved.failed
            || saved.requested_id != Some(R2.id())
            || parallax::local_request(&self.cache)? != request
            || selection::approved(&self.cache)? != Some(R2.spec()?)
        {
            return Ok(false);
        }
        let Ok(file) = File::open(self.cache.join(APPROVAL)) else {
            return Ok(false);
        };
        let mut bytes = Vec::new();
        Ok(file.take(4097).read_to_end(&mut bytes).is_ok()
            && bytes == serde_json::to_vec(&approval(request))?)
    }
}

impl<T: Transport> Client<T> {
    pub(super) fn activate_r2(&mut self, hello: &Value, driving: bool) -> Result<(), Error> {
        if driving {
            self.confirm_drive_r2()?;
        }
        let app = self.app.as_ref().ok_or(Error::Closed)?;
        let request = app.nx4_request.ok_or(Error::Closed)?;
        // A missing version check must not make an ordinary parked setup fail.
        let grant = !driving
            && !app.isolated_probe()
            && !app.approved_r2()?
            && !jetson_pick::health_error(hello)
            && app.parked()
            && (app.release_check)(hello, &|| (app.connected)() && app.parked());
        if !(app.connected)() || (!driving && !app.parked()) {
            return Err(Error::Closed);
        }
        LocalBoot::activate_r2(&app.cache, request)?;
        if grant {
            if let Err(error) = parallax::store_json(&app.cache, APPROVAL, &approval(request)) {
                eprintln!("Jetlink parked r2 approval unavailable: {error}");
            }
        }
        Ok(())
    }

    pub(super) fn require_drive_r2(&self) -> Result<(), Error> {
        self.require_setup()?;
        let app = self.app.as_ref().ok_or(Error::Closed)?;
        if !(app.drive)()
            || app.parked()
            || app.isolated_probe()
            || Some(parallax::local_request(&app.cache)?) != app.nx4_request
        {
            return Err(Error::Contract(PARK));
        }
        Ok(())
    }

    fn r2_state(&mut self) -> Result<Value, Error> {
        let deadline = Deadline::after(Duration::from_secs(1))?;
        let seq = self.send(12, b"{}", deadline)?;
        let state: Value = serde_json::from_slice(&self.expect(13, seq, deadline)?.payload)?;
        if !healthy(&state)
            || !matches!(
                state["engine_state"].as_str(),
                Some("none" | "ready" | "loading" | "warming")
            )
            || state["carrot_boot_update_v1"] == true
            || state.get("loaded").is_none()
            || !(state["loaded"].is_null() || state["loaded"] == R2.model())
        {
            return Err(Error::Contract(PARK));
        }
        Ok(state)
    }

    // STATE may observe autonomous preload. It can never authorize an engine:
    // require a fresh matching HELLO on this same transport before binding.
    pub(super) fn qualify_r2_in_drive(
        &mut self,
        hello: &mut Value,
        payload: &[u8],
    ) -> Result<bool, Error> {
        let app = self.app.as_ref().ok_or(Error::Closed)?;
        let request = app.nx4_request.ok_or(Error::Closed)?;
        if !eligible(hello)
            || !app.approved_r2()?
            || !LocalBoot::claim_r2_drive(&app.cache, request)?
        {
            self.wait_for_park(true, "nx4-wait-park")?;
            return Ok(false);
        }
        let until = Deadline::after(Duration::from_secs(180))?;
        let mut loaded = hello["loaded"] == R2.model() && healthy(&hello["telemetry"]);
        loop {
            self.require_setup()?;
            let app = self.app.as_ref().ok_or(Error::Closed)?;
            if app.parked() {
                return Ok(false);
            }
            if loaded && (app.drive)() {
                break;
            }
            until.remaining()?;
            let state = self.r2_state()?;
            self.report("loading", "nx4-wait-r2", None, Some(&state));
            loaded = state["loaded"] == R2.model();
            hello["telemetry"] = state;
            std::thread::sleep(Duration::from_millis(500));
        }
        self.require_drive_r2()?;
        let app = self.app.as_ref().ok_or(Error::Closed)?;
        if !(app.release_check)(hello, &|| self.require_drive_r2().is_ok()) {
            return Err(Error::Contract(PARK));
        }
        self.require_drive_r2()?;
        let deadline = Deadline::after(self.hello_timeout)?;
        let seq = self.send(1, payload, deadline)?;
        *hello = serde_json::from_slice(&self.expect(2, seq, deadline)?.payload)?;
        if let Some(check) = &self.hello_check {
            check(hello)?;
        }
        if !eligible(hello)
            || !healthy(&hello["telemetry"])
            || hello["loaded"] != R2.model()
            || !matches!(hello["engine_state"].as_str(), Some("none" | "ready"))
            || !self.app.as_ref().ok_or(Error::Closed)?.approved_r2()?
        {
            return Err(Error::Contract(PARK));
        }
        self.report("loading", "hello", Some(hello), None);
        Ok(true)
    }

    // USB v2 needs an ENGINE_REQ even for an already loaded model: on_infer
    // rejects sessions with no request. Accept only its immediate ready echo.
    pub(super) fn bind_loaded_r2(&mut self, spec: &ModelSpec) -> Result<OrinEngine, Error> {
        self.require_drive_r2()?;
        let deadline = Deadline::after(Duration::from_secs(2))?;
        let request =
            json!({"sha256":spec.sha256,"nbytes":spec.nbytes,"frame_skip":spec.frame_skip});
        let seq = self.send(3, &serde_json::to_vec(&request)?, deadline)?;
        let message = self.receive_setup(deadline)?;
        if message.header.kind != 4 || message.header.sequence != seq {
            return Err(Error::Contract(PARK));
        }
        let state: Value = serde_json::from_slice(&message.payload)?;
        if state["engine_state"] == "failed"
            || state["carrot_boot_update_v1"] == true
            || jetson_pick::health_error(&state)
        {
            return Err(Error::Contract(PARK));
        }
        Self::verified_orin(state, spec)
    }

    fn confirm_drive_r2(&mut self) -> Result<(), Error> {
        let state = self.r2_state()?;
        let app = self.app.as_ref().ok_or(Error::Closed)?;
        if state["engine_state"] != "ready"
            || state["loaded"] != R2.model()
            || !app.approved_r2()?
        {
            return Err(Error::Contract(PARK));
        }
        self.require_drive_r2()
    }
}

// Same pinned receiver and signed availability probe as parked Git Pull.
// Only two lines, then EOF. A READY receiver cannot transfer even one byte
// or receive PARKED. Only ALREADY + successful exit proves the exact release.
pub(super) fn paired_release(hello: &Value, keep: &dyn Fn() -> bool) -> bool {
    let enabled = Path::new("/data/jetson-pull/enabled");
    let Some(mut command) = paired_command(hello, enabled) else {
        return false;
    };
    let Ok(_guard) = crate::park::r2::operation_lock() else {
        return false;
    };
    if !keep() {
        return false;
    }
    probe(&mut command, keep)
}

fn paired_command(hello: &Value, enabled: &Path) -> Option<Command> {
    if !enabled.is_file() {
        return None;
    }
    let ip = hello["telemetry"]["carrot_health"]["addresses"]
        .as_array()
        .and_then(|entries| {
            entries
                .iter()
                .filter_map(|e| e["address"].as_str()?.parse::<Ipv4Addr>().ok())
                .find(|ip| matches!(ip.octets(), [192, 168, 60, 2..=254]))
        })?;
    let mut command = Command::new("/usr/bin/ssh");
    command
        .args([
            "-F",
            "/dev/null",
            "-T",
            "-b",
            "192.168.60.1",
            "-oBatchMode=yes",
            "-oIdentitiesOnly=yes",
            "-oIdentityAgent=none",
            "-oStrictHostKeyChecking=yes",
            "-oUpdateHostKeys=no",
            "-oHostKeyAlias=nx4-jetson",
            "-oGlobalKnownHostsFile=/dev/null",
            "-oUserKnownHostsFile=/data/jetson-pull/known_hosts",
            "-oConnectTimeout=5",
            "-oServerAliveInterval=3",
            "-oServerAliveCountMax=2",
            "-i",
            "/data/jetson-pull/id_ed25519",
        ])
        .arg(format!("jetlink@{ip}"))
        .arg("nx4-pull-v2");
    Some(command)
}

fn probe(command: &mut Command, keep: &dyn Fn() -> bool) -> bool {
    if RELEASE.trim().lines().count() != 1 || SIGNATURE.trim().lines().count() != 1 {
        return false;
    }
    let Ok(mut child) = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let start = Instant::now();
    let sent = child.stdin.take().is_some_and(|mut input| {
        writeln!(input, "{}\n{}", RELEASE.trim(), SIGNATURE.trim()).is_ok()
    });
    while sent && keep() && start.elapsed() < Duration::from_secs(30) {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut response = Vec::new();
                return status.success()
                    && child.stdout.take().is_some_and(|output| {
                        output.take(9).read_to_end(&mut response).is_ok()
                            && response == b"ALREADY\n"
                    });
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(_) => break,
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    false
}

#[test]
fn disabled_pairing_prevents_the_probe_and_enabled_ssh_bounds_dead_link_waits() {
    let dir = tempfile::tempdir().unwrap();
    let enabled = dir.path().join("enabled");
    let hello = json!({"telemetry":{"carrot_health":{"addresses":[{"address":"192.168.60.98"}]}}});
    assert!(paired_command(&hello, &enabled).is_none());
    File::create(&enabled).unwrap();
    let command = paired_command(&hello, &enabled).unwrap();
    for arg in ["-oServerAliveInterval=3", "-oServerAliveCountMax=2"] {
        assert!(command.get_args().any(|value| value == arg));
    }
    std::fs::remove_file(&enabled).unwrap();
    assert!(paired_command(&hello, &enabled).is_none());
    std::fs::create_dir(&enabled).unwrap();
    assert!(paired_command(&hello, &enabled).is_none());
}

#[test]
fn pinned_probe_sends_only_two_lines_and_requires_exact_success() {
    let manifest: Value = serde_json::from_str(RELEASE).unwrap();
    assert_eq!(manifest["serial"], 9);
    for (response, code, expected) in [
        ("ALREADY", "0", true),
        ("READY", "0", false),
        ("ALREADY", "1", false),
        ("UPDATED", "0", false),
        ("ERROR serial", "1", false),
        ("ALREADY ", "0", false),
    ] {
        let mut receiver = Command::new("/bin/sh");
        receiver.args([
            "-c",
            r#"
            IFS= read -r manifest && [ "$manifest" = "$1" ] || exit 2
            IFS= read -r sig && [ "$sig" = "$2" ] || exit 3
            if IFS= read -r extra || [ -n "$extra" ]; then exit 4; fi
            echo "$3"
            exit "$4"
        "#,
            "fixture",
            RELEASE.trim(),
            SIGNATURE.trim(),
            response,
            code,
        ]);
        assert_eq!(
            probe(&mut receiver, &|| true),
            expected,
            "{response}/{code}"
        );
    }
}
