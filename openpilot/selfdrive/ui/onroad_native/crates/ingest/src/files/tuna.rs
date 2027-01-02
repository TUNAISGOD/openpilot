//! TUNA 의 젯슨 · NOO 상태 파일. 이름 · 경고 · 온도를 정하는 규칙은 `ui-application` 의
//! `onroad/hud/jetson.rs`, NOO 배지는 `mapsd/src/noo.rs` 와 같다. 읽기만 한다.

use std::fs::{self, File};
use std::io::Read;
use std::path::Path;
use std::time::SystemTime;

use serde_json::Value;

use super::text;
use crate::inputs::{JetsonLink, LinkFile, NooMap};

const PX_SHA: &str = "74830595ed4276e9b897b3a38bb214f93fa58e684e1d1ccd3ee47241813e8be9";
const R2_SHA: &str = "0e42a00ec008efcce119cbafecf3f4924102316671b2625ca919a4bf8f5ba030";
const LS2_SHA: &str = "27760d1f4b506c4003d8e9a3b802b5c7eb755762c723b09056dbf0f9ad4cc9f7";
const SPRINGBOK_SHA: &str = "833d8f965c5db6dcfdf4ef6a5ac29e1470283b3e10bb6c0fd9094c3cca5b6432";
const T6W5_SHA: &str = "2cfe2d7873b56a2b7b53b594a9d14fe51afffccdedf6a63dc566c6a25c7f219a";
const KR_V8_SHA: &str = "82c9330e32bee3909aff9bd34461c51c2b2b4f5434ec06721b2b3b6332a4392e";
const N16_SHA: &str = "01effc679eb46d6036ce0302673a87fe2dcfcc95a679daeeb929679e53c3647a";
const CINQUE_V2_SHA: &str = "09d080f36965bb2a0790500452bd328aa03c484d0222aa79d1ad9f021a522aec";
const CINQUE_V3_SHA: &str = "404a18cfd86d29637d20c697dfde245bb47c666ae016730ab674c65f4d1e1aa4";
const PX_ID: &str = "parallax421";
const NOO_ID: &str = "springbock_noo_v8";
const R2_ID: &str = "springbock_noo_v8_r2";
const LINK_WARNING_SECS: f64 = 2.0;
const HEALTH_MAX_AGE: f64 = 5.0;

/// 3초 안에 쓰였다. 읽는 사이에 새로 쓰인 것은 조금 앞날일 수 있다.
fn fresh(value: &Value, now: f64) -> bool {
    value["updated"].as_f64().is_some_and(|updated| (-1.0..3.0).contains(&(now - updated)))
}

/// `plain`은 이름표가 막힘 없는 jetSON 인가. 오류 · 과열 · 자료 없음이면 이름표를 그대로 둔다.
pub(super) fn jetson(link: &Value, model: &Value, plain: bool, now: f64) -> LinkFile {
    let sha = text(link, "sha256");
    let known = sha.len() == 64 && sha.bytes().all(|c| c.is_ascii_hexdigit());
    if !plain || !fresh(link, now) || text(link, "state") != "ready" || !known {
        return LinkFile::Absent;
    }
    let model = if fresh(model, now) { model } else { &Value::Null };
    let grid8 = matches!(sha, PX_SHA | R2_SHA);
    let own = text(model, "sha256") == sha;
    LinkFile::Ready(JetsonLink {
        name: if grid8 { String::new() } else { name(sha) },
        grid8: grid8.then(|| [grid8_name(link, model, PX_ID), grid8_name(link, model, NOO_ID)]),
        generation: if own { text(model, "generation").to_owned() } else { String::new() },
        temp_c: temperature(link, now).map(|temp| temp as f32),
        warning: warning(link, model, own, now).unwrap_or_default(),
    })
}

fn name(sha: &str) -> String {
    match sha {
        LS2_SHA => "LS2N A0".into(),
        SPRINGBOK_SHA => "Springbok".into(),
        T6W5_SHA => "JetSON T6w5".into(),
        KR_V8_SHA => "jetSON N16 v8".into(),
        N16_SHA => "jetSON N16 Nav".into(),
        CINQUE_V2_SHA => "jetSON Cinque v2".into(),
        CINQUE_V3_SHA => "jetSON Native Cinque v3".into(),
        _ => format!("jetSON App model {}", &sha[..12]),
    }
}

/// 가중치가 같은 모델이 둘이라 연결할 때 확인한 프로필이 모두 맞아야 이름을 붙인다.
fn grid8_name(link: &Value, model: &Value, policy: &str) -> Option<&'static str> {
    let r2 = text(link, "sha256") == R2_SHA;
    let id = if r2 && policy == NOO_ID { R2_ID } else { policy };
    let verified = model["active"] == true
        && model["validated"] == true
        && model["grid8_profile"] == id
        && link["grid8_profile"] == id
        && text(model, "sha256") == if r2 { R2_SHA } else { PX_SHA }
        && link["transport"] == "usb"
        && link["peer"]["carrot_host"] == "jetson"
        && link["orin_nx4_mode"] == id
        && link["orin_hello_error"] != true;
    match id {
        PX_ID if verified && !r2 => Some("PX 4.2.14"),
        NOO_ID if verified && !r2 => Some("SB NOO v8"),
        R2_ID if verified && r2 => Some("SB NOO r2"),
        _ => None,
    }
}

fn warning(link: &Value, model: &Value, own: bool, now: f64) -> Option<String> {
    let generation = text(link, "generation");
    if !own || generation.is_empty() || model["generation"] != generation {
        return None;
    }
    let warning = &model["link_warning"];
    if !(-0.1..LINK_WARNING_SECS).contains(&(now - warning["observed_at"].as_f64()?)) {
        return None;
    }
    let label = match text(warning, "kind") {
        "delay" => "Link delay",
        "unstable" => "Link unstable",
        _ => return None,
    };
    Some(match warning["execution_ms"].as_f64().filter(|ms| *ms > 50.0) {
        Some(ms) if format!("{ms:.1}") == "50.0" => format!("{label} · >50 ms"),
        Some(ms) => format!("{label} · {ms:.1} ms"),
        None => label.to_owned(),
    })
}

fn temperature(link: &Value, now: f64) -> Option<f64> {
    let health = &link["telemetry"]["carrot_health"];
    let age = match health.get("age_s") {
        Some(age) => age.as_f64().filter(|age| *age <= HEALTH_MAX_AGE)?,
        None => 0.0,
    };
    // 링크는 새 보고 사이에 옛 값을 다시 적기도 한다.
    if let Some(updated) = link.get("telemetry_updated") {
        if age + (now - updated.as_f64()?).max(0.0) > HEALTH_MAX_AGE {
            return None;
        }
    }
    health["temp_c"].as_f64()
}

/// 지도를 받아 쓰는 모델인가. `jetlink/src/status.rs` `noo_model_active`
pub(super) fn uses_map(model: &Value, now: f64) -> bool {
    let profile = text(model, "grid8_profile");
    fresh(model, now)
        && model["active"] == true
        && match text(model, "sha256") {
            SPRINGBOK_SHA => false,
            PX_SHA => profile == NOO_ID,
            R2_SHA => profile == R2_ID,
            _ => true,
        }
}

/// 느린 그리기 한 번에 배지가 깜빡이지 않게 한다(초).
const HOLD: f64 = 2.0;
const TOUCHED: f64 = 2.0;
const MAP_BYTES: u64 = 4 + 8 + 8 + 1 + 256 * 256;
const MAP_MAX_AGE_NS: u64 = 500_000_000;

#[derive(Debug, Default)]
pub(super) struct NooWatch {
    mapped: Option<f64>,
}

impl NooWatch {
    pub fn read(&mut self, memory: &Path, external: bool, now: f64) -> Option<NooMap> {
        if !external || !touched(&memory.join("carrot-nav-map-demand")) {
            self.mapped = None;
            return None;
        }
        let ns = (now * 1e9).round() as u64;
        let header = map(&memory.join("carrot-nav-map"), ns);
        match header {
            Some((_, 0)) => self.mapped = None,
            Some(_) => self.mapped = Some(now),
            None => {}
        }
        if let Some(state) = evidence(memory, ns, header) {
            return Some(state);
        }
        if self.mapped.is_some_and(|at| now - at < HOLD) {
            return Some(NooMap::Live);
        }
        let status = memory.join("carrot_nav_status.json");
        let reason = touched(&status).then(|| fs::read(&status).ok()).flatten();
        let reason = reason.and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
        let waits = reason.is_some_and(|value| matches!(text(&value, "reason"), "route" | "idle"));
        Some(if waits { NooMap::Unrouted } else { NooMap::Missing })
    }
}

/// 벽시계로 2초 안에 고쳐졌다.
fn touched(path: &Path) -> bool {
    let changed = fs::metadata(path).and_then(|found| found.modified()).ok();
    let age = changed.and_then(|at| SystemTime::now().duration_since(at).ok());
    age.is_some_and(|age| age.as_secs_f64() < TOUCHED)
}

/// mapsd 가 현재 안내와 키를 대조한 결과. 만료와 철회는 렌더 유지와 무관하다.
fn evidence(memory: &Path, now: u64, header: Option<(bool, u64)>) -> Option<NooMap> {
    let bytes = fs::read(memory.join("tuna-noo-input.json")).ok()?;
    let data: Value = serde_json::from_slice(&bytes).ok()?;
    let at = data["frame_ns"].as_u64()?;
    let end = data["until_ns"].as_u64()?;
    if at == 0 || now < at || now >= end || end.checked_sub(at)? > 150_000_000 {
        return None;
    }
    let (stock, render_end) = header.unwrap_or_default();
    let until = end.min(render_end);
    if !data["used"].as_bool()? {
        return (stock && now < until).then_some(NooMap::Stock { until });
    }
    let connection = data["connection"].as_u64()?;
    if !stock && now < until && connection != 0 && data["current"] == true {
        let model: Value =
            serde_json::from_slice(&fs::read(memory.join("carrot-jetlink-model.json")).ok()?).ok()?;
        if model["validated"] == true
            && model["active"] == true
            && fresh(&model, now as f64 / 1e9)
            && !text(&data, "generation").is_empty()
            && data["generation"] == model["generation"]
        {
            return Some(NooMap::Model { connection, until });
        }
    }
    Some(NooMap::Released)
}

/// 순정 여부와 렌더 만료 시각. 명시적 철회는 시각 0.
fn map(path: &Path, now_ns: u64) -> Option<(bool, u64)> {
    let mut file = File::open(path).ok()?;
    let mut head = [0; 21];
    let whole = file.metadata().ok()?.len() == MAP_BYTES;
    if !whole || file.read_exact(&mut head).is_err() || &head[..4] != b"NMAP" {
        return None;
    }
    let number = |at: usize| u64::from_le_bytes(core::array::from_fn(|i| head[at + i]));
    let (route, rendered, valid) = (number(4), number(12), head[20] == 1);
    let live = rendered != 0 && now_ns.checked_sub(rendered).is_some_and(|age| age < MAP_MAX_AGE_NS);
    match valid {
        true if live => Some((route == 0, rendered.checked_add(MAP_MAX_AGE_NS)?)),
        false if rendered == 0 && route == 0 => Some((false, 0)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::Folder;
    use super::*;
    use serde_json::json;

    fn r2() -> (Value, Value) {
        let link = json!({"updated": 100.0, "state": "ready", "sha256": R2_SHA, "generation": "g",
            "transport": "usb", "peer": {"carrot_host": "jetson"}, "grid8_profile": R2_ID,
            "orin_nx4_mode": R2_ID, "telemetry_updated": 100.0,
            "telemetry": {"carrot_health": {"temp_c": 52.4, "age_s": 0.5}}});
        let model = json!({"updated": 100.0, "active": true, "validated": true, "sha256": R2_SHA,
            "generation": "g", "grid8_profile": R2_ID});
        (link, model)
    }

    fn ready(link: &Value, model: &Value, now: f64) -> JetsonLink {
        match jetson(link, model, true, now) {
            LinkFile::Ready(link) => link,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_shared_weight_needs_every_proof_of_its_policy() {
        let (link, model) = r2();
        assert_eq!(ready(&link, &model, 100.1).grid8, Some([None, Some("SB NOO r2")]));
        for (key, value) in [("active", json!(false)), ("validated", json!(false)), ("grid8_profile", json!(PX_ID))] {
            let mut model = model.clone();
            model[key] = value;
            assert_eq!(ready(&link, &model, 100.1).grid8, Some([None, None]), "{key}");
        }
        for (key, value) in [("transport", json!("tcp")), ("orin_nx4_mode", json!(NOO_ID)), ("orin_hello_error", json!(true))] {
            let mut link = link.clone();
            link[key] = value;
            assert_eq!(ready(&link, &model, 100.1).grid8, Some([None, None]), "{key}");
        }
        assert_eq!(jetson(&link, &model, true, 103.1), LinkFile::Absent);
        assert_eq!(jetson(&link, &model, false, 100.1), LinkFile::Absent);
    }

    #[test]
    fn a_warning_lasts_two_seconds_and_keeps_its_own_delay() {
        let (link, mut model) = r2();
        model["link_warning"] = json!({"kind": "delay", "observed_at": 100.0, "execution_ms": 59.407});
        assert_eq!(ready(&link, &model, 101.9).warning, "Link delay · 59.4 ms");
        assert_eq!(ready(&link, &model, 102.0).warning, "");
        model["link_warning"]["execution_ms"] = json!(50.001);
        assert_eq!(ready(&link, &model, 100.0).warning, "Link delay · >50 ms");
        model["generation"] = json!("old");
        assert_eq!(ready(&link, &model, 100.0).warning, "");
    }

    #[test]
    fn an_old_temperature_is_unknown() {
        let (mut link, model) = r2();
        assert_eq!(ready(&link, &model, 100.1).temp_c, Some(52.4));
        link["telemetry_updated"] = json!(95.0);
        assert_eq!(ready(&link, &model, 100.1).temp_c, None);
    }

    #[test]
    fn evidence_cannot_outlive_the_model_render_or_generation() {
        let folder = Folder::new("noo-expiry");
        let now = 100_000_000_000;
        let mut sample = json!({"frame_ns":now, "until_ns":now+150_000_000,
                              "used":true, "current":true, "connection":3, "generation":"g"});
        folder.write("tuna-noo-input.json", sample.to_string());
        folder.write("carrot-jetlink-model.json", r2().1.to_string());
        let render = Some((false, now + 80_000_000));
        assert_eq!(
            evidence(&folder.0, now, render),
            Some(NooMap::Model { connection: 3, until: now + 80_000_000 })
        );
        assert_eq!(evidence(&folder.0, now + 80_000_000, render), Some(NooMap::Released));
        assert_eq!(evidence(&folder.0, now + 150_000_000, render), None);
        assert_eq!(evidence(&folder.0, now, Some((false, 0))), Some(NooMap::Released));
        assert_eq!(evidence(&folder.0, now, Some((true, now + 1))), Some(NooMap::Released));
        sample["generation"] = json!("next");
        folder.write("tuna-noo-input.json", sample.to_string());
        assert_eq!(evidence(&folder.0, now, render), Some(NooMap::Released));
        sample["used"] = json!(false);
        folder.write("tuna-noo-input.json", sample.to_string());
        assert_eq!(evidence(&folder.0, now, Some((true, now + 1))), Some(NooMap::Stock { until: now + 1 }));
        assert_eq!(evidence(&folder.0, now, render), None);
    }

    #[test]
    fn the_noo_badge_survives_a_short_gap_but_not_a_withdrawal() {
        let folder = Folder::new("noo");
        let write = |route: u64, rendered: u64, valid: bool| {
            let mut bytes = b"NMAP".to_vec();
            bytes.extend(route.to_le_bytes());
            bytes.extend(rendered.to_le_bytes());
            bytes.push(u8::from(valid));
            bytes.resize(MAP_BYTES as usize, 0);
            folder.write("carrot-nav-map", bytes);
        };
        let mut noo = NooWatch::default();
        assert_eq!(noo.read(&folder.0, true, 10.0), None, "모델이 지도를 찾지 않는다");
        folder.write("carrot-nav-map-demand", "");
        folder.write("carrot_nav_status.json", r#"{"reason":"route"}"#);
        write(5, 9_900_000_000, true);
        assert_eq!(noo.read(&folder.0, true, 10.0), Some(NooMap::Live));
        assert_eq!(noo.read(&folder.0, true, 11.9), Some(NooMap::Live));
        write(0, 0, false);
        assert_eq!(noo.read(&folder.0, true, 11.95), Some(NooMap::Unrouted));
        folder.write("carrot_nav_status.json", r#"{"reason":"tiles"}"#);
        assert_eq!(noo.read(&folder.0, true, 12.0), Some(NooMap::Missing));
        assert_eq!(noo.read(&folder.0, false, 12.0), None);
    }
}
