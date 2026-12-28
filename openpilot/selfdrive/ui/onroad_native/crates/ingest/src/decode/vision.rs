//! 외부 비전이 보내는 JSON 꾸러미. 필요한 값이 하나라도 어긋나면 꾸러미 전체를 버린다.

use model::Sides;
use serde_json::{Map, Value};

type Object = Map<String, Value>;

/// 차선을 마지막으로 언제 보았는지.
#[derive(Debug, Default)]
pub(crate) struct VisionResult {
    pub card: Option<VisionPacket>,
}

/// 배열은 왼쪽 · 오른쪽이다.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct VisionPacket {
    /// -1 모름 · 0 점선 · 1 실선
    pub lanes: [i32; 2],
    pub lane_valid: bool,
    pub lane_ns: u64,
    pub latency_ms: Option<f32>,
    pub spots: [bool; 2],
    pub spot_valid: bool,
    /// 쪽마다 따로 받은 시각. 0 이면 `spot_all_ns`를 쓴다
    pub spot_ns: [u64; 2],
    pub spot_all_ns: u64,
    /// 이번에 살핀 쪽
    pub side: Option<usize>,
}

impl VisionResult {
    pub fn read(&mut self, payload: &[u8]) {
        self.card = parse(payload, "xiaogeVision").and_then(|data| vision_packet(&data));
    }
}

fn vision_packet(data: &Object) -> Option<VisionPacket> {
    const SIDES: [&str; 2] = ["left", "right"];
    let (lane, spot) = (data.get("lane")?.as_object()?, data.get("blindspot")?.as_object()?);
    let kind = |name| lane.get(name)?.as_i64().filter(|kind| (-1..=1).contains(kind)).map(|kind| kind as i32);
    let all = spot.get("receivedMonoTimeNanos")?.as_u64()?;
    let each = match spot.get("receivedMonoTimeNanosBySide") {
        None => None,
        Some(value) => Some(value.as_object()?),
    };
    let at = |side| match each.and_then(|each| each.get(side)) {
        None => Some(all),
        Some(value) => value.as_u64(),
    };
    let side = spot.get("side").and_then(Value::as_str);
    Some(VisionPacket {
        lanes: [kind("leftLine")?, kind("rightLine")?],
        lane_valid: lane.get("valid")?.as_bool()?,
        lane_ns: lane.get("receivedMonoTimeNanos")?.as_u64()?,
        latency_ms: lane.get("latencyMs").and_then(Value::as_f64).filter(|ms| *ms >= 0.0).map(|ms| ms as f32),
        spots: [spot.get("left")?.as_bool()?, spot.get("right")?.as_bool()?],
        spot_valid: spot.get("valid")?.as_bool()?,
        spot_ns: [at("left")?, at("right")?],
        spot_all_ns: all,
        side: side.and_then(|side| SIDES.iter().position(|name| *name == side)),
    })
}

/// 옆 차를 차량 센서와 카메라 가운데 무엇이 잡았는지 나눠 적은 꾸러미.
#[derive(Debug, Default)]
pub(crate) struct BlindspotSources {
    pub packet: Option<BlindspotPacket>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BlindspotPacket {
    pub oem: Sides<bool>,
    pub vision: Sides<bool>,
    pub received_ns: u64,
}

impl BlindspotSources {
    pub fn read(&mut self, payload: &[u8]) {
        self.packet = parse(payload, "xiaogeBlindspotSources").and_then(|data| blindspot_packet(&data));
    }
}

fn blindspot_packet(data: &Object) -> Option<BlindspotPacket> {
    let both = |key| {
        let side = |name| data.get(name)?.as_object()?.get(key)?.as_bool();
        Some(Sides::new(side("left")?, side("right")?))
    };
    Some(BlindspotPacket {
        oem: both("oem")?,
        vision: both("vision")?,
        received_ns: data.get("receivedMonoTimeNanos")?.as_u64()?,
    })
}

/// TUNA `carrot-state/src/lane_marking.rs`. 내 차로 양쪽 차선의 색과 모양이다. 표시에만 쓴다.
#[derive(Debug, Default)]
pub(crate) struct LaneMarking {
    /// 차선 종류 번호와, 보낼 때 이미 지난 시간(ns)
    pub sides: [Option<(i32, u64)>; 2],
    /// VISION 카드가 쓰는 엄격한 값
    pub stamped: Option<StampedMarks>,
}

/// 카메라 장면과 정확히 짝지은 결과. `carrot-state/src/lane_marking.rs` `read_stamped_frame`
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct StampedMarks {
    pub published_ns: u64,
    pub camera_ns: u64,
    /// 점선인지와, 보낼 때 이미 지난 시간(ns)
    pub sides: [Option<(bool, u64)>; 2],
    /// 양쪽을 모른다고 분명히 적었다
    pub both_unknown: bool,
}

impl LaneMarking {
    pub fn read(&mut self, payload: &[u8]) {
        let data = (payload.len() <= 8192).then(|| parse(payload, "ccncLaneMarking")).flatten();
        self.sides = ["left", "right"].map(|side| {
            let entry = data.as_ref()?.get(side)?;
            let color = match entry["color"].as_str()? {
                "white" => 10,
                "yellow" => 20,
                "blue" => 30,
                _ => return None,
            };
            let solid = match entry["type"].as_str()? {
                "dashed" => 0,
                "solid" => 1,
                _ => return None,
            };
            Some((color + solid, entry["typeAgeNs"].as_u64()?.max(entry["colorAgeNs"].as_u64()?)))
        });
        self.stamped = data.as_ref().and_then(|data| stamped(data, self.sides));
    }
}

fn stamped(data: &Object, mut sides: [Option<(i32, u64)>; 2]) -> Option<StampedMarks> {
    const NAMES: [&str; 2] = ["left", "right"];
    let field = |name: &str| data.get(name).unwrap_or(&Value::Null);
    if field("mode") != "stripnet" || field("timing")["frameMatch"] != "exact" {
        return None;
    }
    let unknown = |side: &&str| {
        let entry = field(side);
        let null = |key: &str| entry.get(key).is_some_and(Value::is_null);
        entry["type"] == "unknown" && entry["color"] == "unknown" && null("typeAgeNs") && null("colorAgeNs")
    };
    for (side, name) in sides.iter_mut().zip(NAMES) {
        // 노란 선이라 차선 변경을 막은 쪽을 다른 색으로 읽었으면 믿지 않는다.
        let blocked = field("alcBlock")[name] == "yellow";
        *side = side.filter(|(kind, _)| !blocked || kind / 10 == 2);
    }
    Some(StampedMarks {
        published_ns: field("publishMonoTimeNanos").as_u64()?,
        camera_ns: field("cameraMonoTimeNanos").as_u64()?,
        sides: sides.map(|side| side.map(|(kind, age)| (kind % 10 == 0, age))),
        both_unknown: NAMES.iter().all(unknown),
    })
}

fn parse(payload: &[u8], kind: &str) -> Option<Object> {
    let Value::Object(data) = serde_json::from_slice(payload).ok()? else { return None };
    let ours = data.get("type")?.as_str()? == kind && data.get("version").is_some_and(|v| v.as_f64() == Some(1.0) || *v == true);
    ours.then_some(data)
}
