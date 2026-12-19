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
        "left":{"type":"dashed","color":"white","typeAgeNs":150_000_000,"colorAgeNs":0},
        "right":{"type":"solid","color":"white","typeAgeNs":0,"colorAgeNs":0}
    })
}

fn markings(data: Value) -> State {
    let mut state = State::new(&[SERVICE], Default::default()).unwrap();
    let mut message = capnp::message::Builder::new_default();
    let mut event = message.init_root::<event::Builder>();
    event.set_log_mono_time(1_050_000_000);
    event.set_valid(true);
    event.set_custom_reserved_raw_data2(data.to_string().as_bytes());
    state
        .update(1.05, &[capnp::serialize::write_message_to_words(&message)])
        .unwrap();
    state
}

#[test]
fn either_ccnc_option_uses_confirmed_lines_without_changing_vision_or_bsd() {
    let packet = vision(false);
    let state = markings(stripnet());
    for options in [
        Params(&["CcncLaneMarkingDisplay"]),
        Params(&["CcncAutoLaneChangeBlock"]),
        Params(&["CcncLaneMarkingDisplay", "CcncAutoLaneChangeBlock"]),
    ] {
        let display = DisplayState::for_card(
            Some(&packet),
            1_400_000_000,
            uses_ccnc(&options).unwrap(),
            &state,
            0,
        );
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
fn each_side_expires_500ms_after_its_oldest_observation() {
    let packet = vision(true);
    let state = markings(stripnet());
    let card = |now| DisplayState::for_card(Some(&packet), now, true, &state, 0);
    for now in [1_400_000_001, 1_500_000_000] {
        let display = card(now);
        assert_eq!(display.state, Status::Running);
        assert_eq!((display.left_lane, display.right_lane), (-1, 1));
    }
    let expired = card(1_500_000_001);
    assert_eq!(expired.state, Status::Stale);
    assert_eq!((expired.left_lane, expired.right_lane), (-1, -1));
    assert!(expired.latency_ms.is_none());
    assert_eq!(expired.clear_side, "left");
}

#[test]
fn missing_unknown_or_unmatched_display_data_cannot_clear_stale() {
    let mut unknown = stripnet();
    unknown["left"]["type"] = "unknown".into();
    unknown["right"]["color"] = "unknown".into();
    unknown["alcBlock"] = json!({"left":"yellow"});
    let mut unmatched = stripnet();
    unmatched["timing"]["frameMatch"] = "nearest".into();
    for state in [
        State::new(&[SERVICE], Default::default()).unwrap(),
        markings(unknown),
        markings(unmatched),
    ] {
        let display = DisplayState::for_card(Some(&vision(false)), 1_100_000_000, true, &state, 0);
        assert_eq!(display.state, Status::Stale);
        assert_eq!((display.left_lane, display.right_lane), (-1, -1));
    }
}

#[test]
fn without_ccnc_original_lanes_latency_and_timeout_are_preserved() {
    let state = markings(stripnet());
    let ccnc = uses_ccnc(&Params(&[])).unwrap();
    let card = |packet, now| DisplayState::for_card(packet, now, ccnc, &state, 0);
    let invalid = vision(false);
    let valid = vision(true);
    assert_eq!(card(None, 1_100_000_000).state, Status::Waiting);
    assert_eq!(card(Some(&invalid), 1_100_000_000).state, Status::Stale);
    let display = card(Some(&valid), 5_000_000_000);
    assert_eq!(display.state, Status::Running);
    assert_eq!((display.left_lane, display.right_lane), (1, 0));
    assert_eq!(display.latency_ms.unwrap().seconds().unwrap(), 0.2);
    assert_eq!(card(Some(&valid), 5_000_000_001).state, Status::Stale);
}

#[test]
fn ccnc_card_waits_for_this_drive_and_checks_time_without_new_packets() {
    let state = markings(stripnet());
    let frame = state.frame();
    let card = |now, started| DisplayState::for_card(None, now, true, &state, started);
    assert_eq!(card(1_100_000_000, frame + 1).state, Status::Waiting);
    assert_eq!(card(1_049_999_999, frame).state, Status::Stale);
    assert_eq!(card(1_100_000_000, frame).state, Status::Running);
    assert_eq!(card(1_500_000_001, frame).state, Status::Stale);
}
