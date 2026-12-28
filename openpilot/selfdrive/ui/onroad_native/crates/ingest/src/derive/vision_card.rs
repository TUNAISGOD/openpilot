//! TUNA C4 의 VISION 카드. `ui-application` 의 `vision_status` 와 `mici/onroad/vision_renderer.rs` 규칙이다.

use model::{VisionCard, VisionStatus};

use super::Frame;
use crate::decode::StampedMarks;
use crate::service::Service as S;

const LANE_MAX_AGE_NS: u64 = 4_000_000_000;
const SPOT_MAX_AGE_NS: u64 = 1_500_000_000;
const MARK_MAX_AGE_NS: u64 = 500_000_000;

/// 차선 색을 읽는 쪽의 마지막 소식. 한 번 버리거나 때를 넘긴 소식은 새 소식이 올 때까지 다시 쓰지 않는다.
#[derive(Debug, Default)]
struct Marks {
    stamp: Option<u64>,
    marks: Option<StampedMarks>,
    checked: Option<u64>,
}

#[derive(Debug, Default)]
pub(crate) struct CardWatch {
    marks: Marks,
    pub shown: Option<VisionCard>,
}

impl CardWatch {
    pub fn update(&mut self, frame: &Frame) {
        if !frame.session.started || !frame.inputs.files.settings.share_data {
            *self = Self::default();
            return;
        }
        let now = frame.link.now_ns();
        let mut card = VisionCard { lanes: [-1; 2], ..VisionCard::default() };
        let packet = frame.msg.vision.card.as_ref().filter(|_| frame.link.valid(S::VisionResult));
        if let Some(packet) = packet {
            card.status = VisionStatus::Stale;
            if packet.lane_valid && fresh(now, packet.lane_ns, LANE_MAX_AGE_NS) {
                card.status = VisionStatus::Running;
                card.lanes = packet.lanes;
                card.latency_s = packet.latency_ms.map(|ms| ms / 1000.0);
            }
            if let Some(side) = packet.side {
                let at = if packet.spot_ns[side] == 0 { packet.spot_all_ns } else { packet.spot_ns[side] };
                card.clear[side] = packet.spot_valid && !packet.spots[side] && fresh(now, at, SPOT_MAX_AGE_NS);
            }
        }
        if frame.inputs.files.marking_card {
            self.marks.receive(frame);
            // 색을 읽는 쪽을 켜면 차선 칸만 그쪽 것으로 바꾼다. BSD 는 그대로다.
            let marks = self.marks.current(now);
            card.lanes = marks.unwrap_or_default().map(|dashed| dashed.map_or(-1, |dashed| i32::from(!dashed)));
            card.status = if marks.is_some() {
                VisionStatus::Running
            } else if packet.is_some() || self.marks.stamp.is_some() {
                VisionStatus::Stale
            } else {
                VisionStatus::Waiting
            };
            card.latency_s = None;
        } else {
            self.marks = Marks::default();
        }
        let car = frame.link.healthy(S::CarState) && frame.this_drive(S::CarState);
        let spots = frame.msg.car.blindspot;
        card.spots = [car && spots.left, car && spots.right];
        if !car {
            card.clear = [false; 2];
        }
        self.shown = Some(card);
    }
}

impl Marks {
    fn receive(&mut self, frame: &Frame) {
        let link = frame.link;
        if !frame.this_drive(S::LaneMarking) {
            *self = Self::default();
            return;
        }
        let valid = link.valid(S::LaneMarking);
        if !valid {
            self.marks = None;
        }
        let sent = link.logged_ns(S::LaneMarking);
        if self.stamp == Some(sent) {
            return;
        }
        let received = link.received_ns(S::LaneMarking);
        (self.stamp, self.checked) = (Some(sent), Some(received));
        let marks = frame.msg.marking.stamped.filter(|marks| valid && usable(marks, sent, received));
        self.marks = marks.and_then(|mut marks| {
            let left = MARK_MAX_AGE_NS - (received - sent);
            marks.sides = marks.sides.map(|side| side.filter(|(_, age)| *age <= left));
            // 둘 다 모른다고 분명히 적은 것이 아니면 쓸 것이 없는 소식이다.
            (marks.sides != [None; 2] || marks.both_unknown).then_some(marks)
        });
    }

    fn current(&mut self, now: u64) -> Option<[Option<bool>; 2]> {
        let (marks, sent) = (self.marks?, self.stamp?);
        let last = self.checked.take()?;
        if now < last || now.checked_sub(marks.camera_ns)? > MARK_MAX_AGE_NS {
            return None;
        }
        let shown = marks.sides.map(|side| {
            let (dashed, age) = side?;
            let at = sent.checked_sub(age)?.min(marks.camera_ns);
            (at > 0 && now.checked_sub(at)? <= MARK_MAX_AGE_NS).then_some(dashed)
        });
        if shown == [None; 2] && marks.sides != [None; 2] {
            return None;
        }
        self.checked = Some(now);
        Some(shown)
    }
}

fn fresh(now: u64, at: u64, limit: u64) -> bool {
    at > 0 && now.checked_sub(at).is_some_and(|age| age <= limit)
}

fn usable(marks: &StampedMarks, sent: u64, received: u64) -> bool {
    sent != 0
        && marks.published_ns == sent
        && marks.camera_ns != 0
        && marks.camera_ns <= sent
        && received.checked_sub(sent).is_some_and(|age| age <= MARK_MAX_AGE_NS)
        && received - marks.camera_ns <= MARK_MAX_AGE_NS
}
