//! Read-only observations. Never infer delivery from a selected model or the HUD hold.
use openpilot_jetlink::status;
use openpilot_mapsd::{output, preview};
use serde_json::{json, Value};
use std::path::Path;

fn recent(stamp: &Value, now: u64) -> bool {
    stamp
        .as_u64()
        .filter(|v| *v > 0)
        .and_then(|v| now.checked_sub(v))
        .is_some_and(|age| age < 2_000_000_000)
}

fn describe(link: &Value, observation: &Value, now: u64, demanded: bool, live: bool) -> Value {
    if link["state"] != "ready" || !recent(&link["noo_sample_ns"], now) {
        return Value::Null;
    }
    let delivery = link["noo_delivery"].as_str();
    if !matches!(
        delivery,
        Some("sent" | "blank" | "cached" | "route_wait" | "unsupported")
    ) {
        return Value::Null;
    }
    // The host and library are sampled separately. Grid8 variants share a
    // SHA, so the browser needs the live profile as well to detect a switch.
    let mut result = json!({
        "delivery":delivery,"sha256":link["sha256"],"grid8_profile":link["grid8_profile"]
    });
    if delivery != Some("unsupported") {
        result["demand"] = demanded.into();
        result["live"] = live.into();
        if recent(&observation["mono_ns"], now) {
            result["reason"] = observation["reason"].clone();
            result["source"] = observation["source"].clone();
            for key in [
                "stage",
                "end",
                "traveled_m",
                "required_m",
                "remaining_m",
                "distance_delta_m",
                "after_turn_m",
                "choices",
                "angle1_deg",
                "angle2_deg",
                "short_angle1_deg",
                "short_angle2_deg",
                "short_matched",
                "short_aligned",
                "low_speed",
                "candidate_expired",
            ] {
                if let Some(value) = observation.get(key) {
                    result[key] = value.clone();
                }
            }
        }
    }
    result
}

pub(super) fn snapshot(link: &Value) -> Value {
    let observation = status::read_json(Path::new("/dev/shm/tuna-stock-match.json"));
    let now = openpilot_jetlink::now_ns();
    let mut result = describe(
        link,
        &observation,
        now,
        preview::fresh(Path::new(output::DEMAND_PATH)),
        output::live(Path::new(output::PATH), now),
    );
    if result["demand"] == true {
        use openpilot_mapsd::noo;
        let (badge, ttl) = noo::badge(now as f64 / 1e9, noo::State::Waiting, None);
        result["noo_input"] = json!({"state":badge, "ttl_ms":ttl});
    }
    result
}

#[test]
fn delivery_and_match_expire_independently() {
    let mut link = json!({"state":"ready","noo_sample_ns":2_000_000_000u64,"noo_delivery":"blank"});
    let obs = json!({"mono_ns":1_000_000_000u64,"reason":"stock_wait_turn","source":"stock"});
    let read = |l: &Value, t| describe(l, &obs, t, true, true);
    assert_eq!(read(&link, 2_000_000_000)["reason"], "stock_wait_turn");
    assert_eq!(read(&link, 2_000_000_000)["source"], "stock");
    assert_eq!(read(&link, 3_000_000_000)["delivery"], "blank");
    assert!(read(&link, 3_000_000_000)["reason"].is_null());
    assert!(read(&link, 3_000_000_000)["source"].is_null());
    assert!(read(&link, 4_000_000_000).is_null());
    assert!(read(&link, 1_999_999_999).is_null());
    link["state"] = "loading".into();
    assert!(read(&link, 2_000_000_000).is_null());
}
