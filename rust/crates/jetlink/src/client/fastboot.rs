//! Serial 10. Only the pinned SSH receiver in Park can issue a boot credential.
//! The USB nonce proves possession on each boot; a serial/manifest echo cannot.
use super::{
    r2::{healthy, paired_command, PARK, RELEASE, SIGNATURE},
    AppSelection, Client, Grid8, Transport,
};
use crate::{
    parallax::{self, LocalRequest},
    px420_wire, selection, Deadline, Error,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

pub(super) const BOOT: &str = "tuna_nx4_boot_v1";
const CACHE: &str = "nx4-grid8-boot-v1.json";
const ENABLED: &str = "/data/jetson-pull/enabled";
pub(super) type Issue = fn(&Value, Grid8, &str, &dyn Fn() -> bool) -> Option<String>;

pub(super) fn enabled() -> bool {
    serde_json::from_str::<Value>(RELEASE)
        .is_ok_and(|v| v["serial"] == 10 && v["target"] == "nx4-jetson-grid8-v2")
}

fn choice(request: LocalRequest, policy: Grid8, hello: &Value) -> Option<String> {
    let plan = hello[BOOT]["plan"].as_str()?;
    if !super::valid_sha(plan)
        || !matches!(policy, Grid8::Px421 | Grid8::NooV8R2)
        || (policy == Grid8::NooV8R2 && plan != px420_wire::R2_PLAN_SHA)
    {
        return None;
    }
    let data = json!([
        request,
        policy.id(),
        policy.capability(),
        policy.source(),
        policy.model(),
        policy.spec_sha(),
        plan,
        RELEASE.trim(),
        SIGNATURE.trim()
    ]);
    Some(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&data).ok()?)
    ))
}

// RFC 2104 HMAC-SHA256, only fixed-size 32-byte subkeys. The master key is
// never copied to the comma. Keep the exact framing in fastboot.py.in.
pub(super) fn proof(key: &str, action: &str, nonce: &str) -> Option<String> {
    if !super::valid_sha(key) || nonce.len() != 32 || !nonce.bytes().all(|c| c.is_ascii_hexdigit())
    {
        return None;
    }
    let mut inner = [0x36u8; 64];
    let mut outer = [0x5cu8; 64];
    for i in 0..32 {
        let byte = u8::from_str_radix(&key[2 * i..2 * i + 2], 16).ok()?;
        inner[i] ^= byte;
        outer[i] ^= byte;
    }
    let digest = Sha256::new()
        .chain_update(inner)
        .chain_update(format!("nx4-boot-v1\n{action}\n{nonce}"))
        .finalize();
    Some(format!(
        "{:x}",
        Sha256::new()
            .chain_update(outer)
            .chain_update(digest)
            .finalize()
    ))
}

fn verified(value: &Value, key: &str, action: &str, nonce: &str) -> bool {
    let Some(mac) = proof(key, action, nonce) else {
        return false;
    };
    value
        .as_str()
        .is_some_and(|s| super::valid_sha(s) && Sha256::digest(s) == Sha256::digest(mac))
}

fn stored_key(cache: &Path, id: &str) -> Option<String> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(cache.join(CACHE))
        .ok()?;
    let st = file.metadata().ok()?;
    if !st.is_file()
        || st.nlink() != 1
        || st.uid() != rustix::process::geteuid().as_raw()
        || st.mode() & 0o077 != 0
        || st.len() > 512
    {
        return None;
    }
    let value: Value = serde_json::from_reader(file.take(513)).ok()?;
    let key = value["key"].as_str()?;
    (value["choice"] == id && super::valid_sha(key)).then(|| key.to_owned())
}

impl AppSelection {
    pub(super) fn boot_pair(
        &self,
        policy: Grid8,
        hello: &Value,
        nonce: &str,
    ) -> Option<(String, String)> {
        self.issue_boot?;
        let id = choice(self.nx4_request?, policy, hello)?;
        let key = stored_key(&self.cache, &id)?;
        let action = if hello[BOOT]["cold"].as_bool()? {
            "cold"
        } else {
            "hello"
        };
        verified(&hello[BOOT]["proof"], &key, action, nonce).then_some((id, key))
    }

    fn still_parked(&self, policy: Grid8) -> bool {
        (self.connected)()
            && self.parked()
            && !self.isolated_probe()
            && !self.orin_selection_changed()
            && self
                .nx4_request
                .is_some_and(|r| parallax::local_request(&self.cache).ok() == Some(r))
            && parallax::boot_profile(&self.cache).requested_id == Some(policy.id())
            && (self.cache != Path::new(crate::park::r2::NORMAL)
                || crate::park::maintenance_parked())
    }

    pub(super) fn boot_lock(&self) -> Result<Option<File>, Error> {
        if self.cache != Path::new(crate::park::r2::NORMAL) {
            return Ok(None);
        }
        if !Path::new(ENABLED).is_file() {
            return Err(Error::Contract(PARK));
        }
        Ok(Some(crate::park::r2::operation_lock()?))
    }
}

impl<T: Transport> Client<T> {
    pub(super) fn confirm_boot(
        &mut self,
        policy: Grid8,
        hello: &Value,
        driving: bool,
    ) -> Result<bool, Error> {
        let app = self.app.as_ref().ok_or(Error::Closed)?;
        let nonce = self.client_nonce.clone().ok_or(Error::Closed)?;
        let action = if driving { "resume" } else { "arm" };
        let pair = app.boot_pair(policy, hello, &nonce);
        let (id, key) = if driving {
            self.require_grid8_drive()?;
            pair.ok_or(Error::Contract(PARK))?
        } else {
            if !app.still_parked(policy) || !healthy(&hello["telemetry"]) {
                return Ok(false);
            }
            let Some(id) = choice(app.nx4_request.ok_or(Error::Closed)?, policy, hello) else {
                return Ok(false);
            };
            let key = match pair {
                Some((_, key)) => key,
                None => {
                    let issue = app.issue_boot.ok_or(Error::Closed)?;
                    let Some(key) = issue(hello, policy, &id, &|| app.still_parked(policy)) else {
                        return Ok(false);
                    };
                    key
                }
            };
            if !app.still_parked(policy) {
                return Err(Error::Closed);
            }
            (id, key)
        };
        if selection::approved(&app.cache)? != Some(policy.spec()?) {
            return Err(Error::Contract(PARK));
        }
        let mac = proof(&key, action, &nonce).ok_or(Error::Contract(PARK))?;
        let data = serde_json::to_vec(&json!({(BOOT):{"action":action,"choice":id,"proof":mac}}))?;
        let deadline = Deadline::after(Duration::from_secs(2))?;
        let seq = self.send(12, &data, deadline)?;
        let state: Value = serde_json::from_slice(&self.expect(13, seq, deadline)?.payload)?;
        if !healthy(&state)
            || state["loaded"] != policy.model()
            || state["engine_state"] != "ready"
            || state["carrot_boot_update_v1"] == true
            || !verified(&state[BOOT], &key, &format!("{action}-ok"), &nonce)
        {
            return Err(Error::Contract(PARK));
        }
        let app = self.app.as_ref().ok_or(Error::Closed)?;
        if driving {
            self.require_grid8_drive()?;
        } else {
            if !app.still_parked(policy) {
                return Err(Error::Closed);
            }
            parallax::store_json(&app.cache, CACHE, &json!({"choice":id,"key":key}))?;
        }
        Ok(true)
    }
}

// The endpoint can neither transfer a package nor change the active serial.
pub(super) fn pair(
    hello: &Value,
    policy: Grid8,
    id: &str,
    keep: &dyn Fn() -> bool,
) -> Option<String> {
    let mut command = paired_command(hello, Path::new(ENABLED), "nx4-boot-pair-v1")?;
    exchange(
        &mut command,
        policy,
        hello[BOOT]["plan"].as_str()?,
        id,
        keep,
    )
}

fn exchange(
    command: &mut Command,
    policy: Grid8,
    plan: &str,
    id: &str,
    keep: &dyn Fn() -> bool,
) -> Option<String> {
    if !keep() || !super::valid_sha(id) || !super::valid_sha(plan) {
        return None;
    }
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let result = (|| {
        let mut input = child.stdin.take()?;
        let mut output = child.stdout.take()?;
        rustix::fs::fcntl_setfl(&output, rustix::fs::OFlags::NONBLOCK).ok()?;
        writeln!(
            input,
            "{}\n{}\n{}\n{plan}\n{id}",
            RELEASE.trim(),
            SIGNATURE.trim(),
            policy.id()
        )
        .ok()?;
        let start = Instant::now();
        let mut response = Vec::new();
        let mut confirmed = false;
        while keep() && start.elapsed() < Duration::from_secs(30) {
            let mut buf = [0; 96];
            match output.read(&mut buf) {
                Ok(0) => {}
                Ok(n) => response.extend_from_slice(&buf[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(_) => return None,
            }
            if !confirmed && response == b"PARKED?\n" && keep() {
                input.write_all(b"PARKED\n").ok()?;
                confirmed = true;
                response.clear();
            }
            if response.len() > 72 {
                return None;
            }
            if let Some(status) = child.try_wait().ok()? {
                output.take(73).read_to_end(&mut response).ok()?;
                let key = std::str::from_utf8(&response)
                    .ok()?
                    .strip_prefix("PAIRED ")?
                    .strip_suffix('\n')?;
                return (confirmed && status.success() && keep() && super::valid_sha(key))
                    .then(|| key.to_owned());
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        None
    })();
    let _ = child.kill();
    let _ = child.wait();
    result
}

#[test]
fn proof_matches_python_hmac_and_separates_action_and_nonce() {
    let key = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";
    let nonce = "0123456789abcdef0123456789abcdef";
    let mac = json!("0d416a3bf2fcbb4e24114c1f5c384bfdb4ecfe8b6979230e1dff9f564b6a6bac");
    assert!(verified(&mac, key, "hello", nonce));
    assert!(!verified(&mac, key, "resume", nonce));
    assert!(!verified(&mac, key, "hello", &"0".repeat(32)));
}

#[test]
fn pinned_parked_exchange_rejects_unsolicited_or_malformed_output() {
    for (prompt, response, code, ok) in [
        (true, "PAIRED", 0, true),
        (false, "PAIRED", 0, false),
        (true, "ALREADY", 0, false),
        (true, "PAIRED", 1, false),
        (true, "PAIRED ", 0, false),
    ] {
        let mut command = Command::new("/bin/sh");
        command.args(["-c",r#"
            read -r raw && read -r sig && read -r mode && read -r plan && read -r id || exit 3
            [ "$raw" = "$1" ] && [ "$sig" = "$2" ] && [ "$mode" = "$3" ] && [ "$plan" = "$4" ] || exit 3
            if [ "$5" = true ]; then
              echo 'PARKED?'
              read -r parked && [ "$parked" = PARKED ] || exit 4
            fi
            echo "$6 $id"
            exit "$7"
        "#,"fixture",RELEASE.trim(),SIGNATURE.trim(),Grid8::Px421.id(),px420_wire::MODEL_SHA,&prompt.to_string(),response,&code.to_string()]);
        let id = "f".repeat(64);
        assert_eq!(
            exchange(
                &mut command,
                Grid8::Px421,
                px420_wire::MODEL_SHA,
                &id,
                &|| true
            ) == Some(id),
            ok
        );
    }
}
