//! Vehicle half of the pinned Jetson boot gate. The host verifies the signed release.
use super::{Client, Transport};
use crate::{Deadline, Error};
use serde_json::Value;
use std::time::{Duration, Instant};

pub(super) fn nonce() -> Result<String, Error> {
    use std::io::Read;
    let mut bytes = [0; 16];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|v| format!("{v:02x}")).collect())
}

impl<T: Transport> Client<T> {
    pub(super) fn handoff_v8(&mut self, hello: &Value) -> Result<bool, Error> {
        if !self.transport.gadget()
            || hello["protocol"] != 2
            || hello["carrot_host"] != "jetson"
            || hello["carrot_boot_update_v1"] != true
            || hello["carrot_local_release_v1"] != true
            || hello["usb_source_commit"] != crate::parallax::NX4_BASE
        {
            return Ok(false);
        }
        self.require_setup()?;
        // Gate.tick exits after accepting this exact installed pin. A STATE
        // poll (or a second manifest) can instead hit the runtime before its
        // HELLO. Try one fresh greeting on the same USB endpoints; a real
        // disconnect is handled by the normal owner reconnect.
        self.send(
            0x4003,
            crate::parallax::device_release(),
            Deadline::after(Duration::from_secs(2))?,
        )?;
        self.report("updating", "boot-update", Some(hello), None);
        Ok(true)
    }

    pub(super) fn boot_update(&mut self, hello: &Value) -> Result<(), Error> {
        if hello["carrot_host"] != "jetson" || hello["carrot_boot_update_v1"] != true {
            return Ok(());
        }
        let release = crate::parallax::device_release();
        // On the exact installed V8 pin the gate only confirms boot readiness.
        // A missing or different pin could trigger installation and needs Park.
        let switching = hello["usb_source_commit"] != crate::parallax::NX4_BASE;
        while self.app.as_ref().is_some_and(|app| (app.connected)()) {
            if switching && !self.app.as_ref().is_some_and(|app| app.parked()) {
                return Err(Error::Contract("orin_park_required"));
            }
            let deadline = Deadline::after(Duration::from_secs(2))?;
            self.send(0x4003, release, deadline)?;
            self.provision_wifi(false)?;
            let sequence = self.send(12, b"{}", deadline)?;
            let state: Value =
                serde_json::from_slice(&self.expect_setup(13, sequence, deadline)?.payload)?;
            let update = state
                .get("carrot_update")
                .filter(|value| value.is_object())
                .filter(|value| serde_json::to_vec(value).is_ok_and(|bytes| bytes.len() <= 16384))
                .cloned()
                .unwrap_or_else(|| serde_json::json!({}));
            self.report("updating", "boot-update", Some(hello), None);
            if let Ok(mut status) = self.status.lock() {
                status["host_update"] = update.clone();
            }
            if update["state"] == "ready" {
                break;
            }
            let started = Instant::now();
            while started.elapsed() < Duration::from_millis(500) {
                if self.app.as_ref().is_none_or(|app| !(app.connected)()) {
                    return Err(Error::Closed);
                }
                std::thread::sleep(Duration::from_millis(25));
            }
        }
        // A gate cannot serve inference. Require a fresh runtime HELLO even after ready.
        Err(Error::Closed)
    }
}
