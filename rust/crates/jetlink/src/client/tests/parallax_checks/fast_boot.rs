use super::*;
use crate::client::fastboot::{proof, BOOT};
use std::fs;

const KEY: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";
const R2: Grid8 = Grid8::NooV8R2;

struct BootWire {
    policy: Grid8,
    parked: bool,
    fault: &'static str,
    delayed_read: Option<(u32, Duration)>,
    sent: Vec<u16>,
    nonces: Vec<String>,
    frames: u32,
    replies: VecDeque<Message>,
}

impl Transport for BootWire {
    fn version(&self) -> wire::Version {
        wire::Version::V2
    }

    fn send(&mut self, bytes: &[u8], deadline: Deadline) -> Result<(), Error> {
        let header = Header::decode_version(bytes[..32].try_into().unwrap(), self.version())?;
        let seq = header.sequence;
        self.sent.push(header.kind);
        let health =
            json!({"severity":"ok","thermal_severity":"ok","storage_mode":"protected","age_s":0.2});
        let sha = self.policy.model();
        let response = match header.kind {
            1 => {
                // Model a blocking IN write without sleeping through a cold boot.
                if let Some((at, delay)) = self.delayed_read {
                    if seq == at && deadline.remaining()? <= delay {
                        return Err(Error::Deadline);
                    }
                }
                let (_, data) = packet(bytes);
                assert!(data.get("tuna_nx4_select_v1").is_none());
                assert_eq!(data["client"][BOOT], true);
                let nonce = data["client"]["nonce"].as_str().unwrap();
                assert_eq!(nonce.len(), 32);
                assert!(!self.nonces.iter().any(|v| v == nonce));
                self.nonces.push(nonce.into());
                if !self.parked && (seq == 1 || self.fault == "gate") {
                    json_reply(
                        2,
                        seq,
                        json!({"protocol":2,"carrot_host":"jetson","carrot_boot_update_v1":true,
                        "carrot_local_release_v1":true,"usb_source_commit":NX4_BASE}),
                    )
                } else {
                    let mut hello = nx4_peer(self.policy.id());
                    hello["telemetry"] = json!({"carrot_health":health});
                    hello["engine_state"] = json!("none");
                    hello[BOOT] = json!({"plan":if self.policy==R2 {grid::R2_PLAN_SHA} else {grid::MODEL_SHA}});
                    if !self.parked {
                        hello[BOOT]["cold"] = json!(true);
                        let challenge = if self.fault == "replay" && self.nonces.len() == 3 {
                            &self.nonces[1]
                        } else {
                            nonce
                        };
                        hello[BOOT]["proof"] = json!(proof(KEY, "cold", challenge));
                        match self.fault {
                            "preload" if seq == 3 => hello["loaded"] = Value::Null,
                            "sensor" if seq == 3 => hello["telemetry"]["carrot_health"] = json!({}),
                            "thermal" => {
                                hello["telemetry"]["carrot_health"]["thermal_severity"] =
                                    json!("error")
                            }
                            "plan" => hello[BOOT]["plan"] = json!("0".repeat(64)),
                            "missing" => hello[BOOT] = Value::Null,
                            "cold" => hello[BOOT]["cold"] = json!(false),
                            "proof" => hello[BOOT]["proof"] = json!("0".repeat(64)),
                            "update" => hello["carrot_boot_update_v1"] = json!(true),
                            _ => {}
                        }
                    }
                    json_reply(2, seq, hello)
                }
            }
            0x4003 => {
                assert_eq!(seq, 2);
                assert_eq!(packet(bytes).1["source_commit"], NX4_BASE);
                return Ok(());
            }
            3 => {
                assert_eq!(packet(bytes).1["sha256"], sha);
                json_reply(
                    4,
                    seq,
                    json!({"state":"ready","sha256":sha,"spec":self.policy.spec()?}),
                )
            }
            8 => {
                if !self.parked {
                    assert!(deadline.remaining()? <= crate::runtime::WARM_FRAME);
                }
                let frame = wire::word(bytes, 32);
                assert_eq!(frame, self.frames);
                assert_eq!(wire::word(bytes, 36), u32::from(frame == 0 || frame == 36));
                self.frames += 1;
                let mut row = vec![0.; grid::REPLY];
                if (30..36).contains(&frame) {
                    row[grid::PREFIX..grid::ACTION_END].copy_from_slice(&[2., -0.5, 0.002, 0.]);
                    row[grid::ACTION_END..grid::ACTION_END + 5]
                        .copy_from_slice(&[0., 5., 10., 15., 20.]);
                }
                if self.fault == "nan" && frame == 32 {
                    row[0] = f32::NAN;
                }
                let mut response = reply(seq, frame, 0, &row);
                if self.fault == "late" && frame == 9 {
                    response.payload[16..20].copy_from_slice(&50_000u32.to_le_bytes());
                }
                response
            }
            12 => {
                let (_, data) = packet(bytes);
                let mut state = json!({"engine_state":"ready","loaded":sha,"carrot_health":health});
                if data.get(BOOT).is_some() {
                    assert_eq!(self.frames, 37);
                    let action = if self.parked { "arm" } else { "resume" };
                    let nonce = self.nonces.last().unwrap();
                    assert_eq!(data[BOOT]["action"], action);
                    assert_eq!(data[BOOT]["proof"], proof(KEY, action, nonce).unwrap());
                    assert!(!data.to_string().contains(KEY));
                    state[BOOT] = json!(proof(KEY, &format!("{action}-ok"), nonce));
                    if self.fault == "final" {
                        state[BOOT] = json!("0".repeat(64));
                    }
                } else if self.fault == "sensor" {
                    if seq == 4 {
                        state["carrot_health"] = json!({});
                    }
                } else if self.fault != "preload" {
                    return Err(Error::Closed); // Park required
                }
                json_reply(13, seq, state)
            }
            kind => panic!("unexpected wire kind {kind}"),
        };
        self.replies.push_back(response);
        Ok(())
    }

    fn receive(&mut self, _: Deadline) -> Result<Message, Error> {
        self.replies.pop_front().ok_or(Error::Closed)
    }
    fn close(&mut self) {}
}

fn client(cache: &Path, policy: Grid8, parked: bool, fault: &'static str) -> Client<BootWire> {
    let mut client = Client::app(
        BootWire {
            policy,
            parked,
            fault,
            delayed_read: None,
            sent: vec![],
            nonces: vec![],
            frames: 0,
            replies: VecDeque::new(),
        },
        cache.to_owned(),
    );
    let app = client.app.as_mut().unwrap();
    app.parked = Arc::new(move || parked);
    app.drive = Arc::new(move || !parked);
    app.release_check = |_, _| panic!("unexpected legacy SSH");
    app.issue_boot = Some(if parked {
        |_, _, _, keep| keep().then(|| KEY.into())
    } else {
        |_, _, _, _| panic!("pairing in D")
    });
    client
}

fn previous(policy: Grid8) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    px::save_grid8(dir.path(), policy.id(), true).unwrap();
    let mut parked = client(dir.path(), policy, true, "");
    parked.connect().unwrap();
    assert_eq!(parked.transport.frames, 37);
    assert_eq!(parked.transport.sent.last(), Some(&12));
    fs::remove_file(dir.path().join("nx4-switch-boot")).unwrap();
    dir
}

#[test]
fn only_v8_handoff_hello_can_wait_for_a_late_usb_read() {
    let dir = previous(R2);
    for seconds in [3, 5] {
        let mut ordinary = client(dir.path(), R2, false, "");
        if seconds == 3 {
            ordinary.set_hello_timeout(Duration::from_secs(3)).unwrap();
        }
        ordinary.transport.delayed_read = Some((1, Duration::from_secs(seconds + 1)));
        assert!(matches!(ordinary.connect(), Err(Error::Deadline)));
        assert_eq!(ordinary.transport.sent, [1]);
    }

    let mut stalled = client(dir.path(), R2, false, "");
    stalled.transport.delayed_read = Some((3, Duration::from_secs(31)));
    assert!(matches!(stalled.connect(), Err(Error::Deadline)));
    assert_eq!(stalled.transport.sent, [1, 0x4003, 1]);

    let mut moving = client(dir.path(), R2, false, "");
    moving.set_hello_timeout(Duration::from_secs(3)).unwrap();
    moving.transport.delayed_read = Some((3, Duration::from_secs(29)));
    moving.connect().unwrap();
    assert!(moving.transport.sent.starts_with(&[1, 0x4003, 1]));
    assert!(moving.ready);
}

#[test]
fn detached_v8_handoff_stops_before_the_runtime_hello_write() {
    let dir = tempfile::tempdir().unwrap();
    let mut moving = client(dir.path(), R2, false, "");
    moving.set_connected_check(Arc::new(|| false));
    assert!(matches!(moving.greet_app(false), Err(Error::Closed)));
    assert!(moving.transport.sent.is_empty());
}

#[test]
fn v8_to_both_approved_profiles_without_reconnect_switch_ls2_or_drive_ssh() {
    for policy in [R2, Px421] {
        for fault in ["", "preload", "sensor"] {
            let dir = previous(policy);
            let mut moving = client(dir.path(), policy, false, fault);
            let id = moving.connect().unwrap();
            assert_eq!(id["grid8_profile"], policy.id());
            assert_eq!(px::profile(dir.path()).current_id, Some(policy.id()));
            assert!(moving.ready);
            let sent = &moving.transport.sent;
            assert!(sent.starts_with(&[1, 0x4003, 1]));
            assert!(sent.ends_with(&[8, 12]));
            assert_eq!(sent.iter().filter(|k| **k == 3).count(), 1);
            assert_eq!(moving.transport.frames, 37);
        }
    }
}

#[test]
fn no_downgrade_retry_or_publication_after_bad_proof_health_warmup_or_gate() {
    for fault in [
        "replay", "proof", "plan", "missing", "thermal", "cold", "update", "gate", "late", "nan",
        "final",
    ] {
        let dir = previous(R2);
        let mut moving = client(dir.path(), R2, false, fault);
        assert!(moving.connect().is_err(), "{fault}");
        assert!(!moving.ready);
        assert_eq!(px::profile(dir.path()).current_id, None);
        assert_eq!(
            moving.transport.frames,
            match fault {
                "late" => 10,
                "nan" => 33,
                "final" => 37,
                _ => 0,
            },
            "{fault}"
        );
        if matches!(fault, "late" | "nan" | "final" | "replay") {
            let mut retry = client(dir.path(), R2, false, "");
            assert!(retry.connect().is_err());
            assert_eq!(retry.transport.frames, 0);
        }
    }
}

#[test]
fn exact_saved_choice_and_private_credential_are_both_required() {
    for change in ["unapproved", "repick", "permissions", "tamper", "base"] {
        let dir = previous(Px421);
        let path = dir.path().join("nx4-grid8-boot-v1.json");
        match change {
            "unapproved" => fs::remove_file(dir.path().join("nx4-px-parked-v1.json")).unwrap(),
            "repick" => px::save_grid8(dir.path(), Px421.id(), true).unwrap(),
            "permissions" => {
                fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o644))
                    .unwrap()
            }
            "base" => px::save(dir.path(), false, true).unwrap(),
            _ => fs::write(path, "{}").unwrap(),
        }
        let mut moving = client(dir.path(), Px421, false, "");
        assert!(moving.connect().is_err(), "{change}");
        assert!(!moving.ready && !moving.transport.sent.contains(&3));
    }
}
