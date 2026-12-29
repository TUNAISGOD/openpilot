//! The first car in line stands under its lamps: above the road camera's picture, or too
//! large in it. Read the wide picture at 5 Hz after the road picture, without
//! replacing any of the road camera's own observations.
use crate::{
    process::Process,
    runtime::{monotonic_ns, Error},
    transport,
    worker::{Capture, CapturePolicy},
};
use openpilot_msgq::{VisionClient, VisionStream};
use serde_json::{json, Value};
use std::time::Duration;

const INTERVAL_NS: u64 = 200_000_000;
const HALF_FRAME_NS: u64 = 25_000_000;

#[derive(Default)]
pub struct Wide {
    client: Option<VisionClient>,
    tracker: Process,
    bytes: Vec<u8>,
    capture: CapturePolicy,
    /// Schedule against camera time so a skipped road frame does not shift every later read.
    next_eof: Option<u64>,
    failed: bool,
    /// What the start guard reads, sent with the next road picture.
    pub latest: Option<Value>,
}
impl Wide {
    /// Whether to read it now, after the road picture of `eof_ns`.
    pub fn turn(&mut self, first_in_line: bool, eof_ns: u64) -> bool {
        if !first_in_line {
            if self.next_eof.is_some() {
                *self = Self {
                    client: self.client.take(),
                    ..Self::default()
                };
            }
            return false;
        }
        let due = self.next_eof.unwrap_or(eof_ns);
        if self.failed || eof_ns.saturating_add(HALF_FRAME_NS) < due {
            return false;
        }
        // One picture after an interruption, never a burst of catch-up reads.
        let anchor = if eof_ns.saturating_sub(due) >= INTERVAL_NS / 2 {
            eof_ns
        } else {
            due
        };
        self.next_eof = Some(anchor.saturating_add(INTERVAL_NS));
        true
    }
    /// Without a wide camera the road camera goes on alone for the rest of the stop.
    pub fn read(
        &mut self,
        horizon: Option<[f64; 3]>,
        session: &str,
        event: &mut impl FnMut(&str, Value) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let outcome = self.look(horizon, session, event);
        if let Err(error) = outcome {
            self.failed = true;
            self.client = None;
            self.latest = None;
            event("signalWideFailed", json!({"error":error.to_string()}))?;
        }
        Ok(())
    }
    fn look(
        &mut self,
        horizon: Option<[f64; 3]>,
        session: &str,
        event: &mut impl FnMut(&str, Value) -> Result<(), Error>,
    ) -> Result<(), Error> {
        if self.client.is_none() {
            self.client = Some(VisionClient::new("camerad", VisionStream::WideRoad, true)?);
        }
        let client = self.client.as_mut().ok_or("wide client absent")?;
        if !client.is_connected() && !client.connect()? {
            return Err("no wide camera".into());
        }
        let Some(frame) = client.receive(Duration::ZERO)? else {
            return Ok(());
        };
        let meta = *frame.metadata();
        if (meta.width, meta.height) != (1344, 760) {
            return Err("unsupported wide camera".into());
        }
        let Capture::Process { reset, .. } =
            self.capture
                .receive(meta.frame_id, meta.timestamp_eof, monotonic_ns())
        else {
            return Ok(());
        };
        self.bytes.resize(meta.len, 0);
        frame.copy_into(&mut self.bytes)?;
        if frame.descriptor()?.buffer_frame_id != u64::from(meta.frame_id) {
            return Ok(());
        }
        if reset {
            self.tracker = Process::default();
            self.latest = None;
        }
        let rgb =
            crate::worker::copy_nv12_rgb(&self.bytes, 1344, 760, meta.stride, meta.uv_offset)?;
        let result = self.tracker.process_view(
            &rgb,
            meta.timestamp_eof as f64 / 1e9,
            true,
            true,
            horizon,
        )?;
        if !crate::worker::result_fresh(meta.timestamp_eof, monotonic_ns()) {
            self.latest = None;
            return Ok(());
        }
        let record = json!({"stream":"wide","session":session,"frame_id":meta.frame_id,"timestamp_eof":meta.timestamp_eof,"tracks":result["tracks"]});
        self.latest = Some(transport::start(&record)?);
        event("signalWideShadow", record)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worker::next_delay;
    const MS: u64 = 1_000_000;

    /// 60 s of the worker's loop on 20 Hz pictures, each there 20 ms after its exposure:
    /// how many road and wide ones it reads when they take this many ms.
    fn cadence(road_ms: u64, wide_ms: u64) -> (u32, u32) {
        let (mut capture, mut wide) = (CapturePolicy::default(), Wide::default());
        let (mut now, mut id, mut read) = (0, 0_u32, (0, 0));
        while now < 60_000 {
            id = (id + 1).max((now / 50) as u32);
            now = now.max(u64::from(id) * 50);
            let eof = (u64::from(id) * 50 + 1_000) * MS;
            let start = now;
            assert!(matches!(
                capture.receive(id, eof, eof + (start - u64::from(id) * 50 + 20) * MS),
                Capture::Process { reset: false, .. }
            ));
            read.0 += 1;
            now += road_ms;
            if wide.turn(true, eof) {
                read.1 += 1;
                now += wide_ms;
            }
            let rest = next_delay((now - start) as f64 / 1e3, road_ms as f64 / 1e3);
            now += (rest * 1e3).round() as u64;
        }
        read
    }
    #[test]
    fn wide_runs_at_five_hz_without_capping_the_road_camera() {
        // By day, at night, and the slowest tenth of the night's.
        for (road, wide) in [(24, 24), (28, 45), (34, 54)] {
            let (r, w) = cadence(road, wide);
            assert!((598..=1200).contains(&r), "{road} {wide}: {r}");
            assert!((299..=300).contains(&w), "{road} {wide}: {w}");
        }
    }
    #[test]
    fn only_for_the_first_car() {
        let mut wide = Wide::default();
        let turns =
            |wide: &mut Wide, first| [10, 11, 12, 13].map(|i| wide.turn(first, i * 100 * MS));
        assert_eq!(turns(&mut wide, false), [false; 4]);
        assert_eq!(turns(&mut wide, true), [true, false, true, false]);
        wide.latest = Some(json!({}));
        assert_eq!(turns(&mut wide, false), [false; 4]);
        assert!(wide.latest.is_none());
        wide.turn(true, 0);
        wide.failed = true;
        assert_eq!(turns(&mut wide, true), [false; 4]);
        assert_eq!(turns(&mut wide, false), [false; 4]);
        assert!(!wide.failed);
    }
}
