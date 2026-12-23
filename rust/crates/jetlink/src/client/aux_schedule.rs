use crate::{aux, client::Message, Deadline};
use std::time::Duration;

const MIN_SLACK: Duration = Duration::from_millis(5);
const BULK_SLACK: Duration = Duration::from_millis(12);
const BULK_HISTORY_NS: u64 = 1_000_000_000;
const LOST_ACK_NS: u64 = 2_000_000_000;
// Healthy R2 pre-GPU queue_us p99 is ~3.1 ms; >=6 ms flags a rare host spike
// (3 / 23,604 frames on 2026-12-23) and pauses new aux work for 200 ms.
const CONTENTION_QUEUE_US: u32 = 6_000;
const CONTENTION_BACKOFF_NS: u64 = 200_000_000;

#[derive(Default)]
pub(super) struct Schedule {
    pub(super) deferred: Option<Message>,
    pub(super) last_send_us: Option<u64>,
    last_send_at_ns: Option<u64>,
    pub(super) primary_send: Option<(usize, Duration)>,
    in_flight: Option<(u64, u64)>,
    suspended: bool,
    // Delay new work briefly after contention. Always let outstanding
    // replies drain so a skipped slot cannot turn into an ACK timeout.
    retry_after: u64,
    last_bulk: Option<(u64, usize, Duration)>,
    short_slot_held: bool,
}

impl Schedule {
    /// Leave a queued job in the hub when a Jetson bulk transfer would
    /// consume the tail. Allow a small request on the next short slot:
    /// next_for_slot(false) suppresses uploads, but can return any ready job.
    pub(super) fn hold_for_bulk(&mut self, until: Deadline, now: u64) -> bool {
        // A previous 10 ms USB transfer would leave just 2 ms for the peer
        // in a 12 ms slot. Keep the normal small-message margin after it.
        let needed = self
            .last_bulk
            .filter(|(at, _, _)| now.saturating_sub(*at) < BULK_HISTORY_NS)
            .map_or(BULK_SLACK, |(_, _, cost)| {
                BULK_SLACK.max(cost.saturating_add(MIN_SLACK))
            });
        let tight = Duration::from_nanos(until.0.saturating_sub(now)) < needed;
        self.short_slot_held = tight && !self.short_slot_held;
        self.short_slot_held
    }

    pub(super) fn permits(deadline: Option<Deadline>) -> Option<Deadline> {
        deadline.filter(|until| until.remaining().is_ok_and(|slack| slack >= MIN_SLACK))
    }

    pub(super) fn admit(&mut self, until: Option<Deadline>, now: u64) -> bool {
        let Some(until) = until else {
            return false;
        };
        if until.0 <= now {
            self.retry_after = self.retry_after.max(now.saturating_add(100_000_000));
            return false;
        }
        now >= self.retry_after
    }

    pub(super) fn sent(&mut self, now: u64, until: Deadline, size: usize, duration: Duration) {
        self.last_send_us = Some(duration.as_micros() as u64);
        self.last_send_at_ns = Some(now);
        if size > 16 * 1024 {
            self.last_bulk = Some((now, size, duration));
        }
        if now >= until.0 {
            self.retry_after = now.saturating_add(500_000_000);
        }
    }

    pub(super) fn last_send_age_ms(&self, now: u64) -> Option<u64> {
        self.last_send_at_ns
            .map(|at| now.saturating_sub(at) / 1_000_000)
    }

    /// Pause auxiliary sends briefly after a severe host queue spike without
    /// shortening an already-active longer backoff (e.g. a missed deadline).
    pub(super) fn note_peer_timing(&mut self, now: u64, peer_us: Option<[u32; 3]>) {
        if let Some([_, queue_us, _]) = peer_us {
            if queue_us >= CONTENTION_QUEUE_US {
                self.retry_after = self
                    .retry_after
                    .max(now.saturating_add(CONTENTION_BACKOFF_NS));
            }
        }
    }

    pub(super) fn write_fits(&self, deadline: Deadline, bytes: usize, jetson_usb: bool) -> bool {
        let reserve = |ms| {
            if jetson_usb && bytes > 16 * 1024 {
                MIN_SLACK
            } else {
                Duration::from_millis(ms)
            }
        };
        let now = crate::now_ns();
        let mut needed = self
            .primary_send
            .map_or(MIN_SLACK, |(sample_bytes, sample_time)| {
                // Reserve time for a framed USB write using this link's latest
                // primary send, including its framing cost, as a conservative estimate.
                let estimate = sample_time.mul_f64(bytes as f64 / sample_bytes.max(1) as f64);
                MIN_SLACK.max(estimate + reserve(2))
            });
        // A short cache hit on the primary write is not evidence that a
        // large CCNC payload will fit at the tail of this camera period.
        let floor = if bytes > 16 * 1024 {
            // Budget for observed backpressure as well as primary throughput.
            // Expire the sample so one slow transfer cannot starve the link.
            if let Some((at, size, cost)) = self.last_bulk {
                if now.saturating_sub(at) < BULK_HISTORY_NS {
                    let transfer = cost.mul_f64(bytes as f64 / size as f64);
                    needed = needed.max(transfer + reserve(3));
                }
            }
            BULK_SLACK
        } else {
            MIN_SLACK
        };
        deadline
            .remaining()
            .is_ok_and(|slack| slack >= needed.max(floor))
    }

    // A healthy r2 round trip often leaves 10-12 ms after modeld's warp.
    // Only the pinned StripNet request can use every other such slot. Require
    // room for *two* full primary writes and the usual 5 ms peer reserve.
    // A slow bulk sample must still veto the write, including after framing.
    pub(super) fn strip_fits(&self, deadline: Deadline, bytes: usize) -> bool {
        self.strip_reserve(crate::now_ns(), bytes)
            .is_some_and(|needed| deadline.remaining().is_ok_and(|slack| slack >= needed))
    }

    fn strip_reserve(&self, now: u64, bytes: usize) -> Option<Duration> {
        let (size, cost) = self.primary_send?;
        if size < bytes || cost.is_zero() {
            return None;
        }
        let mut needed = Duration::from_millis(10).max(cost * 2 + MIN_SLACK);
        if let Some((at, size, cost)) = self.last_bulk {
            if now.saturating_sub(at) < BULK_HISTORY_NS {
                let estimate = cost.mul_f64(bytes as f64 / size as f64);
                needed = needed.max(estimate.max(cost) * 2 + MIN_SLACK);
            }
        }
        Some(needed)
    }

    pub(super) fn in_flight(&self) -> Option<u64> {
        self.in_flight.map(|(id, _)| id)
    }

    pub(super) fn issued(&mut self, kind: u16, payload: &[u8], now: u64) {
        if let Some(id) = id(kind, aux::MSG_REQ, payload) {
            self.in_flight = Some((id, now));
        }
    }

    /// One missing reply cannot grow a remote queue. Local callers fall back
    /// immediately until this reply arrives or the USB session is replaced.
    pub(super) fn suspend(&mut self, now: u64) -> bool {
        // Large matching replies have already arrived on the wire. Dispatch
        // may be deferred across several late camera frames.
        if self.deferred.is_some()
            || self.suspended
            || self
                .in_flight
                .is_none_or(|(_, sent)| now.saturating_sub(sent) < LOST_ACK_NS)
        {
            return false;
        }
        self.suspended = true;
        true
    }

    pub(super) fn received(&mut self, message: &Message) -> bool {
        if !self.matches(message) {
            return false;
        }
        self.in_flight = None;
        std::mem::take(&mut self.suspended)
    }

    pub(super) fn matches(&self, message: &Message) -> bool {
        id(message.header.kind, aux::MSG_RESP, &message.payload)
            .is_some_and(|reply| Some(reply) == self.in_flight())
    }
}

/// The local hub assigns this digest after checking the model file. A
/// similarly sized upload or another model must never get the short slot.
pub(super) fn strip_request(kind: u16, payload: &[u8]) -> bool {
    kind == aux::MSG_REQ
        && aux::decode(payload).is_ok_and(|(head, data)| {
            head["sha256"] == super::front::STRIP_SHA
                && head["outputs"] == serde_json::json!(["type", "color"])
                && head["outputs_dtype"] == "f16"
                && ((head["input"] == "u8" && data.len() == 49_152)
                    || (head.get("input").is_none() && data.len() == 196_608))
        })
}

pub(super) fn id(kind: u16, expected: u16, payload: &[u8]) -> Option<u64> {
    if kind != expected {
        return None;
    }
    aux::decode(payload).ok()?.0["id"].as_u64()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::Header;
    use serde_json::json;

    #[test]
    fn missing_ccnc_ack_suspends_once_and_only_the_matching_late_reply_rearms() {
        let mut schedule = Schedule::default();
        let payload = |value| aux::encode(&json!({"id":value}), &[]).unwrap();
        let reply = |value| {
            let payload = payload(value);
            Message {
                header: Header {
                    kind: aux::MSG_RESP,
                    sequence: 1,
                    flags: 0,
                    length: payload.len() as u32,
                    reserved: 0,
                },
                payload,
            }
        };
        schedule.issued(aux::MSG_REQ, &payload(8), 10);
        assert!(!schedule.suspend(LOST_ACK_NS));
        schedule.deferred = Some(reply(8));
        assert!(!schedule.suspend(LOST_ACK_NS + 10));
        schedule.deferred.take();
        assert!(schedule.suspend(LOST_ACK_NS + 10));
        assert!(!schedule.suspend(LOST_ACK_NS + 11));
        assert!(!schedule.received(&reply(7)));
        assert_eq!(schedule.in_flight(), Some(8));
        assert!(schedule.received(&reply(8)));
        assert_eq!(schedule.in_flight(), None);
    }

    #[test]
    fn strip_budget_requires_a_measured_primary_and_respects_backpressure() {
        let mut s = Schedule::default();
        let now = crate::now_ns();
        let size = 196_748;
        let slot = Deadline(now + 11_500_000);
        assert_eq!(s.strip_reserve(now, size), None);
        s.primary_send = Some((426_000, Duration::from_micros(1568)));
        let floor = Some(Duration::from_millis(10));
        assert_eq!(s.strip_reserve(now, size), floor);
        assert!(!s.strip_fits(Deadline(now + 9_999_999), size));
        assert_eq!(s.strip_reserve(now, 426_001), None);
        s.sent(now, slot, size, Duration::from_millis(4));
        assert_eq!(s.strip_reserve(now, size), Some(Duration::from_millis(13)));
        assert_eq!(s.strip_reserve(now + BULK_HISTORY_NS, size), floor);
        assert!(!s.strip_fits(slot, size));
        assert!(!s.write_fits(slot, size, true));
    }

    #[test]
    fn short_slot_retry_still_protects_the_bulk_margin() {
        let mut schedule = Schedule::default();
        let now = crate::now_ns();
        let until = Deadline(now + 14_800_000);
        schedule.sent(now, until, 196_748, Duration::from_micros(10_160));
        assert!(schedule.hold_for_bulk(until, now));
        assert!(!schedule.hold_for_bulk(until, now));
        assert!(!schedule.write_fits(until, 196_748, true));
        assert!(schedule.write_fits(until, 1024, true));
        assert!(schedule.write_fits(
            Deadline::after(Duration::from_millis(25)).unwrap(),
            196_748,
            true
        ));
    }

    #[test]
    fn jetson_bulk_pressure_reserves_peer_time_without_starving_small_jobs() {
        let mut schedule = Schedule::default();
        let now = 100_000_000;
        let slot = |at| Deadline(at + 13_000_000);
        assert!(!schedule.hold_for_bulk(slot(now), now));
        schedule.sent(now, slot(now), 196_748, Duration::from_micros(10_160));
        assert!(schedule.hold_for_bulk(slot(now), now));
        assert!(!schedule.hold_for_bulk(slot(now), now));
        let expired = now + BULK_HISTORY_NS;
        assert!(!schedule.hold_for_bulk(slot(expired), expired));
        schedule.sent(
            expired,
            slot(expired),
            196_749,
            Duration::from_micros(1_742),
        );
        assert!(!schedule.hold_for_bulk(slot(expired), expired));
    }

    #[test]
    fn primary_has_priority_after_a_missed_frame_or_slow_bsd_transfer() {
        let mut plan = Schedule::default();
        let now = crate::now_ns();
        assert!(!plan.admit(Some(Deadline(now)), now));
        assert!(!plan.admit(Some(Deadline(now + 110_000_000)), now + 99_999_999));
        assert!(plan.admit(Some(Deadline(now + 120_000_000)), now + 100_000_000));
        // An expired Deadline(0) from a late ('S') or failed ('F') reply must also
        // suppress auxiliary sends (including narrow 11.5 ms slots) for 100 ms.
        assert!(!plan.admit(Some(Deadline(0)), now + 200_000_000));
        assert!(!plan.admit(Some(Deadline(now + 281_500_000)), now + 270_000_000));
        assert!(plan.admit(Some(Deadline(now + 311_500_000)), now + 300_000_000));
        plan.sent(now, Deadline(now - 1), 196_746, Duration::from_millis(9));
        assert!(!plan.admit(Some(Deadline(now + 520_000_000)), now + 499_999_999));
        assert!(plan.admit(Some(Deadline(now + 520_000_000)), now + 500_000_000));
        assert!(!plan.write_fits(
            Deadline::after(Duration::from_millis(15)).unwrap(),
            371_900,
            false
        ));
        assert!(plan.write_fits(
            Deadline::after(Duration::from_millis(40)).unwrap(),
            371_900,
            false
        ));
    }

    #[test]
    fn a_large_ccnc_tensor_is_not_started_in_a_small_usb_slot() {
        let tail = Deadline::after(Duration::from_millis(9)).unwrap();
        assert!(!Schedule::default().write_fits(tail, 128 * 1024, false));
        let plan = Schedule {
            primary_send: Some((512 * 1024, Duration::from_millis(25))),
            ..Schedule::default()
        };
        let deadline = Deadline::after(Duration::from_millis(25)).unwrap();
        assert!(plan.write_fits(deadline, 128 * 1024, false));
        assert!(!plan.write_fits(deadline, 1024 * 1024, false));
    }

    #[test]
    fn last_send_age_ms_tracks_freshness_without_clock_underflow() {
        let mut s = Schedule::default();
        assert_eq!(s.last_send_age_ms(1_000_000), None);
        s.sent(
            1_000_000_000,
            Deadline(1_020_000_000),
            1024,
            Duration::from_micros(950),
        );
        assert_eq!(s.last_send_us, Some(950));
        assert_eq!(s.last_send_age_ms(1_000_000_000), Some(0));
        assert_eq!(s.last_send_age_ms(1_042_500_000), Some(42));
        assert_eq!(s.last_send_age_ms(999_000_000), Some(0));
    }

    #[test]
    fn high_peer_queue_backs_off_aux_without_shortening_longer_pause() {
        let mut s = Schedule::default();
        let now = 5_000_000_000;
        let slot = |at| Some(Deadline(at + 12_000_000));
        s.note_peer_timing(now, Some([28_000, 5_999, 35_000]));
        assert!(s.admit(slot(now), now));
        s.note_peer_timing(now, Some([34_516, 12_651, 48_817]));
        assert!(!s.admit(slot(now + 199_999_999), now + 199_999_999));
        assert!(s.admit(
            slot(now + CONTENTION_BACKOFF_NS),
            now + CONTENTION_BACKOFF_NS
        ));
        // An existing 500 ms backoff from a late send must never be shortened.
        s.sent(now, Deadline(now - 1), 196_748, Duration::from_millis(9));
        s.note_peer_timing(now, Some([34_516, 12_651, 48_817]));
        assert!(!s.admit(slot(now + 499_999_999), now + 499_999_999));
        assert!(s.admit(slot(now + 500_000_000), now + 500_000_000));
    }

    #[test]
    fn expired_slot_extends_but_never_shortens_a_queue_pause() {
        let mut s = Schedule::default();
        let now = 5_000_000_000;
        let slot = |at| Some(Deadline(at + 12_000_000));
        s.note_peer_timing(now, Some([34_516, 12_651, 50_200]));
        assert!(!s.admit(Some(Deadline(0)), now + 1_000_000));
        assert!(!s.admit(slot(now + 199_999_999), now + 199_999_999));
        assert!(s.admit(
            slot(now + CONTENTION_BACKOFF_NS),
            now + CONTENTION_BACKOFF_NS
        ));
        // A later expired slot still adds its own 100 ms from that point.
        assert!(!s.admit(Some(Deadline(0)), now + 150_000_000));
        assert!(!s.admit(slot(now + 249_999_999), now + 249_999_999));
        assert!(s.admit(slot(now + 250_000_000), now + 250_000_000));
    }
}
