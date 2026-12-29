use super::*;
use crate::{
    jetson_pick::{self, PARALLAX_SHA},
    parallax as px, selection,
};
use std::{path::Path, sync::Arc};

mod fast_boot;
mod r2_drive;

use crate::px420_wire::{
    self as grid,
    Profile::{NooV8, Px421},
};

fn hello() -> Value {
    json!({
        "protocol":2,"backend":"trt","device":"Orin-sm87","carrot_host":"jetson",
        "carrot_source_commit":px::SOURCE,"stateful_v2":true,"loaded":PARALLAX_SHA,
        "cached_models":[PARALLAX_SHA], (px::CAPABILITY):grid::SPEC_SHA,
    })
}

fn usb(cache: &Path, hello: Value, spec: Value, count: usize, parked: bool) -> Client<AppWire> {
    let mut replies = VecDeque::from([
        json_reply(2, 1, hello),
        json_reply(
            4,
            2,
            json!({"state":"ready", "sha256":spec["sha256"], "spec":spec}),
        ),
    ]);
    let frames = if count == grid::REPLY {
        if parked {
            37
        } else {
            1
        }
    } else {
        10
    };
    for frame in 0..frames {
        let mut row = vec![0.; count];
        if (30..36).contains(&frame) {
            row[grid::PREFIX..grid::ACTION_END].copy_from_slice(&[2., -0.5, 0.002, 0.]);
            row[grid::ACTION_END..grid::ACTION_END + 5].copy_from_slice(&[0., 5., 10., 15., 20.]);
        }
        replies.push_back(reply(3 + frame, frame, 0, &row));
    }
    let transport = AppWire {
        version: wire::Version::V2,
        replies,
        sent: vec![],
        closed: false,
    };
    let mut client = Client::app(transport, cache.to_owned());
    client.app.as_mut().unwrap().parked = Arc::new(move || parked);
    client
}

#[test]
fn grid8_requires_single_pinned_policy_and_current_parked_approval() {
    for policy in [Px421, NooV8] {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path();
        px::save_grid8(cache, policy.id(), true).unwrap();
        let spec = serde_json::to_value(px::spec().unwrap()).unwrap();
        let other = if policy == Px421 { NooV8 } else { Px421 };
        for (key, changed) in [
            ("stateful_v2", json!(false)),
            ("device", json!("other")),
            ("backend", json!("ort")),
            (policy.capability(), Value::Null),
            (policy.capability(), json!("old")),
            (other.capability(), json!(grid::SPEC_SHA)),
            (px::CAPABILITY, json!(false)),
            ("carrot_source_commit", json!(other.source())),
            ("cached_models", json!([])),
            ("engine_state", json!("failed")),
            ("carrot_aux_v1", json!(false)),
            ("carrot_aux_v2", json!(false)),
        ] {
            px::save_grid8(cache, policy.id(), true).unwrap();
            let mut peer = nx4_peer(policy.id());
            peer[key] = changed;
            let mut client = usb(cache, peer, spec.clone(), grid::REPLY, true);
            assert!(client.connect().is_err(), "{key}");
            assert_eq!(client.transport.sent.len(), 1, "{key}");
            if key == policy.capability() || key == "engine_state" {
                assert!(px::profile(cache).failed, "{key}");
            }
        }
        px::save_grid8(cache, policy.id(), true).unwrap();
        let peer = nx4_peer(policy.id());
        assert!(usb(cache, peer.clone(), spec.clone(), grid::REPLY, false)
            .connect()
            .is_err());
        let mut wrong = spec.clone();
        wrong["output_shapes"]["outputs"][1] = json!(18452);
        assert!(usb(cache, peer.clone(), wrong, grid::REPLY, true)
            .connect()
            .is_err());
        for count in [grid::PREFIX, 2070, 22_040] {
            px::save_grid8(cache, policy.id(), true).unwrap();
            assert!(usb(cache, peer.clone(), spec.clone(), count, true)
                .connect()
                .is_err());
        }
        assert!(selection::approved(cache).unwrap().is_none());

        px::save_grid8(cache, policy.id(), true).unwrap();
        for parked in [true, false] {
            let mut client = usb(cache, peer.clone(), spec.clone(), grid::REPLY, parked);
            let identity = client.connect().unwrap();
            assert_eq!(identity["artifact_sha256"], PARALLAX_SHA);
            assert_eq!(identity["grid8_profile"], policy.id());
            assert_eq!(identity[policy.capability()], grid::SPEC_SHA);
            let sent = &client.transport.sent;
            let greeting = packet(&sent[0]).1;
            assert_eq!(greeting["client"][policy.capability()], grid::SPEC_SHA);
            assert_eq!(greeting["client"][NX4_GRID8], true);
            assert!(greeting["client"].get(px::CAPABILITY).is_none());
            assert!(greeting["client"].get(other.capability()).is_none());
            assert_eq!(
                client.session_contract().packed_count(),
                policy.packed_count()
            );
            assert_eq!(
                client.session_contract().spec.output_count().unwrap(),
                22040
            );
            assert_eq!(client.session_contract().spec.reply_count().unwrap(), 2214);
            assert_eq!(sent.len(), if parked { 39 } else { 3 });
            let reset = sent.last().unwrap();
            let n = if policy == Px421 {
                grid::SPEED
            } else {
                grid::PIXELS
            };
            let size = 8 + contract::WARPED_BYTES + n * 4;
            assert_eq!(wire::word(reset, 16) as usize, size);
            assert_eq!(wire::word(reset, 36), 1);
            assert!(reset[40..32 + size].iter().all(|v| *v == 0));
            if parked {
                assert_eq!(wire::word(&sent[2], 36), 1);
                assert_eq!(wire::word(&sent[3], 36), 0);
            }
        }
        px::save_grid8(cache, other.id(), true).unwrap();
        assert!(usb(cache, nx4_peer(other.id()), spec, grid::REPLY, false)
            .connect()
            .is_err());
        assert_eq!(px::profile(cache).current_id, Some(policy.id()));
    }
}

#[test]
fn legacy_boot_gate_can_only_restore_v8_and_requires_park_to_change() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path();
    std::fs::write(
        cache.join(jetson_pick::PARALLAX_ID),
        br#"{"boot":"previous","current":false,"requested":true}"#,
    )
    .unwrap();
    let gate = json!({"protocol":2,"carrot_host":"jetson","carrot_boot_update_v1":true,
        "usb_source_commit":px::SOURCE});
    let mut moving = usb(cache, gate.clone(), Value::Null, 0, false);
    assert!(matches!(
        moving.connect(),
        Err(Error::Contract("orin_park_required"))
    ));
    assert_eq!(moving.transport.sent.len(), 1);
    let mut client = usb(cache, gate, Value::Null, 0, true);
    client.transport.replies[1] = json_reply(13, 3, json!({"carrot_update":{"state":"ready"}}));
    assert!(matches!(client.connect(), Err(Error::Closed)));
    let (kind, release) = packet(&client.transport.sent[1]);
    assert_eq!(kind, 0x4003);
    assert_eq!(release["source_commit"], NX4_BASE);
    assert_ne!(release["model"]["sha256"], PARALLAX_SHA);
    assert!(release["signature"].is_string());
    assert_eq!(client.transport.sent.len(), 3);
}

#[test]
fn grid8_compact_response_crosses_real_owner_proxy_socket() {
    for policy in Grid8::ALL {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path();
        px::save_grid8(cache, policy.id(), true).unwrap();
        let spec = policy.spec().unwrap();
        let mut client = usb(
            cache,
            nx4_peer(policy.id()),
            serde_json::to_value(&spec).unwrap(),
            grid::REPLY,
            true,
        );
        let mut output = vec![0.; grid::REPLY];
        output[0] = 2.5;
        if policy != Grid8::NooV8R2 {
            output[grid::PREFIX..grid::ACTION_END].copy_from_slice(&[2., -0.5, 0.001, 0.]);
        }
        client
            .transport
            .replies
            .push_back(reply(40, 21, 0, &output));
        client
            .transport
            .replies
            .push_back(reply(41, 22, 0, &output));
        let path = cache.join("owner.sock");
        let mut server = crate::owner::Server::spawn(client, &path).unwrap();
        let until = std::time::Instant::now() + Duration::from_secs(5);
        while !server.ready.load(std::sync::atomic::Ordering::Acquire) {
            assert!(
                std::time::Instant::now() < until,
                "{}",
                server.error.lock().unwrap()
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        let mut proxy = crate::rpc::ProxyClient::connect(&path).unwrap();
        assert_eq!(proxy.session.spec, spec);
        assert_eq!(proxy.session.grid8, Some(policy));
        let warped = vec![0; contract::WARPED_BYTES];
        let mut packed = proxy.session.resting_packed().unwrap();
        warmup_motion(&mut packed, 21);
        let deadline = Deadline::after(Duration::from_millis(140)).unwrap();
        // First real frame must not inherit the warmup's 36 synthetic samples.
        output[grid::PREFIX..].fill(0.);
        assert_eq!(
            proxy.infer(21, &warped, &packed, deadline, true).unwrap(),
            output
        );
        // Run the direct QCOM destination through a real memfd and the same
        // owner. A previous frame's slot cannot supply a second request.
        proxy.grid8_camera(22).unwrap().fill(0x5a);
        warmup_motion(&mut packed, 22);
        packed[grid::BASE + 3] = 15.;
        if policy.noo() {
            packed[grid::ROUTE] = 7.;
            packed[grid::PIXELS] = 0xabcd as f32;
        }
        let mut trace = FrameTrace::new(22);
        let deadline = Deadline::after(Duration::from_millis(140)).unwrap();
        assert_eq!(
            proxy
                .infer_traced(22, None, &packed, deadline, false, &mut trace)
                .unwrap(),
            output
        );
        assert!(proxy
            .infer_traced(23, None, &packed, deadline, false, &mut trace)
            .is_err());
        assert!(proxy.dead());
        proxy.close();
        server.stop(Duration::from_secs(2)).unwrap();
    }
}

/// Answers what `AppWire` holds, then nothing until the caller's deadline.
struct SilentWire(AppWire);
impl Transport for SilentWire {
    fn version(&self) -> wire::Version {
        self.0.version()
    }
    fn send(&mut self, bytes: &[u8], deadline: Deadline) -> Result<(), Error> {
        self.0.send(bytes, deadline)
    }
    fn receive(&mut self, deadline: Deadline) -> Result<Message, Error> {
        if self.0.replies.is_empty() {
            std::thread::sleep(deadline.remaining()?);
            return Err(Error::Deadline);
        }
        self.0.receive(deadline)
    }
    fn partial_receive(&self) -> Option<(Option<u16>, usize, Option<u32>)> {
        Some((None, 17, None))
    }
    fn close(&mut self) {
        self.0.close();
    }
}

/// The owner's own log row for a connection that never became ready.
fn hello_failed<T: Transport + 'static>(client: Client<T>, cache: &Path) -> Value {
    let mut server = crate::owner::Server::spawn(client, &cache.join("owner.sock")).unwrap();
    let log = cache.join("carrot-jetlink-owner-diagnostics.jsonl");
    let until = std::time::Instant::now() + Duration::from_secs(5);
    let row: Value = loop {
        let text = std::fs::read_to_string(&log).unwrap_or_default();
        if let Some(line) = text.strip_suffix('\n') {
            break serde_json::from_str(line).unwrap();
        }
        assert!(std::time::Instant::now() < until);
        std::thread::sleep(Duration::from_millis(1));
    };
    assert!(!server.ready.load(std::sync::atomic::Ordering::Acquire));
    server.stop(Duration::from_secs(2)).unwrap();
    // Every earlier field keeps its name and value.
    assert_eq!(row["outcome"], "disconnect");
    assert_eq!(row["reason"], "hello_failed");
    assert_eq!(row["phase"], "hello");
    assert!(row["attempt"].as_u64().unwrap() >= 1);
    assert!(row["phase_ms"].as_u64() >= row["step_ms"].as_u64());
    row
}

#[test]
fn hello_failed_names_the_check_the_silent_step_or_the_closed_exit() {
    let r2 = Grid8::NooV8R2;
    let spec = serde_json::to_value(r2.spec().unwrap()).unwrap();
    let start = |edit: &dyn Fn(&mut Value)| {
        let dir = tempfile::tempdir().unwrap();
        px::save_grid8(dir.path(), r2.id(), true).unwrap();
        let mut peer = nx4_peer(r2.id());
        edit(&mut peer);
        let client = usb(dir.path(), peer, spec.clone(), grid::REPLY, true);
        (dir, client)
    };

    // contract: the check itself, and which part of it refused.
    let (dir, client) = start(&|peer| peer["cached_models"] = json!("secret-looking peer text"));
    let row = hello_failed(client, dir.path());
    assert_eq!(row["error"], "contract");
    assert_eq!(row["detail"], "nx4_link_required");
    assert_eq!(row["step"], "host_selection");
    assert_eq!(row["note"], "host_cached_models_invalid");
    assert_eq!(row["rx_messages"], 1);
    assert!(!row.to_string().contains("secret-looking"));

    // deadline: HELLO was sent and no whole reply came back.
    let (dir, mut client) = start(&|_| {});
    client.transport.replies.clear();
    let mut app = client.app.take();
    let mut silent = Client::new(SilentWire(client.transport));
    std::mem::swap(&mut silent.app, &mut app);
    silent.set_hello_timeout(Duration::from_millis(20)).unwrap();
    let row = hello_failed(silent, dir.path());
    assert_eq!(row["error"], "deadline");
    assert_eq!(row["detail"], "hello_reply");
    assert_eq!(row["last_wire_seq"], 1);
    assert_eq!(row["rx_bytes"], 0);
    assert_eq!(row["rx_partial"], json!([null, 17, null]));
    assert!(row["phase_ms"].as_u64().unwrap() >= 20);

    // closed: the link ended while the engine was loading.
    let (dir, mut client) = start(&|_| {});
    client.transport.replies.truncate(1);
    let row = hello_failed(client, dir.path());
    assert_eq!(row["error"], "closed");
    assert_eq!(row["detail"], "engine_prepare");
    assert_eq!(row["last_wire_seq"], 2);
    assert_eq!(row["rx_messages"], 1);
    assert!(row["rx_bytes"].as_u64().unwrap() > 32);
}

#[test]
fn interrupted_strip_preload_closes_before_warmup_without_rejecting_r2() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path();
    let r2 = grid::Profile::NooV8R2;
    px::save_grid8(cache, r2.id(), true).unwrap();
    selection::remember(cache, &jetson_pick::ls2_spec().unwrap()).unwrap();
    let mut client = usb(
        cache,
        nx4_peer(r2.id()),
        serde_json::to_value(r2.spec().unwrap()).unwrap(),
        grid::REPLY,
        true,
    );
    client.set_aux(Arc::new(crate::aux::Hub::default()));
    // HELLO and model ready, then EOF with the AUX load outstanding.
    client.transport.replies.truncate(2);
    assert!(matches!(client.connect(), Err(Error::StripPreload(_))));
    assert!(client.transport.closed && !client.ready);
    assert_eq!(client.transport.sent.len(), 3);
    let header = Header::decode(client.transport.sent[2][..32].try_into().unwrap()).unwrap();
    assert_eq!(header.kind, crate::aux::MSG_LOAD);
    assert!(!px::profile(cache).failed);
    assert_eq!(
        selection::approved(cache).unwrap(),
        Some(jetson_pick::ls2_spec().unwrap())
    );
}

#[test]
fn unapproved_r2_waits_in_drive_then_qualifies_in_park_on_the_same_usb() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path();
    let r2 = grid::Profile::NooV8R2;
    px::save_grid8(cache, r2.id(), true).unwrap();
    selection::remember(cache, &jetson_pick::ls2_spec().unwrap()).unwrap();
    let mut client = usb(
        cache,
        nx4_peer(r2.id()),
        serde_json::to_value(r2.spec().unwrap()).unwrap(),
        grid::REPLY,
        true,
    );
    qualify_after_return_to_park(&mut client, 37);
    assert_eq!(px::profile(cache).current_id, Some(r2.id()));
    assert_eq!(
        selection::approved(cache).unwrap(),
        Some(r2.spec().unwrap())
    );
}

#[test]
fn ls2_return_from_r2_waits_for_park_before_replacing_approval() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path();
    selection::remember(cache, &Grid8::NooV8R2.spec().unwrap()).unwrap();
    std::fs::write(cache.join("orin-model"), jetson_pick::LS2_ID).unwrap();
    let mut peer = nx4_peer("base");
    peer["stateful_v2"] = json!(true);
    peer["carrot_nav_u8_v1"] = json!(true);
    let mut client = v8_ls2(cache, peer, true);
    qualify_after_return_to_park(&mut client, 10);
    assert_eq!(
        selection::approved(cache).unwrap(),
        Some(jetson_pick::ls2_spec().unwrap())
    );
}

fn qualify_after_return_to_park(client: &mut Client<AppWire>, warmup: usize) {
    let status = client.status.clone();
    // The selector was switched while parked. D is selected before the
    // new HELLO and remains so for a STATE roundtrip.
    let parked = std::sync::atomic::AtomicBool::new(false);
    client.app.as_mut().unwrap().parked = Arc::new(move || {
        use std::sync::atomic::Ordering;
        if status.lock().unwrap()["telemetry"]["carrot_health"]["age_s"] == 0. {
            parked.store(true, Ordering::Release);
        }
        parked.load(Ordering::Acquire)
    });
    for msg in client.transport.replies.iter_mut().skip(1) {
        msg.header.sequence += 1;
    }
    client
        .transport
        .replies
        .insert(1, json_reply(13, 2, json!({"carrot_health":{"age_s":0.}})));
    client.connect().unwrap();
    assert_eq!(client.transport.sent.len(), 3 + warmup);
    assert_eq!(packet(&client.transport.sent[1]).0, 12);
    assert_eq!(packet(&client.transport.sent[2]).0, 3);
    assert!(!client.transport.closed);
}

#[test]
fn r2_slow_replies_drain_and_reset_without_dropping_the_owner_or_socket() {
    use std::sync::{atomic::Ordering, Mutex};
    struct Delayed {
        wire: AppWire,
        resets: Arc<Mutex<Vec<u32>>>,
    }
    impl Transport for Delayed {
        fn send(&mut self, bytes: &[u8], deadline: Deadline) -> Result<(), Error> {
            let header = Header::decode(bytes[..32].try_into().unwrap())?;
            if header.kind == 8 && wire::word(bytes, 36) & 1 != 0 {
                self.resets.lock().unwrap().push(header.sequence);
            }
            self.wire.send(bytes, deadline)
        }
        fn receive(&mut self, deadline: Deadline) -> Result<Message, Error> {
            let msg = self.wire.receive(deadline)?;
            if msg.header.sequence == 77 {
                // A transport timeout with no complete response is fatal.
                assert!(deadline.remaining()? <= Duration::from_millis(150));
                return Err(Error::Deadline);
            }
            if matches!(msg.header.sequence, 3 | 73 | 75) {
                std::thread::sleep(Duration::from_millis(55));
                deadline.remaining()?;
            }
            Ok(msg)
        }
        fn close(&mut self) {
            self.wire.close();
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path();
    let r2 = grid::Profile::NooV8R2;
    px::save_grid8(cache, r2.id(), true).unwrap();
    let mut wire = usb(
        cache,
        nx4_peer(r2.id()),
        serde_json::to_value(r2.spec().unwrap()).unwrap(),
        grid::REPLY,
        true,
    )
    .transport;
    for msg in wire.replies.iter_mut().skip(2) {
        msg.header.sequence += 1;
    }
    // One cold synthetic frame, then a complete new 37-frame warmup.
    wire.replies.insert(2, reply(3, 0, 0, &[0.; grid::REPLY]));
    for frame in 0..=36 {
        let mut row = [0.; grid::REPLY];
        if matches!(frame, 31 | 32) {
            row[grid::PREFIX..grid::ACTION_END].copy_from_slice(&[2., -0.5, 0.002, 0.]);
            row[grid::ACTION_END..grid::ACTION_END + 5].copy_from_slice(&[0., 5., 10., 15., 20.]);
        }
        wire.replies.push_back(if frame == 34 {
            reply(41 + frame, frame, 3, &[])
        } else {
            reply(41 + frame, frame, 0, &row)
        });
    }
    let resets = Arc::new(Mutex::new(Vec::new()));
    let mut client = Client::app(
        Delayed {
            wire,
            resets: resets.clone(),
        },
        cache.into(),
    );
    client.app.as_mut().unwrap().parked = Arc::new(|| true);
    let path = cache.join("owner.sock");
    let mut server = crate::owner::Server::spawn(client, &path).unwrap();
    let until = std::time::Instant::now() + Duration::from_secs(5);
    while !server.ready.load(Ordering::Acquire) {
        assert!(
            std::time::Instant::now() < until,
            "{}",
            server.error.lock().unwrap()
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    let mut proxy = crate::rpc::ProxyClient::connect(&path).unwrap();
    let warped = vec![0; contract::WARPED_BYTES];
    let mut packed = proxy.session.resting_packed().unwrap();
    for frame in 0..36 {
        warmup_motion(&mut packed, frame);
        if frame < 31 {
            packed[grid::BASE] = 0.;
        }
        let result = proxy.infer(
            frame,
            &warped,
            &packed,
            Deadline::after(Duration::from_millis(145)).unwrap(),
            frame == 0,
        );
        match frame {
            31 => assert_eq!(result.unwrap()[grid::PREFIX], 2.),
            32 => assert!(matches!(result, Err(Error::SlowFrame))),
            34 => assert!(matches!(result, Err(Error::R2InferFailed))),
            _ => assert!(result.unwrap()[grid::PREFIX..].iter().all(|x| *x == 0.)),
        }
        assert!(!proxy.dead());
        assert!(server.ready.load(Ordering::Acquire));
    }
    // Cold start, retry, synthetic clear, first P frame, both late replies.
    assert_eq!(*resets.lock().unwrap(), [3, 4, 40, 41, 74, 76]);
    warmup_motion(&mut packed, 36);
    let deadline = Deadline::after(Duration::from_millis(145)).unwrap();
    // serve must release the cancellation duplicate before Server::stop.
    assert!(matches!(
        proxy.infer(36, &warped, &packed, deadline, false),
        Err(Error::Closed)
    ));
    assert!(proxy.dead());
    server.stop(Duration::from_secs(2)).unwrap();
    let log = cache.join("carrot-jetlink-owner-diagnostics.jsonl");
    let until = Instant::now() + Duration::from_secs(2);
    let failure = loop {
        if let Some(event) = std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .filter_map(|s| serde_json::from_str::<Value>(s).ok())
            .find(|v| v["frame_id"] == 34)
        {
            break event;
        }
        assert!(Instant::now() < until, "missing owner failure diagnostic");
        std::thread::sleep(Duration::from_millis(2));
    };
    assert_eq!(failure["outcome"], "infer_failed");
    assert_eq!(failure["peer_status"], 3);
    assert_eq!(failure["wire_seq"], 75);
    assert_eq!(failure["peer_us"], json!([0, 0, 0]));
    assert!(failure["elapsed_ms"].as_f64().unwrap() >= 50.);
}

#[test]
fn r2_usb_disconnect_preserves_generation_and_failed_read_after_rotation() {
    use std::sync::atomic::Ordering;
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path();
    let r2 = grid::Profile::NooV8R2;
    px::save_grid8(cache, r2.id(), true).unwrap();
    let client = usb(
        cache,
        nx4_peer(r2.id()),
        serde_json::to_value(r2.spec().unwrap()).unwrap(),
        grid::REPLY,
        true,
    );
    let path = cache.join("owner.sock");
    let log = cache.join("carrot-jetlink-owner-diagnostics.jsonl");
    std::fs::write(&log, vec![b' '; 512 * 1024]).unwrap();
    let mut server = crate::owner::Server::spawn(client, &path).unwrap();
    let until = Instant::now() + Duration::from_secs(5);
    while !server.ready.load(Ordering::Acquire) {
        assert!(Instant::now() < until, "{}", server.error.lock().unwrap());
        std::thread::sleep(Duration::from_millis(1));
    }
    let mut proxy = crate::rpc::ProxyClient::connect(&path).unwrap();
    let mut packed = proxy.session.resting_packed().unwrap();
    warmup_motion(&mut packed, 0);
    // The fixture has no further input. A host-side transfer status 5 is
    // not a protocol status; the comma sees only its endpoint close.
    assert!(matches!(
        proxy.infer(
            0,
            &vec![0; contract::WARPED_BYTES],
            &packed,
            Deadline::after(Duration::from_millis(145)).unwrap(),
            true
        ),
        Err(Error::Closed)
    ));
    server.stop(Duration::from_secs(2)).unwrap();
    let event = loop {
        if let Some(event) = std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .filter_map(|s| serde_json::from_str::<Value>(s).ok())
            .find(|v| v["outcome"] == "disconnect")
        {
            break event;
        }
        assert!(Instant::now() < until, "missing owner disconnect");
        std::thread::sleep(Duration::from_millis(2));
    };
    assert_eq!(event["reason"], "usb_read_err");
    assert_eq!(event["error"], "closed");
    assert_eq!(
        event["generation"],
        crate::rpc::encode_generation(server.generation)
    );
    assert_eq!(event["last_frame_id"], 0);
    assert_eq!(event["last_wire_seq"], 40);
    assert!(event["last_peer_status"].is_null());
    assert!(event["uptime_ns"].as_u64().unwrap() > 0);
    assert!(event["parked"].is_boolean() && event.get("onroad").is_some());
    assert_eq!(
        log.with_extension("previous.jsonl")
            .metadata()
            .unwrap()
            .len(),
        512 * 1024
    );
    assert!(log.metadata().unwrap().len() < 512 * 1024);
}

#[test]
fn r2_only_recovers_matched_infer_failures_and_bounds_the_streak() {
    let profile = grid::Profile::NooV8R2;
    let image = vec![0; contract::WARPED_BYTES];
    for (answer, status, extra, timing) in [
        (0, 3, false, 0),
        (1, 3, false, 0),
        (0, 3, true, 0),
        (0, 3, false, 2),
        (0, 2, false, 0),
    ] {
        let dir = tempfile::tempdir().unwrap();
        px::save_grid8(dir.path(), profile.id(), true).unwrap();
        let mut client = usb(
            dir.path(),
            nx4_peer(profile.id()),
            serde_json::to_value(profile.spec().unwrap()).unwrap(),
            grid::REPLY,
            true,
        );
        client.connect().unwrap();
        client.session_start().unwrap();
        let mut packed = client.session_contract().resting_packed().unwrap();
        for frame in 0..5 {
            warmup_motion(&mut packed, frame);
            let seq = client.sequence + 1;
            let mut msg = if frame == 1 {
                reply(seq, frame, 0, &[0.; grid::REPLY])
            } else {
                reply(seq, frame + answer, status, if extra { &[0.] } else { &[] })
            };
            msg.payload[8] = timing;
            client.transport.replies.push_back(msg);
            let mut trace = FrameTrace::new(frame);
            let result = client.infer_traced(
                frame,
                &image,
                &packed,
                Deadline::after(Duration::from_millis(145)).unwrap(),
                frame == 0,
                &mut trace,
            );
            assert_eq!(trace.wire_seq, Some(seq));
            if frame == 1 {
                assert!(result.is_ok());
                assert_eq!(client.r2_infer_failures, 0);
                continue;
            }
            assert_eq!(trace.peer_status, Some(status));
            assert_eq!(trace.peer_frame_id, Some(frame + answer));
            if frame == 4 || answer != 0 || status != 3 || extra {
                assert!(matches!(result, Err(Error::Peer(_))));
                assert!(client.dead());
                break;
            }
            assert!(matches!(result, Err(Error::R2InferFailed)));
            assert!(!client.dead());
            assert_eq!(trace.peer_us, Some([u32::from(timing), 0, 0]));
            assert!(client
                .grid8
                .as_ref()
                .unwrap()
                .needs_camera_reset(frame + 1, &packed));
        }
    }
    // A matched INFER_FAILED carrying real host timings (e.g. a 50 ms deadline
    // with high queue_us) must stay on the soft recovery path AND back off aux.
    let dir = tempfile::tempdir().unwrap();
    px::save_grid8(dir.path(), profile.id(), true).unwrap();
    let mut client = usb(
        dir.path(),
        nx4_peer(profile.id()),
        serde_json::to_value(profile.spec().unwrap()).unwrap(),
        grid::REPLY,
        true,
    );
    client.connect().unwrap();
    client.session_start().unwrap();
    let mut packed = client.session_contract().resting_packed().unwrap();
    warmup_motion(&mut packed, 0);
    let seq = client.sequence + 1;
    let mut msg = reply(seq, 0, 3, &[]);
    msg.payload[8..12].copy_from_slice(&34_516u32.to_le_bytes());
    msg.payload[12..16].copy_from_slice(&12_651u32.to_le_bytes());
    msg.payload[16..20].copy_from_slice(&50_200u32.to_le_bytes());
    client.transport.replies.push_back(msg);
    let mut trace = FrameTrace::new(0);
    let before = crate::now_ns();
    let result = client.infer_traced(
        0,
        &image,
        &packed,
        Deadline::after(Duration::from_millis(145)).unwrap(),
        true,
        &mut trace,
    );
    assert!(matches!(result, Err(Error::R2InferFailed)));
    assert!(!client.dead());
    assert_eq!(trace.peer_us, Some([34_516, 12_651, 50_200]));
    assert!(!client.aux_schedule.admit(
        Deadline::after(Duration::from_millis(12)).ok(),
        crate::now_ns()
    ));
    // The owner follows a failed reply with an expired slot. Its 100 ms pause
    // must leave the full 200 ms queue pause in place.
    client.set_aux(Arc::new(crate::aux::Hub::default()));
    client.aux_live = true;
    client.after_primary(Some(Deadline(0)), &mut trace).unwrap();
    let after = crate::now_ns();
    let slot = |at| Some(Deadline(at + 12_000_000));
    let still_paused = before + 199_999_999;
    assert!(!client.aux_schedule.admit(slot(still_paused), still_paused));
    let resumed = after + 200_000_000;
    assert!(client.aux_schedule.admit(slot(resumed), resumed));
    // A successful r2 reply with the same queue spike pauses aux too.
    client.aux_schedule = Default::default();
    warmup_motion(&mut packed, 1);
    let seq = client.sequence + 1;
    let mut msg = reply(seq, 1, 0, &[0.; grid::REPLY]);
    msg.payload[12..16].copy_from_slice(&12_651u32.to_le_bytes());
    client.transport.replies.push_back(msg);
    let before = crate::now_ns();
    client
        .infer_traced(
            1,
            &image,
            &packed,
            Deadline::after(Duration::from_millis(145)).unwrap(),
            false,
            &mut FrameTrace::new(1),
        )
        .unwrap();
    let still_paused = before + 199_999_999;
    assert!(!client.aux_schedule.admit(slot(still_paused), still_paused));
}

#[test]
fn r2_cannot_borrow_the_split_inventory_or_saved_approval() {
    let profile = Grid8::NooV8R2;
    let spec = serde_json::to_value(profile.spec().unwrap()).unwrap();
    for (key, value) in [
        (grid::R2_PLAN_KEY, Value::Null),
        (grid::R2_PLAN_KEY, json!(grid::MODEL_SHA)),
        (NX4_GRID8, json!([profile.id()])),
        (NX4_GRID8, Value::Null),
        (NooV8.capability(), json!(grid::SPEC_SHA)),
        (profile.capability(), json!(grid::SPEC_SHA)),
        ("cached_models", json!([NooV8.model()])),
    ] {
        let dir = tempfile::tempdir().unwrap();
        px::save_grid8(dir.path(), profile.id(), true).unwrap();
        let mut peer = nx4_peer(profile.id());
        peer[key] = value;
        let mut client = usb(dir.path(), peer, spec.clone(), grid::REPLY, true);
        assert!(client.connect().is_err(), "{key}");
        assert_ne!(px::profile(dir.path()).current_id, Some(profile.id()));
    }
}

fn nx4_peer(mode: &str) -> Value {
    let mut peer = hello();
    peer[NX4_LINK] = json!(mode);
    peer["carrot_aux_v1"] = json!(true);
    peer["carrot_aux_v2"] = json!(true);
    peer["carrot_boot_update_installed"] = json!(true);
    if mode != "parallax" {
        peer[NX4_GRID8] = json!([Px421.id(), NooV8.id()]);
        peer.as_object_mut().unwrap().remove(px::CAPABILITY);
    }
    if let Some(profile) = Grid8::from_id(mode) {
        peer["carrot_source_commit"] = json!(profile.source());
        peer[profile.capability()] = json!(profile.spec_sha());
        if profile == Grid8::NooV8R2 {
            peer[NX4_GRID8] = json!([Px421.id()]);
            peer[grid::R2_PLAN_KEY] = json!(grid::R2_PLAN_SHA);
            peer["cached_models"] = json!([profile.model()]);
            peer["loaded"] = json!(profile.model());
            peer["carrot_nav_u8_v1"] = json!(true);
        }
    }
    if mode == "base" {
        peer["carrot_source_commit"] = json!(NX4_BASE);
        peer["cached_models"] = json!(vec![jetson_pick::LS2_SHA; 6]);
        peer["loaded"] = json!(jetson_pick::LS2_SHA);
        peer.as_object_mut().unwrap().remove("stateful_v2");
        peer.as_object_mut().unwrap().remove(px::CAPABILITY);
    }
    peer
}

fn local_choice(cache: &Path) {
    px::save_grid8(cache, Px421.id(), true).unwrap();
}

fn legacy_grid8_peer(mode: &str) -> Value {
    let mut peer = nx4_peer("base");
    peer.as_object_mut().unwrap().remove(NX4_GRID8);
    peer[NX4_GRID8_407] = json!(["parallax407", NooV8.id()]);
    if mode != "base" {
        peer[NX4_LINK] = json!(mode);
        peer["carrot_source_commit"] = json!(match mode {
            "parallax407" => grid::PX407_SOURCE,
            "springbock_noo_v8" => grid::NOO407_SOURCE,
            _ => panic!("unknown 407 profile"),
        });
        peer["loaded"] = json!(PARALLAX_SHA);
        peer["cached_models"] = json!([PARALLAX_SHA]);
    }
    peer["stateful_v2"] = json!(true);
    peer["carrot_nav_u8_v1"] = json!(true);
    peer
}

#[test]
fn legacy_grid8_only_returns_to_ls2_and_allows_a_fresh_parked_retry() {
    for old in ["parallax407", NooV8.id()] {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path();
        let chain = format!("{}:springbok-1-0:n16-kr-v8", jetson_pick::LS2_ID);
        std::fs::write(cache.join("orin-model"), &chain).unwrap();
        std::fs::write(
            cache.join(jetson_pick::PARALLAX_ID),
            json!({"boot":"previous","current":false,"requested":true,"local":true,"grid8":old})
                .to_string(),
        )
        .unwrap();
        assert_eq!(px::profile(cache), px::Profile::default());
        assert!(px::save_grid8(cache, "parallax407", true).is_err());
        let peer = legacy_grid8_peer(old);
        let try_return = |parked, switch| {
            let mut client = usb(cache, peer.clone(), Value::Null, 0, parked);
            client.transport.replies.truncate(1);
            assert!(matches!(client.connect(), Err(Error::Closed)));
            assert_eq!(client.transport.sent.len(), 2);
            let first = packet(&client.transport.sent[0]).1;
            assert_eq!(first["client"][px::CAPABILITY], grid::SPEC_SHA);
            let (kind, action) = packet(&client.transport.sent[1]);
            let mut link = client.status.lock().unwrap().clone();
            assert_eq!(link["orin_nx4_mode"], "legacy_grid8");
            assert_eq!(link["orin_grid8_ready"], json!([]));
            assert!(link["grid8_profile"].is_null());
            if switch {
                assert_eq!(kind, 1);
                assert_eq!(action["tuna_nx4_select_v1"], "base");
                assert_eq!(action["tuna_nx4_parked"], true);
                assert_eq!(action["client"]["nonce"], first["client"]["nonce"]);
            } else {
                assert_eq!(kind, 12);
                assert_eq!(link["preparation"]["stage"], "nx4-wait-base");
                link["transport"] = json!("usb");
                link["updated"] = json!(100.);
                let diag = crate::status::diagnostics(&link, &link, &Value::Null, 100.).unwrap();
                assert_eq!(diag.orin_nx4_mode, Some("legacy_grid8"));
                assert!(!diag.fresh && diag.grid8_profile.is_none());
                let stale = crate::status::diagnostics(&link, &link, &Value::Null, 103.).unwrap();
                assert_eq!(stale.orin_nx4_mode, None);
                link["telemetry_updated"] = json!(100.);
                link["telemetry"] = json!({"carrot_health":{"age_s":0.1}});
                let diag = crate::status::diagnostics(&link, &link, &Value::Null, 100.).unwrap();
                assert_eq!(diag.orin_nx4_mode, Some("legacy_grid8"));
                assert!(diag.fresh && diag.grid8_profile.is_none());
            }
            client
        };
        try_return(false, false);
        try_return(true, true);
        try_return(true, true);
        try_return(true, false);
        assert!(px::save(cache, false, false).is_err());
        let waiting = try_return(true, false);
        waiting.require_setup().unwrap();
        px::save(cache, false, true).unwrap();
        // The live wait loop must see the new request and retire the
        // existing session, even though both choices resolve to base.
        assert!(matches!(
            waiting.require_setup(),
            Err(Error::Contract("Orin selection changed during preparation"))
        ));
        try_return(true, true);
        let mut base = v8_ls2(cache, legacy_grid8_peer("base"), true);
        assert_eq!(
            base.connect().unwrap()["artifact_sha256"],
            jetson_pick::LS2_SHA
        );
        assert_eq!(
            std::fs::read_to_string(cache.join("orin-model")).unwrap(),
            chain
        );
    }
}

#[test]
fn px420_selector_keeps_original_noo_selectable_after_a_failed_update() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path();
    std::fs::write(cache.join("orin-model"), jetson_pick::LS2_ID).unwrap();
    let mut peer = nx4_peer("base");
    peer["stateful_v2"] = json!(true);
    peer["carrot_nav_u8_v1"] = json!(true);
    peer[NX4_GRID8_420] = json!(["parallax420", NooV8.id()]);
    assert_eq!(grid8_inventory(&peer), None);
    peer.as_object_mut().unwrap().remove(NX4_GRID8);
    assert_eq!(grid8_inventory(&peer), Some(vec![NooV8.id()]));
    for bad in [
        json!([Px421.id()]),
        json!([NooV8.id(), NooV8.id()]),
        json!(null),
    ] {
        let mut bad_peer = peer.clone();
        bad_peer[NX4_GRID8_420] = bad;
        assert_eq!(grid8_inventory(&bad_peer), None);
    }
    assert!(px::save_grid8(cache, "parallax420", true).is_err());
    px::save_grid8(cache, Px421.id(), true).unwrap();
    let mut base = v8_ls2(cache, peer.clone(), true);
    assert_eq!(
        base.connect().unwrap()["artifact_sha256"],
        jetson_pick::LS2_SHA
    );
    assert_eq!(
        base.status.lock().unwrap()["orin_grid8_ready"],
        json!([NooV8.id()])
    );
    px::save_grid8(cache, NooV8.id(), true).unwrap();
    let mut switch = usb(cache, peer, Value::Null, 0, true);
    assert!(matches!(switch.connect(), Err(Error::Closed)));
    let request = packet(&switch.transport.sent[1]).1;
    assert_eq!(request["tuna_nx4_select_v1"], NooV8.id());
    assert_eq!(request["client"][NooV8.capability()], grid::SPEC_SHA);
    let mut active = nx4_peer(NooV8.id());
    active.as_object_mut().unwrap().remove(NX4_GRID8);
    active[NX4_GRID8_420] = json!([NooV8.id()]);
    let spec = serde_json::to_value(px::spec().unwrap()).unwrap();
    let mut client = usb(cache, active, spec, grid::REPLY, true);
    assert_eq!(client.connect().unwrap()["grid8_profile"], NooV8.id());
}

#[test]
fn previous_weights_only_return_to_ls2_and_never_activate_a_new_choice() {
    let spec = serde_json::to_value(px::spec().unwrap()).unwrap();
    for (profile, old_source, old_key) in [
        (Px421, Px421.source(), "carrot_parallax_v421_bsd"),
        (
            Grid8::NooV8R2,
            grid::R2_PX420_SOURCE,
            "carrot_springbock_noo_v8_r2_px420_bsd",
        ),
        // V4.2.9, V4.2.11 and V4.2.12 use the same host source as the current weights.
        (Px421, Px421.source(), "carrot_parallax_v429_bsd"),
        (
            Grid8::NooV8R2,
            Grid8::NooV8R2.source(),
            "carrot_springbock_noo_v8_r2_px429_bsd",
        ),
        (Px421, Px421.source(), "carrot_parallax_v4211_bsd"),
        (
            Grid8::NooV8R2,
            Grid8::NooV8R2.source(),
            "carrot_springbock_noo_v8_r2_px4211_bsd",
        ),
        (Px421, Px421.source(), "carrot_parallax_v4212_bsd"),
        (
            Grid8::NooV8R2,
            Grid8::NooV8R2.source(),
            "carrot_springbock_noo_v8_r2_px4212_bsd",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path();
        std::fs::write(cache.join("orin-model"), jetson_pick::LS2_ID).unwrap();
        px::save_grid8(cache, profile.id(), true).unwrap();
        // The previous selector answers this client with an empty 4.2.0 list.
        let mut base = nx4_peer("base");
        base.as_object_mut().unwrap().remove(NX4_GRID8);
        base[NX4_GRID8_420] = json!([]);
        base["stateful_v2"] = json!(true);
        base["carrot_nav_u8_v1"] = json!(true);
        let mut client = v8_ls2(cache, base, true);
        assert_eq!(
            client.connect().unwrap()["artifact_sha256"],
            jetson_pick::LS2_SHA
        );
        assert_eq!(client.status.lock().unwrap()["orin_grid8_ready"], json!([]));
        // Do not trust a list that was not addressed to this client.
        for previous in [NX4_GRID8_421, NX4_GRID8_429, NX4_GRID8_4211, NX4_GRID8_4212] {
            let mut listed = nx4_peer("base");
            listed[previous] = json!([Px421.id()]);
            assert_eq!(grid8_inventory(&listed), None);
            listed.as_object_mut().unwrap().remove(NX4_GRID8);
            assert_eq!(grid8_inventory(&listed), None);
        }

        let mut active = nx4_peer(profile.id());
        active["carrot_source_commit"] = json!(old_source);
        let map = active.as_object_mut().unwrap();
        map.remove(profile.capability());
        map.remove(NX4_GRID8);
        map.remove(grid::R2_PLAN_KEY);
        active[old_key] = json!(profile.spec_sha());
        active[NX4_GRID8_420] = json!([]);
        let mut client = usb(cache, active.clone(), Value::Null, 0, true);
        assert!(matches!(client.connect(), Err(Error::Closed)));
        assert_eq!(
            packet(&client.transport.sent[1]).1["tuna_nx4_select_v1"],
            "base"
        );
        assert!(client.status.lock().unwrap()["grid8_profile"].is_null());
        // Even a wrong ready list cannot bind the old policy to the shared graph.
        active.as_object_mut().unwrap().remove(NX4_GRID8_420);
        active[NX4_GRID8] = json!([Px421.id()]);
        if profile == Grid8::NooV8R2 {
            active[grid::R2_PLAN_KEY] = json!(grid::R2_PLAN_SHA);
        }
        let mut client = usb(cache, active, spec.clone(), grid::REPLY, true);
        assert!(client.connect().is_err());
        assert_ne!(px::profile(cache).current_id, Some(profile.id()));
    }
}

#[test]
fn standalone_px420_only_returns_to_base_and_retrained_noo_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path();
    px::save_grid8(cache, NooV8.id(), true).unwrap();
    let mut peer = nx4_peer(NooV8.id());
    peer["carrot_source_commit"] = json!("851bd3db96405ffc7fe025e4f2d510568cf3bafa");
    assert_eq!(nx4_mode(&peer), None);
    peer[NX4_LINK] = json!("parallax420");
    peer["carrot_source_commit"] = json!(grid::PX420_SOURCE);
    peer.as_object_mut().unwrap().remove(NX4_GRID8);
    peer[NX4_GRID8_420] = json!(["parallax420", NooV8.id()]);
    assert_eq!(nx4_mode(&peer), Some("legacy_grid8"));
    let mut client = usb(cache, peer, Value::Null, 0, true);
    assert!(matches!(client.connect(), Err(Error::Closed)));
    assert_eq!(
        packet(&client.transport.sent[1]).1["tuna_nx4_select_v1"],
        "base"
    );
    assert_eq!(client.status.lock().unwrap()["orin_grid8_ready"], json!([]));
}

#[test]
fn same_noo_id_does_not_authorize_a_407_or_mixed_inventory() {
    for mixed in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path();
        std::fs::write(cache.join("orin-model"), jetson_pick::LS2_ID).unwrap();
        px::save_grid8(cache, NooV8.id(), true).unwrap();
        let mut peer = legacy_grid8_peer("base");
        peer[NX4_GRID8_407] = json!([NooV8.id()]);
        if mixed {
            peer[NX4_GRID8] = json!([NooV8.id()]);
        }
        let mut base = v8_ls2(cache, peer, true);
        assert_eq!(
            base.connect().unwrap()["artifact_sha256"],
            jetson_pick::LS2_SHA
        );
        assert_eq!(base.status.lock().unwrap()["orin_grid8_ready"], json!([]));
        assert_eq!(packet(&base.transport.sent[1]).0, 3);
        let mut old = legacy_grid8_peer(NooV8.id());
        old[NooV8.capability()] = json!(grid::SPEC_SHA);
        old[NX4_GRID8] = json!([NooV8.id()]);
        let mut refused = usb(cache, old, Value::Null, 0, true);
        assert!(matches!(refused.connect(), Err(Error::Closed)));
        assert_eq!(
            packet(&refused.transport.sent[1]).1["tuna_nx4_select_v1"],
            "base"
        );
    }
}

#[test]
fn grid8_ready_peer_and_telemetry_keep_only_the_current_verified_id() {
    for profile in [Px421, NooV8] {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path();
        px::save_grid8(cache, profile.id(), true).unwrap();
        let hello = nx4_peer(profile.id());
        let mut client = usb(
            cache,
            hello.clone(),
            serde_json::to_value(px::spec().unwrap()).unwrap(),
            grid::REPLY,
            true,
        );
        client.connect().unwrap();
        assert_eq!(client.status.lock().unwrap()["grid8_profile"], profile.id());
        let telemetry = json!({"carrot_health":{"age_s":0.25,"severity":"ok"}});
        client.report("ready", "ready", Some(&hello), Some(&telemetry));
        let mut link = client.status.lock().unwrap().clone();
        link["transport"] = json!("usb");
        assert!(link["telemetry_updated"].as_f64().is_some_and(|v| v > 0.));
        // The supplied health sample is already 0.25 s old. Use an exact
        // timestamp so adding 2.75 s cannot round across a binary exponent.
        let now = 100.0_f64;
        link["telemetry_updated"] = json!(now);
        assert_eq!(link["grid8_profile"], profile.id());
        assert_eq!(link["model"], profile.name());
        assert_eq!(link["orin_nx4_mode"], profile.id());
        let identity = |link: &Value, time| {
            let diag = crate::status::diagnostics(link, link, &Value::Null, time).unwrap();
            (diag.grid8_profile, diag.orin_nx4_mode)
        };
        assert_eq!(
            identity(&link, now),
            (Some(profile.id()), Some(profile.id()))
        );
        let cutoff = now + 2.75;
        assert_eq!(
            identity(&link, cutoff.next_down()),
            (Some(profile.id()), Some(profile.id()))
        );
        assert_eq!(identity(&link, cutoff), (None, None));
        link["grid8_profile"] = json!(if profile == NooV8 {
            Px421.id()
        } else {
            NooV8.id()
        });
        assert_eq!(identity(&link, now).0, None);
        link["transport"] = json!("tcp");
        assert_eq!(identity(&link, now), (None, None));
    }
}

#[test]
fn grid8_no_forecast_or_uncleared_warmup_returns_to_base_until_explicit_retry() {
    for stale in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path();
        px::save_grid8(cache, NooV8.id(), true).unwrap();
        let peer = nx4_peer(NooV8.id());
        let spec = serde_json::to_value(px::spec().unwrap()).unwrap();
        let mut bad = usb(cache, peer.clone(), spec.clone(), grid::REPLY, true);
        px::LocalBoot::set_active(cache, Some(Px421)).unwrap();
        if stale {
            let mut row = vec![0.; grid::REPLY];
            row[grid::REPLY - 1] = 1.;
            bad.transport.replies[38] = reply(39, 36, 0, &row);
        } else {
            for frame in 30..36 {
                bad.transport.replies[2 + frame] =
                    reply(3 + frame as u32, frame as u32, 0, &[0.; grid::REPLY]);
            }
        }
        assert!(bad.connect().is_err());
        assert!(selection::approved(cache).unwrap().is_none());
        assert!(!px::profile(cache).current);
        assert!(px::profile(cache).failed);
        let mut fallback = usb(cache, peer.clone(), Value::Null, 0, true);
        assert!(matches!(fallback.connect(), Err(Error::Closed)));
        assert_eq!(
            packet(&fallback.transport.sent[1]).1["tuna_nx4_select_v1"],
            "base"
        );
        px::save_grid8(cache, NooV8.id(), true).unwrap();
        assert!(!px::profile(cache).failed);
        let mut retry = usb(cache, peer, spec, grid::REPLY, true);
        assert_eq!(retry.connect().unwrap()["grid8_profile"], NooV8.id());
    }
}

#[test]
fn official_legacy_waits_for_reboot_and_clears_previous_session_identity() {
    for parked in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path();
        local_choice(cache);
        px::LocalBoot::set_active(cache, Some(NooV8)).unwrap();
        let mut client = usb(cache, hello(), Value::Null, 0, parked);
        *client.status.lock().unwrap() = json!({"model":NooV8.name(), "sha256":PARALLAX_SHA,
            "grid8_profile":NooV8.id(), "orin_nx4_mode":NooV8.id(), "telemetry_updated":12.0,
            "telemetry":{"carrot_health":{"severity":"error"}}, "timings":[1,2,3]});
        assert!(client.connect().is_err());
        assert_eq!(
            client
                .transport
                .sent
                .iter()
                .map(|p| packet(p).0)
                .collect::<Vec<_>>(),
            [1, 12]
        );
        assert!(!px::profile(cache).current);
        let link = client.status.lock().unwrap().clone();
        assert_eq!(link["state"], "loading");
        assert_eq!(link["preparation"]["stage"], "legacy-wait-reboot");
        assert_eq!(link["orin_legacy_official"], true);
        assert!(link.get("model").is_none());
        assert!(!jetson_pick::health_error(&link));
        for key in [
            "timings",
            "sha256",
            "grid8_profile",
            "orin_nx4_mode",
            "telemetry_updated",
        ] {
            assert!(link[key].is_null(), "{key}");
        }
        client.report("loading", "hello", Some(&nx4_peer("parallax")), None);
        assert_eq!(client.status.lock().unwrap()["orin_legacy_official"], false);
    }
}

#[test]
fn legacy_host_recovery_reoffers_only_the_old_key_then_requests_base() {
    let dir = tempfile::tempdir().unwrap();
    local_choice(dir.path());
    let mut legacy = nx4_peer("parallax");
    legacy.as_object_mut().unwrap().remove(NX4_LINK);
    legacy.as_object_mut().unwrap().remove(px::CAPABILITY);
    let mut client = usb(dir.path(), legacy, Value::Null, 0, true);
    client.transport.replies[1] = json_reply(2, 2, nx4_peer("parallax"));
    assert!(matches!(client.connect(), Err(Error::Closed)));
    assert_eq!(client.transport.sent.len(), 3);
    let requests = client
        .transport
        .sent
        .iter()
        .map(|p| packet(p).1)
        .collect::<Vec<_>>();
    let nonce = &requests[0]["client"]["nonce"];
    assert_eq!(requests[0]["client"][Px421.capability()], grid::SPEC_SHA);
    assert_eq!(requests[1]["client"][px::CAPABILITY], grid::SPEC_SHA);
    assert!(requests[1]["client"].get(Px421.capability()).is_none());
    assert_eq!(requests[2]["tuna_nx4_select_v1"], "base");
    assert!(requests.iter().all(|r| &r["client"]["nonce"] == nonce));
}

fn v8_ls2(cache: &Path, peer: Value, parked: bool) -> Client<AppWire> {
    let spec = jetson_pick::ls2_spec().unwrap();
    let mut client = usb(
        cache,
        peer,
        Value::Null,
        spec.output_count().unwrap(),
        parked,
    );
    client.transport.replies[1] = json_reply(
        4,
        2,
        json!({"state":"ready", "sha256":jetson_pick::LS2_SHA, "spec":spec}),
    );
    client
}

fn packet(bytes: &[u8]) -> (u16, Value) {
    let header =
        Header::decode_version(bytes[..32].try_into().unwrap(), wire::Version::V2).unwrap();
    let body = serde_json::from_slice(&bytes[32..32 + header.length as usize]).unwrap();
    (header.kind, body)
}

#[test]
fn nx4_v8_keeps_approved_ls2_without_switch_or_px_on_unavailable_or_moving_hello() {
    for missing in [NX4_LINK, "carrot_aux_v2", "severity", "telemetry", "park"] {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path();
        local_choice(cache);
        let saved = format!("{}:springbok-1-0:n16-kr-v8", jetson_pick::LS2_ID);
        std::fs::write(cache.join("orin-model"), &saved).unwrap();
        let spec = jetson_pick::ls2_spec().unwrap();
        selection::remember(cache, &spec).unwrap();
        let mut peer = nx4_peer("base");
        peer["stateful_v2"] = json!(true);
        peer["carrot_nav_u8_v1"] = json!(true);
        match missing {
            "severity" => peer[missing] = json!("error"),
            "telemetry" => peer[missing] = json!({"carrot_health":{"severity":"error"}}),
            "park" => {}
            _ => {
                peer.as_object_mut().unwrap().remove(missing);
            }
        }
        let mut client = v8_ls2(cache, peer, missing != "park");
        assert_eq!(
            client.connect().unwrap()["artifact_sha256"],
            jetson_pick::LS2_SHA,
            "{missing}"
        );
        let (kind, request) = packet(&client.transport.sent[1]);
        assert_eq!(kind, 3);
        assert_eq!(request["sha256"], jetson_pick::LS2_SHA);
        assert_eq!(client.transport.sent.len(), 12);
        assert_eq!(selection::approved(cache).unwrap(), Some(spec));
        assert_eq!(jetson_pick::read(cache).unwrap(), jetson_pick::LS2_ID);
        assert_eq!(
            std::fs::read_to_string(cache.join("orin-model")).unwrap(),
            saved
        );
        assert_eq!(
            client.app.as_ref().unwrap().orin_changed(),
            missing == "park"
        );
        let profile = px::profile(cache);
        assert!(profile.local && profile.requested && !profile.current);
        assert!(!cache.join("ls2-install-boot").exists());
        assert_eq!(
            px::device_release(),
            include_bytes!("../../../data/host_release.json")
        );
    }
}

#[test]
fn moving_base_never_overwrites_the_previous_grid8_approval() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path();
    selection::remember(cache, &px::spec().unwrap()).unwrap();
    std::fs::write(cache.join("orin-model"), jetson_pick::LS2_ID).unwrap();
    let mut peer = nx4_peer("base");
    peer["stateful_v2"] = json!(true);
    peer["carrot_nav_u8_v1"] = json!(true);
    let mut client = v8_ls2(cache, peer, false);
    assert!(matches!(
        client.connect(),
        Err(Error::Contract("park before changing the Orin model"))
    ));
    assert_eq!(client.transport.sent.len(), 1);
    assert_eq!(
        selection::approved(cache).unwrap().unwrap().sha256,
        PARALLAX_SHA
    );
}

#[test]
fn nx4_declined_switch_is_bounded_across_clients_and_falls_back_to_v8() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path();
    local_choice(cache);
    std::fs::write(cache.join("orin-model"), jetson_pick::LS2_ID).unwrap();
    let mut peer = nx4_peer("base");
    peer["stateful_v2"] = json!(true);
    peer["carrot_nav_u8_v1"] = json!(true);
    for _ in 0..2 {
        let mut client = v8_ls2(cache, peer.clone(), true);
        assert!(matches!(client.connect(), Err(Error::Closed)));
        assert!(client.transport.closed);
        assert_eq!(client.transport.sent.len(), 2);
        let (kind, select) = packet(&client.transport.sent[1]);
        assert_eq!(kind, 1);
        assert_eq!(select["tuna_nx4_select_v1"], Px421.id());
        assert!(!px::profile(cache).current);
    }
    let mut client = v8_ls2(cache, peer.clone(), true);
    assert_eq!(
        client.connect().unwrap()["artifact_sha256"],
        jetson_pick::LS2_SHA
    );
    assert!(!client.app.as_ref().unwrap().orin_changed());
    assert!(!px::profile(cache).current);
    assert!(px::profile(cache).failed);
    assert_eq!(jetson_pick::read(cache).unwrap(), jetson_pick::LS2_ID);
    px::save_grid8(cache, Px421.id(), true).unwrap();
    assert!(client.app.as_ref().unwrap().orin_changed());
    let mut retry = v8_ls2(cache, peer, true);
    assert!(matches!(retry.connect(), Err(Error::Closed)));
    assert_eq!(
        packet(&retry.transport.sent[1]).1["tuna_nx4_select_v1"],
        Px421.id()
    );
}

#[test]
fn nx4_live_ls2_to_px_and_back_preserves_only_display_inventory_across_sessions() {
    use jetson_pick::{LS2_ID, LS2_SHA, SPRINGBOK_ID, SPRINGBOK_SHA, T6W5_ID, T6W5_SHA};
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path();
    std::fs::write(cache.join("orin-model"), LS2_ID).unwrap();
    let mut base = nx4_peer("base");
    base["stateful_v2"] = json!(true);
    base["carrot_nav_u8_v1"] = json!(true);
    base["cached_models"] = json!([LS2_SHA]);
    let mut ls2 = v8_ls2(cache, base.clone(), true);
    assert_eq!(ls2.connect().unwrap()["artifact_sha256"], LS2_SHA);
    assert!(!ls2.app.as_ref().unwrap().orin_changed());
    assert!(px::save_grid8(cache, Px421.id(), false).is_err());
    px::save_grid8(cache, Px421.id(), true).unwrap();
    assert!(!px::profile(cache).current);
    ls2.idle_at = 0;
    assert!(matches!(
        ls2.idle(),
        Err(Error::Contract("parked Orin model preparation requested"))
    ));
    assert!(ls2.transport.closed);

    // The very first HELLO may be the only chance to inspect the base cache.
    base["cached_models"] = json!([LS2_SHA, T6W5_SHA, SPRINGBOK_SHA]);
    let mut switch = v8_ls2(cache, base.clone(), true);
    assert!(matches!(switch.connect(), Err(Error::Closed)));
    assert_eq!(
        packet(&switch.transport.sent[1]).1["tuna_nx4_select_v1"],
        Px421.id()
    );
    let spec = serde_json::to_value(px::spec().unwrap()).unwrap();
    let mut px_client = usb(cache, nx4_peer(Px421.id()), spec, px::REPLY, true);
    assert_eq!(
        px_client.connect().unwrap()["artifact_sha256"],
        PARALLAX_SHA
    );
    assert!(px::profile(cache).current);
    assert!(!px_client.app.as_ref().unwrap().orin_changed());
    {
        let status = px_client.status.lock().unwrap();
        assert_eq!(status["orin_nx4_local"], true);
        assert_eq!(status["sha256"], PARALLAX_SHA);
        assert_eq!(
            status["orin_boot_cached"],
            json!([LS2_ID, T6W5_ID, SPRINGBOK_ID])
        );
        assert_eq!(status["orin_ls2_cached"], false);
        assert_eq!(status["orin_t6w5_cached"], false);
        assert_eq!(status["orin_springbok_cached"], false);
    }
    px::save(cache, false, true).unwrap();
    assert!(px::profile(cache).current);
    assert!(px_client.app.as_ref().unwrap().orin_changed());
    let mut restore = usb(cache, nx4_peer(Px421.id()), Value::Null, 0, true);
    assert!(matches!(restore.connect(), Err(Error::Closed)));
    assert_eq!(
        packet(&restore.transport.sent[1]).1["tuna_nx4_select_v1"],
        "base"
    );
    base["cached_models"] = json!([LS2_SHA]);
    let mut restored = v8_ls2(cache, base, true);
    assert_eq!(restored.connect().unwrap()["artifact_sha256"], LS2_SHA);
    assert_eq!(
        restored.status.lock().unwrap()["orin_boot_cached"],
        json!([LS2_ID])
    );
    assert_eq!(px::profile(cache), px::Profile::default());
    assert!(!restored.app.as_ref().unwrap().orin_changed());
}

#[test]
fn nx4_shift_out_of_park_or_cancel_before_second_hello_never_sends_switch() {
    for cancel in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().to_owned();
        px::save_grid8(&cache, Px421.id(), true).unwrap();
        let mut client = v8_ls2(&cache, nx4_peer("base"), true);
        let first = std::sync::atomic::AtomicBool::new(true);
        client.app.as_mut().unwrap().parked = Arc::new(move || {
            if first.swap(false, std::sync::atomic::Ordering::Relaxed) {
                if cancel {
                    px::save(&cache, false, true).unwrap();
                }
                true
            } else {
                cancel
            }
        });
        assert!(client.connect().is_err());
        assert_eq!(client.transport.sent.len(), 1);
    }
}

#[test]
fn nx4_active_px_rejoins_through_transient_health_only_with_an_exact_engine() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path();
    local_choice(cache);
    let spec = serde_json::to_value(px::spec().unwrap()).unwrap();
    let mut peer = nx4_peer(Px421.id());
    peer["severity"] = json!("error");
    assert!(usb(cache, peer.clone(), spec.clone(), px::REPLY, false)
        .connect()
        .is_err());
    for parked in [true, false] {
        let mut client = usb(cache, peer.clone(), spec.clone(), px::REPLY, parked);
        assert_eq!(client.connect().unwrap()["artifact_sha256"], PARALLAX_SHA);
        assert!(px::profile(cache).current);
        assert_eq!(jetson_pick::read(cache).unwrap(), Px421.id());
        assert_eq!(client.status.lock().unwrap()["orin_hello_error"], true);
    }
    for (key, value) in [
        ("engine_state", json!("failed")),
        ("loaded", Value::Null),
        ("cached_models", json!([])),
    ] {
        local_choice(cache);
        let mut bad = peer.clone();
        bad[key] = value;
        let mut client = usb(cache, bad, spec.clone(), px::REPLY, true);
        assert!(client.connect().is_err());
        assert_eq!(client.transport.sent.len(), 1);
    }
}

#[test]
fn nx4_restore_never_drives_px_after_two_unconfirmed_switches() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path();
    for attempt in 0..3 {
        let mut client = usb(cache, nx4_peer(Px421.id()), Value::Null, 0, true);
        client.transport.replies.truncate(1);
        assert!(matches!(client.connect(), Err(Error::Closed)));
        assert_eq!(client.transport.sent.len(), 2);
        let (kind, request) = packet(&client.transport.sent[1]);
        if attempt < 2 {
            assert_eq!(kind, 1);
            assert_eq!(request["tuna_nx4_select_v1"], "base");
        } else {
            assert_eq!(kind, 12);
            assert!(request.get("tuna_nx4_select_v1").is_none());
        }
        assert!(selection::approved(cache).unwrap().is_none());
    }
}

#[test]
fn nx4_separate_cache_requires_explicit_host_and_both_aux_contracts() {
    let mut link = json!({"state":"ready","transport":"usb"});
    let base = nx4_peer("base");
    parallax_inventory(&mut link, &base);
    assert_eq!(link["orin_nx4_local"], true);
    assert_eq!(
        jetson_pick::grid8_blocked_reason(&link, true, Px421.id()),
        None
    );
    let mut disabled = base.clone();
    disabled.as_object_mut().unwrap().remove(NX4_LINK);
    disabled["cached_models"] = json!([jetson_pick::LS2_SHA]);
    disabled["carrot_aux_v1"] = json!(false);
    disabled["carrot_aux_v2"] = json!(false);
    parallax_inventory(&mut link, &disabled);
    assert_eq!(link["orin_grid8_ready"], json!([]));
    assert_eq!(
        jetson_pick::grid8_blocked_reason(&link, true, Px421.id()),
        Some("nx4_link_required")
    );
    for key in [
        NX4_LINK,
        "carrot_aux_v2",
        "carrot_aux_v1",
        "carrot_boot_update_installed",
        "carrot_source_commit",
        "cached_models",
    ] {
        let mut peer = base.clone();
        peer.as_object_mut().unwrap().remove(key);
        parallax_inventory(&mut link, &peer);
        assert_eq!(link["orin_nx4_local"], false, "{key}");
        assert_eq!(
            jetson_pick::grid8_blocked_reason(&link, true, Px421.id()),
            Some("nx4_link_required")
        );
    }
}

#[test]
fn nx4_cancel_clears_active_px_even_when_base_omits_selector() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path();
    local_choice(cache);
    px::LocalBoot::set_active(cache, Some(Px421)).unwrap();
    px::save(cache, false, true).unwrap();
    assert!(px::profile(cache).current);
    std::fs::write(cache.join("orin-model"), jetson_pick::LS2_ID).unwrap();
    let mut peer = nx4_peer("base");
    peer.as_object_mut().unwrap().remove(NX4_LINK);
    peer["stateful_v2"] = json!(true);
    peer["carrot_nav_u8_v1"] = json!(true);
    let mut client = v8_ls2(cache, peer, true);
    assert_eq!(
        client.connect().unwrap()["artifact_sha256"],
        jetson_pick::LS2_SHA
    );
    assert_eq!(px::profile(cache), px::Profile::default());
    assert_eq!(jetson_pick::read(cache).unwrap(), jetson_pick::LS2_ID);
    assert!(!client.app.as_ref().unwrap().orin_changed());
    assert!(px::save(cache, true, true).is_err());
    assert_eq!(px::profile(cache), px::Profile::default());
}

#[test]
fn nx4_cancel_during_v8_fallback_must_not_switch_on_a_later_parked_hello() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path();
    local_choice(cache);
    std::fs::write(cache.join("orin-model"), jetson_pick::LS2_ID).unwrap();
    px::save(cache, false, true).unwrap();
    let mut peer = nx4_peer("base");
    peer["stateful_v2"] = json!(true);
    peer["carrot_nav_u8_v1"] = json!(true);
    let mut client = v8_ls2(cache, peer, true);
    assert_eq!(
        client.connect().unwrap()["artifact_sha256"],
        jetson_pick::LS2_SHA
    );
    assert_eq!(packet(&client.transport.sent[1]).0, 3);
    assert!(!client.app.as_ref().unwrap().orin_changed());
    assert!(!px::profile(cache).requested);
}
#[test]
fn nx4_parked_switch_requires_a_new_connection_in_both_directions() {
    for (from, to) in [
        ("base", Px421.id()),
        ("parallax", "base"),
        ("base", NooV8.id()),
        (Px421.id(), NooV8.id()),
        (NooV8.id(), Px421.id()),
        (NooV8.id(), "base"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path();
        px::LocalBoot::set_active(cache, Grid8::from_id(from)).unwrap();
        if to != "base" {
            px::save_grid8(cache, to, true).unwrap();
        }
        for parked in [false, true] {
            let mut client = usb(cache, nx4_peer(from), Value::Null, 0, parked);
            assert!(client.connect().is_err());
            let sent = &client.transport.sent;
            assert_eq!(sent.len(), if parked || from != "base" { 2 } else { 1 });
            let read = |i: usize| packet(&sent[i]).1;
            assert!(read(0).get("tuna_nx4_select_v1").is_none());
            let cap = Grid8::from_id(to).map_or(px::CAPABILITY, Grid8::capability);
            assert_eq!(read(0)["client"][cap], grid::SPEC_SHA);
            if parked {
                assert_eq!(px::profile(cache).current_id, None);
                assert_eq!(read(1)["tuna_nx4_select_v1"], to);
                assert_eq!(read(1)["tuna_nx4_parked"], true);
                if to != "base" {
                    assert_eq!(read(1)["client"], read(0)["client"]);
                } else {
                    assert_eq!(read(1)["client"].as_object().unwrap().len(), 2);
                }
                assert_eq!(read(0)["client"]["nonce"], read(1)["client"]["nonce"]);
                assert_eq!(wire::word(&sent[0], 8) + 1, wire::word(&sent[1], 8));
            } else if from != "base" {
                assert_eq!(packet(&sent[1]).0, 12);
                assert_eq!(
                    px::profile(cache).current_id,
                    Grid8::from_id(from).map(Grid8::id)
                );
            }
        }
    }
}
#[test]
fn nx4_local_never_uses_official_px_or_a_host_without_ccnc() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path();
    local_choice(cache);
    let release: Value = serde_json::from_slice(px::device_release()).unwrap();
    assert_eq!(release["source_commit"], NX4_BASE);
    let spec = serde_json::to_value(px::spec().unwrap()).unwrap();
    for key in [
        NX4_LINK,
        "carrot_aux_v1",
        "carrot_aux_v2",
        Px421.capability(),
    ] {
        local_choice(cache);
        let mut peer = nx4_peer(Px421.id());
        peer.as_object_mut().unwrap().remove(key);
        let mut client = usb(cache, peer, spec.clone(), px::REPLY, true);
        assert!(client.connect().is_err());
        assert_eq!(client.transport.sent.len(), 1);
    }
    local_choice(cache);
    let mut client = usb(cache, nx4_peer(Px421.id()), spec, px::REPLY, true);
    assert_eq!(client.connect().unwrap()["artifact_sha256"], PARALLAX_SHA);
    px::save(cache, false, true).unwrap();
    assert!(px::profile(cache).local);
    assert_eq!(
        px::device_release(),
        include_bytes!("../../../data/host_release.json")
    );
}

#[test]
fn maintenance_before_retirement_can_return_to_original_noo_on_fresh_owner() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path();
    std::fs::write(cache.join("orin-model"), "ls2-nav-v2-a0:default").unwrap();
    px::save_grid8(cache, NooV8.id(), true).unwrap();
    let request = px::local_request(cache).unwrap();
    for _ in 0..2 {
        assert!(px::LocalBoot::claim(cache, request, false).unwrap());
    }
    px::LocalBoot::set_active(cache, Some(NooV8)).unwrap();
    assert!(!px::LocalBoot::claim(cache, request, false).unwrap());
    assert!(px::return_ready(cache, Px421.id(), true).is_err());
    px::return_ready(cache, NooV8.id(), true).unwrap();
    let mut returning = usb(cache, nx4_peer(Px421.id()), Value::Null, 0, true);
    assert!(returning.connect().is_err());
    assert_eq!(
        packet(&returning.transport.sent[1]).1["tuna_nx4_select_v1"],
        NooV8.id()
    );
    let spec = serde_json::to_value(px::spec().unwrap()).unwrap();
    let path = cache.join("owner.sock");
    let client = usb(cache, nx4_peer(NooV8.id()), spec, grid::REPLY, true);
    let mut owner = crate::owner::Server::spawn(client, &path).unwrap();
    let until = std::time::Instant::now() + Duration::from_secs(5);
    while !owner.ready.load(std::sync::atomic::Ordering::Acquire) {
        assert!(
            std::time::Instant::now() < until,
            "{}",
            owner.error.lock().unwrap()
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    let mut proxy = crate::rpc::ProxyClient::connect(&path).unwrap();
    assert_eq!(proxy.generation, owner.generation);
    assert_ne!(proxy.generation, [0; 16]);
    assert_eq!(proxy.session.grid8, Some(NooV8));
    assert_eq!(proxy.session.spec.sha256, NooV8.model());
    assert!(px::local_request(cache).unwrap() == request);
    proxy.close();
    owner.stop(Duration::from_secs(2)).unwrap();
}

#[test]
fn r2_returns_after_maintenance_or_stays_on_the_saved_base_with_its_choice_kept() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path();
    let saved = "ls2-nav-v2-a0:springbok-1-0:n16-kr-v8";
    std::fs::write(cache.join("orin-model"), saved).unwrap();
    selection::remember(cache, &jetson_pick::ls2_spec().unwrap()).unwrap();
    let r2 = Grid8::NooV8R2;
    px::save_grid8(cache, r2.id(), true).unwrap();
    let request = px::local_request(cache).unwrap();
    for _ in 0..2 {
        assert!(px::LocalBoot::claim(cache, request, false).unwrap());
    }
    px::LocalBoot::set_active(cache, Some(r2)).unwrap();
    assert!(px::return_ready(cache, jetson_pick::LS2_ID, true).is_err());
    px::return_ready(cache, r2.id(), true).unwrap();

    // The host restarts on V8. A release with the same policy switches back.
    let mut peer = nx4_peer("base");
    peer["stateful_v2"] = json!(true);
    peer["carrot_nav_u8_v1"] = json!(true);
    peer[NX4_GRID8] = json!([Px421.id()]);
    peer[grid::R2_PLAN_KEY] = json!(grid::R2_PLAN_SHA);
    let mut client = usb(cache, peer.clone(), Value::Null, 0, true);
    assert!(matches!(client.connect(), Err(Error::Closed)));
    assert_eq!(
        packet(&client.transport.sent[1]).1["tuna_nx4_select_v1"],
        r2.id()
    );

    // A release with a newer policy key is unknown to the running client. It
    // must serve the saved base, never a different policy under the same id.
    px::LocalBoot::set_active(cache, Some(r2)).unwrap();
    peer.as_object_mut().unwrap().remove(NX4_GRID8);
    peer["tuna_nx4_grid8_future"] = json!([Px421.id()]);
    peer[grid::R2_PLAN_KEY] = json!("0".repeat(64));
    let mut client = v8_ls2(cache, peer, true);
    assert_eq!(
        client.connect().unwrap()["artifact_sha256"],
        jetson_pick::LS2_SHA
    );
    let status = client.status.lock().unwrap().clone();
    assert_eq!(status["orin_nx4_mode"], "base");
    assert_eq!(status["orin_grid8_ready"], json!([]));
    assert!(px::local_request(cache).unwrap() == request);
    assert_eq!(px::profile(cache).requested_id, Some(r2.id()));
    assert_eq!(px::profile(cache).current_id, None);
    for id in [r2.id(), jetson_pick::LS2_ID] {
        assert!(px::return_ready(cache, id, true).is_err());
    }
    assert_eq!(
        std::fs::read_to_string(cache.join("orin-model")).unwrap(),
        saved
    );
}

#[test]
fn retired_noo_falls_back_to_ls2_without_switch_or_r2_approval() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path();
    let saved = "ls2-nav-v2-a0:springbok-1-0:n16-kr-v8";
    std::fs::write(cache.join("orin-model"), saved).unwrap();
    selection::remember(cache, &jetson_pick::ls2_spec().unwrap()).unwrap();
    px::save_grid8(cache, NooV8.id(), true).unwrap();
    px::LocalBoot::set_active(cache, Some(NooV8)).unwrap();
    px::return_ready(cache, NooV8.id(), true).unwrap();
    let mut peer = nx4_peer("base");
    peer["stateful_v2"] = json!(true);
    peer["carrot_nav_u8_v1"] = json!(true);
    peer[NX4_GRID8] = json!([Px421.id()]);
    peer[grid::R2_PLAN_KEY] = json!(grid::R2_PLAN_SHA);
    let r2 = Grid8::NooV8R2;
    assert_eq!(grid8_inventory(&peer), Some(vec![Px421.id(), r2.id()]));
    for parked in [false, true, true] {
        let mut client = v8_ls2(cache, peer.clone(), parked);
        assert_eq!(
            client.connect().unwrap()["artifact_sha256"],
            jetson_pick::LS2_SHA
        );
        assert_eq!(
            packet(&client.transport.sent[1]).1["sha256"],
            jetson_pick::LS2_SHA
        );
        assert!(!client.app.as_ref().unwrap().orin_changed());
        assert_eq!(px::profile(cache).requested, !parked);
        assert_eq!(jetson_pick::read(cache).unwrap(), jetson_pick::LS2_ID);
        assert_eq!(
            std::fs::read_to_string(cache.join("orin-model")).unwrap(),
            saved
        );
    }
    px::return_ready(cache, jetson_pick::LS2_ID, false).unwrap();
    px::save_grid8(cache, r2.id(), true).unwrap();
    let mut client = usb(cache, peer, Value::Null, 0, true);
    assert!(matches!(client.connect(), Err(Error::Closed)));
    assert_eq!(
        packet(&client.transport.sent[1]).1["tuna_nx4_select_v1"],
        r2.id()
    );
}
