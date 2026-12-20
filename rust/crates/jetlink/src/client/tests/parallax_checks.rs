use super::*;
use crate::{
    jetson_pick::{self, PARALLAX_SHA},
    parallax as px, selection,
};
use std::{path::Path, sync::Arc};

fn previous_boot(cache: &Path) {
    std::fs::write(
        cache.join(jetson_pick::PARALLAX_ID),
        br#"{"boot":"previous","current":false,"requested":true}"#,
    )
    .unwrap();
}

fn hello() -> Value {
    json!({
        "protocol":2,"backend":"trt","device":"Orin-sm87","carrot_host":"jetson",
        "carrot_source_commit":px::SOURCE,"stateful_v2":true,"loaded":PARALLAX_SHA,
        "cached_models":[PARALLAX_SHA], (px::CAPABILITY):px::SPEC_SHA,
    })
}

fn usb(cache: &Path, hello: Value, spec: Value, count: usize, parked: bool) -> Client<AppWire> {
    let mut replies = VecDeque::from([
        json_reply(2, 1, hello),
        json_reply(
            4,
            2,
            json!({"state":"ready", "sha256":PARALLAX_SHA, "spec":spec}),
        ),
    ]);
    for frame in 0..10 {
        replies.push_back(reply(3 + frame, frame, 0, &vec![0.; count]));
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
fn parallax_requires_exact_policy_handshake_and_parked_first_warmup() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path();
    previous_boot(cache);
    let spec = serde_json::to_value(px::spec().unwrap()).unwrap();
    for (key, changed) in [
        ("stateful_v2", json!(false)),
        ("device", json!("other")),
        ("backend", json!("ort")),
        (px::CAPABILITY, Value::Null),
        (px::CAPABILITY, json!("old")),
        ("carrot_source_commit", json!("d91ead93")),
        ("cached_models", json!([])),
        ("severity", json!("error")),
        ("engine_state", json!("failed")),
    ] {
        let mut peer = hello();
        peer[key] = changed;
        let mut client = usb(cache, peer, spec.clone(), px::REPLY, true);
        assert!(client.connect().is_err(), "{key}");
        assert_eq!(client.transport.sent.len(), 1, "{key}");
    }
    assert!(usb(cache, hello(), spec.clone(), px::REPLY, false)
        .connect()
        .is_err());
    let mut wrong = spec.clone();
    wrong["output_shapes"]["outputs"][1] = json!(18452);
    assert!(usb(cache, hello(), wrong, px::REPLY, true)
        .connect()
        .is_err());
    for count in [px::PREFIX, 22_040] {
        assert!(usb(cache, hello(), spec.clone(), count, true)
            .connect()
            .is_err());
    }
    assert!(selection::approved(cache).unwrap().is_none());

    for parked in [true, false] {
        let mut client = usb(cache, hello(), spec.clone(), px::REPLY, parked);
        assert_eq!(client.connect().unwrap()["artifact_sha256"], PARALLAX_SHA);
        let sent = &client.transport.sent;
        let size = wire::word(&sent[0], 16) as usize;
        let greeting: Value = serde_json::from_slice(&sent[0][32..32 + size]).unwrap();
        assert_eq!(greeting["client"][px::CAPABILITY], px::SPEC_SHA);
        assert!(greeting["client"]["pick"].is_null());
        let session = client.session_contract();
        assert_eq!(session.packed_count(), 8487);
        assert_eq!(session.spec.output_count().unwrap(), 22040);
        assert_eq!(session.spec.reply_count().unwrap(), 2070);
        let count = 8 + contract::WARPED_BYTES + session.packed_count() * 4;
        assert_eq!(wire::word(&sent[2], 16) as usize, count);
        assert_eq!(wire::word(&sent[2], 36) & NAV_MAP_FLAG, 0);
        assert!(sent[2][40..32 + count].iter().all(|v| *v == 0));
    }
    let mut moved = hello();
    moved["loaded"] = json!(jetson_pick::LS2_SHA);
    assert!(usb(cache, moved, spec, px::REPLY, false).connect().is_err());
}

#[test]
fn parallax_inventory_protects_existing_engines_before_install() {
    let mut peer = hello();
    peer["carrot_source_commit"] = json!("old");
    peer["cached_models"] = json!([jetson_pick::LS2_SHA]);
    let mut link = json!({"state":"ready","transport":"usb"});
    let check = |link: &mut Value, peer: &Value| {
        parallax_inventory(link, peer);
        jetson_pick::parallax_blocked_reason(link, true)
    };
    assert_eq!(check(&mut link, &peer), Some("parallax_host_required"));
    peer["carrot_boot_update_installed"] = json!(true);
    assert_eq!(check(&mut link, &peer), None);
    peer["cached_artifact_count"] = json!(6);
    assert_eq!(check(&mut link, &peer), Some("orin_cache_full"));
    peer["cached_models"] = json!([jetson_pick::LS2_SHA, PARALLAX_SHA]);
    assert_eq!(check(&mut link, &peer), None);
    peer["cached_models"] = json!(vec![jetson_pick::LS2_SHA; 6]);
    peer.as_object_mut()
        .unwrap()
        .remove("cached_artifact_count");
    assert_eq!(check(&mut link, &peer), Some("orin_cache_full"));
    peer["cached_models"] = Value::Null;
    assert_eq!(check(&mut link, &peer), Some("parallax_host_required"));
    let mut installed = hello();
    installed.as_object_mut().unwrap().remove(px::CAPABILITY);
    assert_eq!(check(&mut link, &installed), None);
    link["transport"] = json!("tcp");
    assert_eq!(check(&mut link, &hello()), Some("parallax_host_required"));
}

#[test]
fn pinned_legacy_orin_can_upgrade_but_cannot_run_parallax() {
    let dir = tempfile::tempdir().unwrap();
    let mut link = json!({"state":"ready","transport":"usb"});
    let mut peer = json!({
        "protocol":2, "backend":"trt", "device":"Orin-sm87", "carrot_host":"jetson",
        "carrot_source_commit":"84087a5b78118acc40234bfd8ef64235421f1aab",
        "carrot_boot_update_installed":true, "cached_models":[jetson_pick::LS2_SHA],
    });
    parallax_inventory(&mut link, &peer);
    assert_eq!(jetson_pick::parallax_blocked_reason(&link, true), None);
    assert!(jetson_pick::parallax_pick(dir.path(), &peer, true, false).is_err());
    for (key, value) in [
        ("carrot_boot_update_installed", json!(false)),
        ("carrot_boot_update_v1", json!(true)),
        ("carrot_source_commit", json!("unknown")),
        ("stateful_v2", json!(false)),
        ("device", json!("desktop")),
        ("backend", json!("ort")),
        ("protocol", json!(3)),
    ] {
        let mut invalid = peer.clone();
        invalid[key] = value;
        parallax_inventory(&mut link, &invalid);
        assert_eq!(
            jetson_pick::parallax_blocked_reason(&link, true),
            Some("parallax_host_required"),
            "{key}"
        );
    }
    peer["cached_models"] = json!(vec![jetson_pick::LS2_SHA; 6]);
    parallax_inventory(&mut link, &peer);
    assert_eq!(
        jetson_pick::parallax_blocked_reason(&link, true),
        Some("orin_cache_full")
    );
}

#[test]
fn parallax_boot_update_sends_the_selected_signed_release_and_requires_new_hello() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path();
    px::save(cache, true, true).unwrap();
    for (active, sha) in [
        (false, "84087a5b78118acc40234bfd8ef64235421f1aab"),
        (true, px::SOURCE),
    ] {
        if active {
            previous_boot(cache);
        }
        let gate = json!({"protocol":2,"carrot_host":"jetson","carrot_boot_update_v1":true});
        {
            let mut switching = gate.clone();
            if !active {
                switching["usb_source_commit"] = json!(px::SOURCE);
            }
            let mut moving = usb(cache, switching, Value::Null, 0, false);
            assert!(matches!(
                moving.connect(),
                Err(Error::Contract("orin_park_required"))
            ));
            assert_eq!(moving.transport.sent.len(), 1);
        }
        let mut client = usb(cache, gate, Value::Null, 0, true);
        client.transport.replies[1] = json_reply(13, 3, json!({"carrot_update":{"state":"ready"}}));
        assert!(matches!(client.connect(), Err(Error::Closed)));
        let sent = &client.transport.sent;
        let header =
            Header::decode_version(sent[1][..32].try_into().unwrap(), wire::Version::V2).unwrap();
        assert_eq!(header.kind, 0x4003);
        let release: Value =
            serde_json::from_slice(&sent[1][32..32 + header.length as usize]).unwrap();
        assert_eq!(release["source_commit"], sha);
        assert_eq!(release["model"]["sha256"] == PARALLAX_SHA, active);
        assert!(release["signature"].is_string());
        assert_eq!(sent.len(), 3);
    }
}

#[test]
fn parallax_compact_response_crosses_real_owner_proxy_socket() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path();
    previous_boot(cache);
    let spec = px::spec().unwrap();
    let mut client = usb(
        cache,
        hello(),
        serde_json::to_value(&spec).unwrap(),
        px::REPLY,
        true,
    );
    let mut output = vec![0.; px::REPLY];
    output[px::PREFIX..].copy_from_slice(&[2., -0.5, 0.001, 0.]);
    client
        .transport
        .replies
        .push_back(reply(13, 21, 0, &output));
    let path = cache.join("owner.sock");
    let mut server = crate::owner::Server::spawn(client, &path).unwrap();
    let until = std::time::Instant::now() + Duration::from_secs(3);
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
    let warped = vec![0; contract::WARPED_BYTES];
    let mut packed = proxy.session.resting_packed().unwrap();
    packed[8] = 1.;
    packed[12] = 2.;
    packed[17] = 21.;
    packed[21] = 5000.;
    let deadline = Deadline::after(Duration::from_millis(140)).unwrap();
    assert_eq!(
        proxy.infer(21, &warped, &packed, deadline, true).unwrap(),
        output
    );
    proxy.close();
    server.stop(Duration::from_secs(2)).unwrap();
}

fn nx4_peer(mode: &str) -> Value {
    let mut peer = hello();
    peer[NX4_LINK] = json!(mode);
    peer["carrot_aux_v1"] = json!(true);
    peer["carrot_aux_v2"] = json!(true);
    peer["carrot_boot_update_installed"] = json!(true);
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
    std::fs::write(
        cache.join(jetson_pick::PARALLAX_ID),
        br#"{"boot":"prior","current":false,"requested":true,"local":true}"#,
    )
    .unwrap();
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
            px::release(cache),
            include_bytes!("../../../data/host_release.json")
        );
    }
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
        assert_eq!(select["tuna_nx4_select_v1"], "parallax");
        assert!(!px::profile(cache).current);
    }
    let mut client = v8_ls2(cache, peer.clone(), true);
    assert_eq!(
        client.connect().unwrap()["artifact_sha256"],
        jetson_pick::LS2_SHA
    );
    assert!(!client.app.as_ref().unwrap().orin_changed());
    assert!(!px::profile(cache).current);
    assert_eq!(jetson_pick::read(cache).unwrap(), jetson_pick::LS2_ID);
    px::save_local(cache, true).unwrap();
    assert!(client.app.as_ref().unwrap().orin_changed());
    let mut retry = v8_ls2(cache, peer, true);
    assert!(matches!(retry.connect(), Err(Error::Closed)));
    assert_eq!(
        packet(&retry.transport.sent[1]).1["tuna_nx4_select_v1"],
        "parallax"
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
    assert!(px::save_local(cache, false).is_err());
    px::save_local(cache, true).unwrap();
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
        "parallax"
    );
    let spec = serde_json::to_value(px::spec().unwrap()).unwrap();
    let mut px_client = usb(cache, nx4_peer("parallax"), spec, px::REPLY, true);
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
    let mut restore = usb(cache, nx4_peer("parallax"), Value::Null, 0, true);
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
        px::save_local(&cache, true).unwrap();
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
    let mut peer = nx4_peer("parallax");
    peer["severity"] = json!("error");
    assert!(usb(cache, peer.clone(), spec.clone(), px::REPLY, false)
        .connect()
        .is_err());
    for parked in [true, false] {
        let mut client = usb(cache, peer.clone(), spec.clone(), px::REPLY, parked);
        assert_eq!(client.connect().unwrap()["artifact_sha256"], PARALLAX_SHA);
        assert!(px::profile(cache).current);
        assert_eq!(jetson_pick::read(cache).unwrap(), jetson_pick::PARALLAX_ID);
        assert_eq!(client.status.lock().unwrap()["orin_hello_error"], true);
    }
    for (key, value) in [
        ("engine_state", json!("failed")),
        ("loaded", Value::Null),
        ("cached_models", json!([])),
    ] {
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
        let mut client = usb(cache, nx4_peer("parallax"), Value::Null, 0, true);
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
    assert_eq!(jetson_pick::parallax_blocked_reason(&link, true), None);
    let mut disabled = base.clone();
    disabled.as_object_mut().unwrap().remove(NX4_LINK);
    disabled["cached_models"] = json!([jetson_pick::LS2_SHA]);
    disabled["carrot_aux_v1"] = json!(false);
    disabled["carrot_aux_v2"] = json!(false);
    parallax_inventory(&mut link, &disabled);
    assert_eq!(link["orin_parallax_ready"], false);
    assert_eq!(
        jetson_pick::parallax_blocked_reason(&link, true),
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
            jetson_pick::parallax_blocked_reason(&link, true),
            Some("nx4_link_required")
        );
    }
}

#[test]
fn nx4_cancel_clears_active_px_even_when_base_omits_selector() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path();
    local_choice(cache);
    px::LocalBoot::set_active(cache, true).unwrap();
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
    // A subsequent official pick remains a next-boot preference.
    px::save(cache, true, true).unwrap();
    let profile = px::boot_profile(cache);
    assert!(profile.requested && !profile.current && !profile.local);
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
    for (from, to) in [("base", "parallax"), ("parallax", "base")] {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path();
        if from == "base" {
            local_choice(cache);
        }
        for parked in [false, true] {
            let mut client = usb(cache, nx4_peer(from), Value::Null, 0, parked);
            assert!(client.connect().is_err());
            let sent = &client.transport.sent;
            assert_eq!(sent.len(), if parked || from == "parallax" { 2 } else { 1 });
            let read = |i: usize| packet(&sent[i]).1;
            assert!(read(0).get("tuna_nx4_select_v1").is_none());
            assert_eq!(read(0)["client"][px::CAPABILITY], px::SPEC_SHA);
            if parked {
                assert_eq!(read(1)["tuna_nx4_select_v1"], to);
                assert_eq!(read(1)["tuna_nx4_parked"], true);
            } else if from == "parallax" {
                assert_eq!(packet(&sent[1]).0, 12);
            }
        }
    }
}
#[test]
fn nx4_local_never_uses_official_px_or_a_host_without_ccnc() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path();
    local_choice(cache);
    let release: Value = serde_json::from_slice(px::release(cache)).unwrap();
    assert_eq!(release["source_commit"], NX4_BASE);
    let spec = serde_json::to_value(px::spec().unwrap()).unwrap();
    for key in [NX4_LINK, "carrot_aux_v1", "carrot_aux_v2", px::CAPABILITY] {
        let mut peer = nx4_peer("parallax");
        peer.as_object_mut().unwrap().remove(key);
        let mut client = usb(cache, peer, spec.clone(), px::REPLY, true);
        assert!(client.connect().is_err());
        assert_eq!(client.transport.sent.len(), 1);
    }
    let mut client = usb(cache, nx4_peer("parallax"), spec, px::REPLY, true);
    assert_eq!(client.connect().unwrap()["artifact_sha256"], PARALLAX_SHA);
    px::save(cache, false, true).unwrap();
    assert!(px::profile(cache).local);
    assert_eq!(
        px::release(cache),
        include_bytes!("../../../data/host_release.json")
    );
}
