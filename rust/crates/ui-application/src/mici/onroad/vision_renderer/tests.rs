use super::*;
use openpilot_carrot_state::lane_marking::SERVICE;
use openpilot_cereal::log_capnp::event;
use openpilot_messaging::state::State;
use serde_json::{json, Value};

struct Params(&'static [&'static str]);
impl Read for Params {
    fn bytes(&self, key: &str) -> Result<Option<Vec<u8>>, crate::Error> {
        Ok(self.0.contains(&key).then(|| vec![b'1']))
    }
}

fn vision(valid: bool) -> Packet {
    let (left, right) = if valid { (1, 0) } else { (-1, -1) };
    let packet = json!({
        "type":"xiaogeVision","version":1,
        "lane":{"valid":valid,"leftLine":left,"rightLine":right,
                "receivedMonoTimeNanos":1_000_000_000,"latencyMs":200},
        "blindspot":{"valid":true,"side":"left","left":false,"right":false,
                     "receivedMonoTimeNanos":1_000_000_000}
    });
    Packet::parse(packet.to_string().as_bytes()).unwrap()
}

fn stripnet() -> Value {
    json!({
        "type":"ccncLaneMarking","version":1,"mode":"stripnet",
        "publishMonoTimeNanos":1_050_000_000,"cameraMonoTimeNanos":1_000_000_000,
        "timing":{"frameMatch":"exact"},
        "left":{"type":"dashed","color":"white","typeAgeNs":150_000_000,"colorAgeNs":50_000_000},
        "right":{"type":"solid","color":"white","typeAgeNs":50_000_000,"colorAgeNs":50_000_000}
    })
}

// Captured from daemon::tests::block_only_publishes_fresh_unknowns_even_with_a_confirmed_yellow_boundary.
fn block_only() -> Value {
    serde_json::from_str(include_str!("block_only.json")).unwrap()
}

struct Card {
    messages: State,
    started_frame: i64,
    ccnc: CcncCard,
}

impl Card {
    fn new() -> Self {
        Self {
            messages: State::new(&[SERVICE], Default::default()).unwrap(),
            started_frame: 0,
            ccnc: CcncCard::default(),
        }
    }

    fn receive(&mut self, data: &Value, received: f64) {
        let mut message = capnp::message::Builder::new_default();
        let mut event = message.init_root::<event::Builder>();
        event.set_log_mono_time(data["publishMonoTimeNanos"].as_u64().unwrap());
        event.set_valid(true);
        event.set_custom_reserved_raw_data2(data.to_string().as_bytes());
        self.messages
            .update(
                received,
                &[capnp::serialize::write_message_to_words(&message)],
            )
            .unwrap();
    }

    fn draw(&mut self, packet: Option<&Packet>, now: i128, enabled: bool) -> DisplayState {
        if enabled {
            self.ccnc.receive(&self.messages, self.started_frame);
        }
        DisplayState::for_card(packet, now, enabled.then_some(&self.ccnc))
    }

    fn status(&mut self, now: i128) -> Status {
        self.draw(Some(&vision(false)), now, true).state
    }
}

#[test]
fn display_option_uses_confirmed_lines_without_changing_vision_or_bsd() {
    let packet = vision(false);
    let mut card = Card::new();
    card.receive(&stripnet(), 1.05);
    for options in [
        Params(&["CcncLaneMarkingDisplay"]),
        Params(&["CcncLaneMarkingDisplay", "CcncAutoLaneChangeBlock"]),
    ] {
        let display = card.draw(Some(&packet), 1_400_000_000, uses_ccnc(&options).unwrap());
        assert_eq!(display.state, Status::Running);
        assert_eq!((display.left_lane, display.right_lane), (0, 1));
        assert!(display.latency_ms.is_none());
        assert_eq!(display.clear_side, "left");
        assert!(!packet.result.lane_valid);
        assert_eq!(
            (packet.result.left_lane, packet.result.right_lane),
            (-1, -1)
        );
        assert_eq!(packet.result.lane_received_nanos.decimal(), "1000000000");
    }
}

#[test]
fn block_only_unknowns_show_running_without_inventing_lines() {
    let packet = vision(false);
    let mut card = Card::new();
    card.receive(&block_only(), 1.05);
    let enabled = uses_ccnc(&Params(&["CcncAutoLaneChangeBlock"])).unwrap();
    for now in [1_050_000_000, 1_500_000_000] {
        let display = card.draw(Some(&packet), now, enabled);
        assert_eq!(display.state, Status::Running);
        assert_eq!((display.left_lane, display.right_lane), (-1, -1));
        assert!(display.latency_ms.is_none());
        assert_eq!(display.clear_side, "left");
        assert!(!packet.result.lane_valid);
    }
    assert_eq!(card.status(1_500_000_001), Status::Stale);
}

#[test]
fn each_side_expires_500ms_after_its_oldest_observation() {
    let packet = vision(true);
    let mut card = Card::new();
    card.receive(&stripnet(), 1.05);
    for now in [1_400_000_001, 1_500_000_000] {
        let display = card.draw(Some(&packet), now, true);
        assert_eq!(display.state, Status::Running);
        assert_eq!((display.left_lane, display.right_lane), (-1, 1));
    }
    let expired = card.draw(Some(&packet), 1_500_000_001, true);
    assert_eq!(expired.state, Status::Stale);
    assert_eq!((expired.left_lane, expired.right_lane), (-1, -1));
    assert!(expired.latency_ms.is_none());
    assert_eq!(expired.clear_side, "left");
}

#[test]
fn missing_malformed_unmatched_and_expired_marks_do_not_count_as_explicit_unknowns() {
    let mut card = Card::new();
    assert_eq!(card.draw(None, 1_100_000_000, true).state, Status::Waiting);
    assert_eq!(card.status(1_100_000_000), Status::Stale);
    let mut missing = block_only();
    missing.as_object_mut().unwrap().remove("left");
    let mut unmatched = block_only();
    unmatched["timing"]["frameMatch"] = "nearest".into();
    let mut expired = stripnet();
    expired["right"]["colorAgeNs"] = 150_000_000.into();
    for data in [missing, unmatched, expired] {
        let mut card = Card::new();
        card.receive(&data, 1.05);
        let display = card.draw(Some(&vision(false)), 1_400_000_001, true);
        assert_eq!(display.state, Status::Stale);
        assert_eq!((display.left_lane, display.right_lane), (-1, -1));
    }
}

#[test]
fn receipt_rejects_future_zero_and_out_of_range_stamps_even_if_paint_is_delayed() {
    for data in [stripnet(), block_only()] {
        let mut early = Card::new();
        early.receive(&data, 1.049_999_999);
        assert_eq!(early.status(1_049_999_999), Status::Stale);
        assert_eq!(early.status(1_100_000_000), Status::Stale);

        let mut card = Card::new();
        card.receive(&data, 1.049_999_999);
        assert_eq!(card.status(1_100_000_000), Status::Stale);
        card.receive(&data, 1.1);
        assert_eq!(card.status(1_100_000_000), Status::Stale);
        let mut next = data.clone();
        next["publishMonoTimeNanos"] = 1_100_000_000.into();
        card.receive(&next, 1.1);
        assert_eq!(card.status(1_100_000_000), Status::Running);

        let mut expired = Card::new();
        expired.receive(&data, 1.500_000_001);
        assert_eq!(expired.status(1_100_000_000), Status::Stale);
        for (field, stamp) in [
            ("cameraMonoTimeNanos", 0),
            ("cameraMonoTimeNanos", 1_050_000_001),
            ("publishMonoTimeNanos", 0),
            ("publishMonoTimeNanos", u64::MAX),
        ] {
            let mut invalid = data.clone();
            invalid[field] = stamp.into();
            let mut card = Card::new();
            card.receive(&invalid, 1.1);
            assert_eq!(card.status(1_100_000_000), Status::Stale);
        }
    }
}

#[test]
fn expired_publication_stays_stale_on_rollback_or_duplicate_until_new_stamp() {
    for data in [stripnet(), block_only()] {
        let mut card = Card::new();
        card.receive(&data, 1.05);
        assert_eq!(card.status(1_100_000_000), Status::Running);
        assert_eq!(card.status(1_500_000_001), Status::Stale);
        assert_eq!(card.status(1_100_000_000), Status::Stale);
        card.receive(&data, 1.1);
        assert_eq!(card.status(1_200_000_000), Status::Stale);
        let mut next = data;
        next["publishMonoTimeNanos"] = 1_200_000_000.into();
        next["cameraMonoTimeNanos"] = 1_150_000_000.into();
        card.receive(&next, 1.2);
        assert_eq!(card.status(1_200_000_000), Status::Running);
    }
}

#[test]
fn without_ccnc_original_lanes_latency_and_timeout_are_preserved() {
    let mut card = Card::new();
    card.receive(&stripnet(), 1.05);
    let ccnc = uses_ccnc(&Params(&[])).unwrap();
    let invalid = vision(false);
    let valid = vision(true);
    assert_eq!(card.draw(None, 1_100_000_000, ccnc).state, Status::Waiting);
    assert_eq!(
        card.draw(Some(&invalid), 1_100_000_000, ccnc).state,
        Status::Stale
    );
    let display = card.draw(Some(&valid), 5_000_000_000, ccnc);
    assert_eq!(display.state, Status::Running);
    assert_eq!((display.left_lane, display.right_lane), (1, 0));
    assert_eq!(display.latency_ms.unwrap().seconds().unwrap(), 0.2);
    assert_eq!(
        card.draw(Some(&valid), 5_000_000_001, ccnc).state,
        Status::Stale
    );
}

#[test]
fn ccnc_card_waits_for_this_drive_and_checks_time_without_new_packets() {
    let mut card = Card::new();
    card.receive(&stripnet(), 1.05);
    card.started_frame = card.messages.frame() + 1;
    assert_eq!(card.draw(None, 1_100_000_000, true).state, Status::Waiting);
    card.receive(&stripnet(), 1.1);
    assert_eq!(card.draw(None, 1_100_000_000, true).state, Status::Running);
    assert_eq!(card.draw(None, 1_500_000_001, true).state, Status::Stale);
}
