pub mod blindspot;
mod encoding;
use num_traits::ToPrimitive;
use openpilot_carrot_state::lane_marking::{self, Marking, StampedFrame, MAX_AGE_NS};
use openpilot_logmessaged::{JsonValue, JsonView};
use serde::Serialize;

pub const LANE_TIMEOUT_NS: i128 = 4_000_000_000;
pub const BLINDSPOT_TIMEOUT_NS: i128 = 1_500_000_000;
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("vision packet encoding")]
    Encoding,
    #[error(transparent)]
    Json(#[from] openpilot_logmessaged::JsonError),
    #[error("vision packet field {0}")]
    Field(&'static str),
    #[error("vision latency integer exceeds float range")]
    LatencyOverflow,
}
#[derive(Clone, Debug)]
pub struct Nanoseconds(String);
impl Nanoseconds {
    pub fn decimal(&self) -> &str {
        &self.0
    }
    fn fresh(&self, now: i128, timeout: i128) -> bool {
        self.0.parse::<i128>().ok().is_some_and(|received| {
            received > 0
                && now
                    .checked_sub(received)
                    .is_some_and(|age| (0..=timeout).contains(&age))
        })
    }
}
#[derive(Clone, Debug, Serialize)]
#[serde(tag = "kind", content = "value", rename_all = "lowercase")]
pub enum Latency {
    Integer(String),
    Float(f64),
}
impl Latency {
    pub fn seconds(&self) -> Result<f64, Error> {
        match self {
            Self::Float(value) => Ok(value / 1000.0),
            Self::Integer(value) => {
                let value = if value.len() > 3 {
                    let (whole, fraction) = value.split_at(value.len() - 3);
                    format!("{whole}.{fraction}")
                } else {
                    format!("0.{value:0>3}")
                };
                value.parse().map_err(|_| Error::LatencyOverflow)
            }
        }
    }
}
#[derive(Clone, Debug)]
pub struct VisionResult {
    pub left_lane: i32,
    pub right_lane: i32,
    pub lane_valid: bool,
    pub lane_received_nanos: Nanoseconds,
    pub left_blindspot: bool,
    pub right_blindspot: bool,
    pub blindspot_valid: bool,
    pub blindspot_received_nanos: Nanoseconds,
    pub left_blindspot_received_nanos: Nanoseconds,
    pub right_blindspot_received_nanos: Nanoseconds,
}
#[derive(Clone, Debug)]
pub struct Packet {
    pub result: VisionResult,
    pub blindspot_side: String,
    pub latency_ms: Option<Latency>,
}
fn field(object: &JsonValue, name: &'static str) -> Result<JsonValue, Error> {
    object.get(name).ok_or(Error::Field(name))
}
fn lane(value: JsonValue) -> Result<i32, Error> {
    match value.view() {
        JsonView::Integer(value) => match value {
            "-1" => Ok(-1),
            "0" => Ok(0),
            "1" => Ok(1),
            _ => Err(Error::Field("lane type")),
        },
        _ => Err(Error::Field("lane type")),
    }
}
fn boolean(value: JsonValue) -> Result<bool, Error> {
    match value.view() {
        JsonView::Bool(value) => Ok(value),
        _ => Err(Error::Field("boolean")),
    }
}
fn timestamp(value: JsonValue) -> Result<Nanoseconds, Error> {
    match value.view() {
        JsonView::Integer(value) if !value.starts_with('-') => Ok(Nanoseconds(value.into())),
        _ => Err(Error::Field("receivedMonoTimeNanos")),
    }
}
fn latency(value: Option<JsonValue>) -> Result<Option<Latency>, Error> {
    let Some(value) = value else {
        return Ok(None);
    };
    Ok(match value.view() {
        JsonView::Integer(decimal) => {
            let value = decimal.parse::<f64>().map_err(|_| Error::LatencyOverflow)?;
            if !value.is_finite() {
                return Err(Error::LatencyOverflow);
            }
            (value >= 0.0).then(|| Latency::Integer(decimal.into()))
        }
        JsonView::Float(value) if value.is_finite() && value >= 0.0 => Some(Latency::Float(value)),
        _ => None,
    })
}
impl Packet {
    pub fn parse(payload: &[u8]) -> Result<Self, Error> {
        let source = encoding::decode(payload)?;
        let data = JsonValue::parse(&source)?;
        let version = data.get("version").is_some_and(|value| match value.view() {
            JsonView::Integer(value) => value == "1",
            JsonView::Float(value) => value == 1.0,
            JsonView::Bool(value) => value,
            _ => false,
        });
        if !data.is_object()
            || !data
                .get("type")
                .is_some_and(|value| value.text_eq("xiaogeVision"))
            || !version
        {
            return Err(Error::Field("version 1 xiaogeVision object"));
        }
        let lanes = field(&data, "lane")?;
        let blindspot = field(&data, "blindspot")?;
        if !lanes.is_object() || !blindspot.is_object() {
            return Err(Error::Field("lane/blindspot object"));
        }
        let received = timestamp(field(&blindspot, "receivedMonoTimeNanos")?)?;
        let by_side = blindspot.get("receivedMonoTimeNanosBySide");
        if by_side.as_ref().is_some_and(|value| !value.is_object()) {
            return Err(Error::Field("receivedMonoTimeNanosBySide"));
        }
        let side_timestamp = |side| {
            by_side
                .as_ref()
                .and_then(|value| value.get(side))
                .map(timestamp)
                .unwrap_or_else(|| Ok(received.clone()))
        };
        let result = VisionResult {
            left_lane: lane(field(&lanes, "leftLine")?)?,
            right_lane: lane(field(&lanes, "rightLine")?)?,
            lane_valid: boolean(field(&lanes, "valid")?)?,
            lane_received_nanos: timestamp(field(&lanes, "receivedMonoTimeNanos")?)?,
            left_blindspot: boolean(field(&blindspot, "left")?)?,
            right_blindspot: boolean(field(&blindspot, "right")?)?,
            blindspot_valid: boolean(field(&blindspot, "valid")?)?,
            left_blindspot_received_nanos: side_timestamp("left")?,
            right_blindspot_received_nanos: side_timestamp("right")?,
            blindspot_received_nanos: received,
        };
        let side = blindspot.get("side");
        let side = match side {
            Some(value) if value.text_eq("left") => "left",
            Some(value) if value.text_eq("right") => "right",
            _ => "",
        };
        Ok(Self {
            result,
            blindspot_side: side.into(),
            latency_ms: latency(lanes.get("latencyMs"))?,
        })
    }
}
#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Waiting,
    Running,
    Stale,
}
#[derive(Clone, Debug, Serialize)]
pub struct DisplayState {
    pub state: Status,
    pub left_lane: i32,
    pub right_lane: i32,
    pub clear_side: String,
    pub latency_ms: Option<Latency>,
}

/// Only a new publication can replace a rejected or expired observation.
#[derive(Default)]
pub(crate) struct CcncCard {
    stamp: Option<u64>,
    frame: Option<StampedFrame>,
    last_check: std::cell::Cell<Option<u64>>,
}

impl CcncCard {
    pub(crate) fn receive(
        &mut self,
        messages: &openpilot_messaging::state::State,
        started_frame: i64,
    ) {
        let Some(topic) = messages
            .topic(lane_marking::SERVICE)
            .ok()
            .filter(|t| t.seen && t.receive_frame >= started_frame)
        else {
            *self = Self::default();
            return;
        };
        if !topic.valid {
            self.frame = None;
        }
        if self.stamp == Some(topic.log_mono_time) {
            return;
        }
        self.stamp = Some(topic.log_mono_time);
        // SubMaster samples CLOCK_MONOTONIC at receipt. A delayed paint must
        // not turn a future or out-of-window timestamp into a valid result.
        let received = (topic.receive_time * 1e9).round().to_u64();
        self.last_check.set(received);
        self.frame = received
            .filter(|_| topic.valid)
            .and_then(|at| lane_marking::read_stamped_frame(topic.event().ok()?, at));
    }

    fn current(&self, now: i128) -> Option<[Option<Marking>; 2]> {
        let frame = self.frame?;
        // Restore last_check only on success. After expiry or a clock
        // rollback, this publication stays stale until receive sees a new stamp.
        let last = self.last_check.take()?;
        let now = u64::try_from(now).ok()?;
        if now < last || now.checked_sub(frame.camera_ns)? > MAX_AGE_NS {
            return None;
        }
        let markings = frame.markings.map(|side| {
            let (mark, stamp) = side?;
            (stamp > 0 && now.checked_sub(stamp)? <= MAX_AGE_NS).then_some(mark)
        });
        if markings == [None; 2] && frame.markings != [None; 2] {
            return None;
        }
        self.last_check.set(Some(now));
        Some(markings)
    }
}

impl DisplayState {
    pub(crate) fn for_card(packet: Option<&Packet>, now: i128, ccnc: Option<&CcncCard>) -> Self {
        let mut display = Self::at(packet, now);
        let Some(ccnc) = ccnc else {
            return display;
        };

        // Replace only the card's lane fields. BSD still comes from xiaogeVision,
        // whose front model latency does not describe StripNet markings.
        let current = ccnc.current(now);
        [display.left_lane, display.right_lane] = current
            .unwrap_or([None; 2])
            .map(|side| side.map_or(-1, |mark| i32::from(!mark.dashed)));
        display.state = if current.is_some() {
            Status::Running
        } else if packet.is_some() || ccnc.stamp.is_some() {
            Status::Stale
        } else {
            Status::Waiting
        };
        display.latency_ms = None;
        display
    }

    pub fn at(packet: Option<&Packet>, now: i128) -> Self {
        let Some(packet) = packet else {
            return Self {
                state: Status::Waiting,
                left_lane: -1,
                right_lane: -1,
                clear_side: String::new(),
                latency_ms: None,
            };
        };
        let result = &packet.result;
        let lane_fresh =
            result.lane_valid && result.lane_received_nanos.fresh(now, LANE_TIMEOUT_NS);
        let side_received = match packet.blindspot_side.as_str() {
            "left" => Some(&result.left_blindspot_received_nanos),
            "right" => Some(&result.right_blindspot_received_nanos),
            _ => None,
        };
        let blindspot_fresh = result.blindspot_valid
            && side_received.is_some_and(|received| {
                let received = if received.decimal() == "0" {
                    &result.blindspot_received_nanos
                } else {
                    received
                };
                received.fresh(now, BLINDSPOT_TIMEOUT_NS)
            });
        let detected = if packet.blindspot_side == "left" {
            result.left_blindspot
        } else {
            result.right_blindspot
        };
        Self {
            state: if lane_fresh {
                Status::Running
            } else {
                Status::Stale
            },
            left_lane: if lane_fresh { result.left_lane } else { -1 },
            right_lane: if lane_fresh { result.right_lane } else { -1 },
            clear_side: if blindspot_fresh && !detected {
                packet.blindspot_side.clone()
            } else {
                String::new()
            },
            latency_ms: if lane_fresh {
                packet.latency_ms.clone()
            } else {
                None
            },
        }
    }
}
