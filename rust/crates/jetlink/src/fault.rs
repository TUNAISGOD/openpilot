//! Short-lived source-compatible disengagement notice after active link loss.
use crate::Error;
use openpilot_logging::{log_site, producer::Factory, record::Record as LogRecord, Fields, Value};
use serde::Serialize;
use std::{
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::Path,
    sync::mpsc::{self, SyncSender},
    thread,
};
pub fn write(path: &Path, monotonic_seconds: f64) -> Result<(), Error> {
    if !monotonic_seconds.is_finite() || monotonic_seconds < 0. {
        return Err(Error::Contract("fault timestamp"));
    }
    let parent = path.parent().ok_or(Error::Contract("fault path"))?;
    let mut staging = tempfile::NamedTempFile::new_in(parent)?;
    write!(staging, "{monotonic_seconds:.17}")?;
    staging.flush()?;
    staging.persist(path).map_err(|error| error.error)?;
    Ok(())
}

const MAX_LOG_BYTES: u64 = 512 * 1024;

/// FunctionFS syscall boundaries, on the comma's CLOCK_MONOTONIC only. The
/// reader may already be waiting when the owner submits the first write.
#[derive(Clone, Copy, Default, Serialize)]
pub(crate) struct UsbTrace {
    pub write_first_submit_ns: u64,
    pub write_first_done_ns: u64,
    pub write_last_submit_ns: u64,
    pub write_last_done_ns: u64,
    pub write_attempts: u32,
    pub write_retries: u32,
    pub write_short: u32,
    pub write_cpu_ns: u64,
    pub write_runqueue_wait_ns: Option<u64>,
    pub read_first_submit_ns: Option<u64>,
    pub read_first_ns: Option<u64>,
    pub read_done_ns: Option<u64>,
    pub read_chunks: u32,
    pub read_retries: u32,
    /// Retries of an unfinished endpoint read on disconnect or timeout.
    /// These cannot yet be attributed to a message kind or sequence.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_pending_retries: Option<u32>,
    pub read_cpu_ns: Option<u64>,
    pub read_runqueue_wait_ns: Option<u64>,
    pub owner_receive_ns: Option<u64>,
    pub owner_response_ns: Option<u64>,
}

/// The model frame thread's wait for its own RPC worker. Offsets count from the
/// frame's `started_ns`; the CPU and run-queue times are read only when late.
#[derive(Clone, Copy, Serialize)]
pub(crate) struct FrameWait {
    pub begin_us: u64,
    pub budget_us: u64,
    pub end_us: u64,
    /// `result`, `timeout`, `timeout_result` (queued as the wait expired) or `closed`.
    pub woke: &'static str,
    pub cpu_us: Option<u64>,
    pub runqueue_us: Option<u64>,
}

/// Frame-thread offsets share frame_wait's clock. Only copy these into slow
/// records, never into the RPC worker's FrameTrace.
#[derive(Clone, Copy, Default, Serialize)]
pub(crate) struct PostWait {
    pub frame_start_offset_us: Option<u64>,
    pub collect_done_us: Option<u64>,
    pub build_begin_us: Option<u64>,
    pub build_done_us: Option<u64>,
    pub serialize_begin_us: Option<u64>,
    pub serialize_done_us: Option<u64>,
    pub publish_check_us: Option<u64>,
    pub end_us: u64,
    pub cpu_us: Option<u64>,
    pub voluntary_ctxt_switches: Option<u64>,
    pub nonvoluntary_ctxt_switches: Option<u64>,
}

/// The owner's side of one answered frame, on the same clock as modeld's record.
#[derive(Clone, Copy, Serialize)]
pub(crate) struct OwnerTimes {
    pub received_ns: u64,
    pub replied_ns: u64,
    pub ipc_wait_ms: f64,
    pub exchange_ms: f64,
    pub reply_ms: f64,
    pub tail_ms: f64,
    pub loop_ms: f64,
    pub cpu_ms: f64,
    /// Reply to the next request, when that silence is what was reported.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_gap_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_frame_id: Option<u32>,
    /// Records of this kind the rate limit dropped since the previous one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suppressed: Option<u32>,
}

/// Fixed-size, monotonic timing samples shared by the owner and model workers.
/// Only stage names and numeric counters enter the local log.
#[doc(hidden)]
#[derive(Clone, Copy, Serialize)]
pub struct FrameTrace {
    frame_id: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) wire_seq: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) usb: Option<UsbTrace>,
    started_ns: u64,
    failed_ns: Option<u64>,
    stages: [Option<(&'static str, u64)>; 14],
    #[serde(skip)]
    count: usize,
    pub(crate) aux_in_flight: Option<u64>,
    pub(crate) aux_last_tx_us: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) aux_last_tx_age_ms: Option<u64>,
    pub(crate) aux_messages: u32,
    pub(crate) aux_bytes: usize,
    aux_first_receive_us: Option<u64>,
    aux_last_receive_us: Option<u64>,
    pub(crate) aux_dispatch_us: u64,
    pub(crate) aux_ack_timeout: bool,
    pub(crate) aux_deferred: bool,
    pub(crate) aux_tx: Option<(u16, usize)>,
    pub(crate) peer_us: Option<[u32; 3]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) aux_strip: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) aux_slack_us: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) peer_status: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) peer_frame_id: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) elapsed_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) infer_failures: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) frame_wait: Option<FrameWait>,
    /// When modeld gave up on this frame, and when it took the finished reply.
    #[serde(skip_serializing_if = "Option::is_none")]
    slow_at_us: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    collected_us: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) owner: Option<OwnerTimes>,
    /// Type (if its header arrived), bytes buffered, and payload bytes announced.
    pub(crate) partial_receive: Option<(Option<u16>, usize, Option<u32>)>,
}

impl FrameTrace {
    pub(crate) fn new(frame_id: u32) -> Self {
        Self {
            frame_id,
            wire_seq: None,
            usb: None,
            started_ns: crate::now_ns(),
            failed_ns: None,
            stages: [None; 14],
            count: 0,
            aux_in_flight: None,
            aux_last_tx_us: None,
            aux_last_tx_age_ms: None,
            aux_messages: 0,
            aux_bytes: 0,
            aux_first_receive_us: None,
            aux_last_receive_us: None,
            aux_dispatch_us: 0,
            aux_ack_timeout: false,
            aux_deferred: false,
            aux_tx: None,
            peer_us: None,
            aux_strip: None,
            aux_slack_us: None,
            peer_status: None,
            peer_frame_id: None,
            elapsed_ms: None,
            infer_failures: None,
            frame_wait: None,
            slow_at_us: None,
            collected_us: None,
            owner: None,
            partial_receive: None,
        }
    }

    pub(crate) fn stage(&mut self, name: &'static str) {
        if let Some(slot) = self.stages.get_mut(self.count) {
            *slot = Some((name, (crate::now_ns() - self.started_ns) / 1_000));
            self.count += 1;
        }
    }

    pub(crate) fn aux_received(&mut self, bytes: usize) {
        let us = (crate::now_ns() - self.started_ns) / 1_000;
        self.aux_first_receive_us.get_or_insert(us);
        self.aux_last_receive_us = Some(us);
        self.aux_messages += 1;
        self.aux_bytes += bytes;
    }

    pub(crate) fn peer_reply(&mut self, frame: u32, status: u32) {
        self.peer_frame_id = Some(frame);
        self.peer_status = Some(status);
        self.elapsed_ms = Some((crate::now_ns() - self.started_ns) as f64 / 1e6);
        if status != 0 {
            self.mark_failed();
        }
    }

    pub(crate) fn frame_id(&self) -> u32 {
        self.frame_id
    }

    pub(crate) fn elapsed_us(&self) -> u64 {
        crate::now_ns().saturating_sub(self.started_ns) / 1_000
    }

    /// The finished RPC of a frame already reported as `primary_slow`.
    pub(crate) fn slow_done(mut self, wait: Option<FrameWait>, slow_at_us: u64) -> Self {
        self.frame_wait = wait;
        self.slow_at_us = Some(slow_at_us);
        self.collected_us = Some(self.elapsed_us());
        self
    }

    pub(crate) fn mark_failed(&mut self) {
        self.failed_ns.get_or_insert_with(crate::now_ns);
    }

    pub(crate) fn context(&self) -> Fields {
        let mut context = Fields::new();
        context.insert("frame_id".into(), Value::Integer(self.frame_id.into()));
        if let Some(seq) = self.wire_seq {
            context.insert("wire_seq".into(), Value::Integer(seq.into()));
        }
        if let Some(usb) = &self.usb {
            // Share a numeric schema with the local diagnostic record.
            if let Some(value) = serde_json::to_value(usb)
                .ok()
                .and_then(|v| Value::from_json(v).ok())
            {
                context.insert("usb".into(), value);
            }
            context.insert("started_ns".into(), Value::Integer(self.started_ns.into()));
            context.insert(
                "aux_messages".into(),
                Value::Integer(self.aux_messages.into()),
            );
            context.insert(
                "aux_dispatch_us".into(),
                Value::Integer(self.aux_dispatch_us.into()),
            );
        }
        context
    }
}

#[derive(Serialize)]
pub(crate) struct Disconnect {
    pub reason: &'static str,
    pub phase: &'static str,
    pub errno: Option<i32>,
    pub generation: String,
    pub uptime_ns: u64,
    pub last_frame_id: Option<u32>,
    pub last_wire_seq: Option<u32>,
    pub last_peer_status: Option<u32>,
    pub parked: bool,
    pub onroad: Option<bool>,
    #[serde(flatten)]
    pub hello: Option<HelloFailure>,
}

/// How far a connection got before it was ready. Only names compiled into this
/// binary and counters: never a peer's own text.
#[doc(hidden)]
#[derive(Clone, Copy, Default)]
pub struct HelloTrace {
    step: Option<&'static str>,
    step_ns: u64,
    /// Which of several exits shares the same error text.
    pub(crate) note: Option<&'static str>,
    pub(crate) engine_state: Option<&'static str>,
    pub(crate) peer_status: Option<u32>,
    pub(crate) partial: Option<(Option<u16>, usize, Option<u32>)>,
    messages: u32,
    bytes: u64,
}

impl HelloTrace {
    pub(crate) fn step(&mut self, name: &'static str) {
        self.step = Some(name);
        self.step_ns = crate::now_ns();
        self.note = None;
    }

    pub(crate) fn received(&mut self, payload: usize) {
        self.messages = self.messages.saturating_add(1);
        self.bytes = self
            .bytes
            .saturating_add((crate::wire::HEADER_SIZE + payload) as u64);
    }

    pub(crate) fn failure(
        &self,
        error: Option<&Error>,
        [started_ns, ended_ns]: [u64; 2],
        attempt: u32,
    ) -> HelloFailure {
        fn check(error: &Error) -> Option<&'static str> {
            match error {
                Error::Contract(name) => Some(name),
                Error::StripPreload(error) => check(error),
                _ => None,
            }
        }
        HelloFailure {
            detail: error
                .and_then(check)
                .or(self.note)
                .or(self.step)
                .unwrap_or("connect"),
            step: self.step,
            note: self.note,
            step_ms: self
                .step
                .map(|_| ended_ns.saturating_sub(self.step_ns) / 1_000_000),
            phase_ms: ended_ns.saturating_sub(started_ns) / 1_000_000,
            attempt,
            engine_state: self.engine_state,
            hello_peer_status: self.peer_status,
            rx_messages: self.messages,
            rx_bytes: self.bytes,
            rx_partial: self.partial,
        }
    }
}

#[derive(Serialize)]
pub(crate) struct HelloFailure {
    /// The contract check that refused, else the exit or step it stopped at.
    detail: &'static str,
    step: Option<&'static str>,
    note: Option<&'static str>,
    step_ms: Option<u64>,
    phase_ms: u64,
    /// Connections tried since the last one that became ready, this one included.
    attempt: u32,
    engine_state: Option<&'static str>,
    hello_peer_status: Option<u32>,
    /// Whole messages, then the unfinished one: kind, buffered and announced bytes.
    rx_messages: u32,
    rx_bytes: u64,
    rx_partial: Option<(Option<u16>, usize, Option<u32>)>,
}

#[derive(Serialize)]
struct Record {
    at_ns: u64,
    outcome: &'static str,
    error: Option<&'static str>,
    #[serde(flatten)]
    frame: Option<FrameTrace>,
    #[serde(skip_serializing_if = "Option::is_none")]
    post_wait: Option<PostWait>,
    #[serde(flatten)]
    disconnect: Option<Disconnect>,
}

impl Record {
    // A disconnect can end an interval before runtimeTiming publishes its
    // peak. Mirror slow/failed USB frames from the bounded diagnostic worker.
    fn usb_event(&self) -> Option<LogRecord> {
        if self.frame.is_some_and(|f| f.wire_seq.is_none()) || self.outcome == "aux_deferred" {
            return None;
        }
        let Value::Object(mut fields) = Value::from_json(serde_json::to_value(self).ok()?).ok()?
        else {
            return None;
        };
        // The logging API interprets any top-level "error" as an error log.
        fields.shift_remove("error");
        if let Some(kind) = self.error {
            fields.insert("error_kind".into(), Value::Text(kind.into()));
        }
        let name = if self.disconnect.is_some() {
            "jetlinkOwnerDisconnect"
        } else {
            "jetlinkUsbFrame"
        };
        LogRecord::event(name, Vec::new(), fields).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_peak_preserves_the_same_usb_frame_as_the_local_record() {
        use openpilot_logging::{diagnostics::Diagnostics as Timing, Number};

        let mut diagnostics =
            Timing::new("jetlinkd", 1.0, 0.0, None, None, 7).with_peak_metric("usb_exchange_ms");
        let mut slow = FrameTrace::new(123);
        slow.wire_seq = Some(789);
        slow.usb = Some(UsbTrace {
            write_first_submit_ns: 9_007_199_254_740_993,
            read_done_ns: Some(9_007_199_310_740_993),
            ..UsbTrace::default()
        });
        let metrics = |ms| [("usb_exchange_ms".to_owned(), Number::Float(ms))];
        assert!(diagnostics
            .record_with(metrics(56.), slow.context(), || 0.4, || None)
            .unwrap()
            .is_none());
        let event = diagnostics
            .record_with(
                metrics(30.),
                FrameTrace::new(124).context(),
                || 1.1,
                || None,
            )
            .unwrap()
            .unwrap();
        let json: serde_json::Value = serde_json::from_str(&event.to_json().unwrap()).unwrap();
        let peak = &json["peak_sample"]["context"];
        assert_eq!(json["frame_id"], 124);
        assert_eq!(peak["frame_id"], 123);
        assert_eq!(peak["wire_seq"], 789);
        assert_eq!(peak["usb"], serde_json::to_value(slow).unwrap()["usb"]);
        assert!(peak["usb"]["read_runqueue_wait_ns"].is_null());
    }

    #[test]
    fn a_full_local_diagnostic_queue_leaves_inference_free_and_omits_peer_text() {
        let (tx, rx) = mpsc::sync_channel(1);
        let diagnostics = Diagnostics(Some(tx));
        let mut trace = FrameTrace::new(12861);
        trace.wire_seq = Some(77);
        trace.usb = Some(UsbTrace::default());
        trace.stage("usb_receive");
        trace.aux_received(1234);
        diagnostics.record(
            trace,
            "primary_failed",
            Some(&Error::Peer("untrusted detail".into())),
        );
        diagnostics.record(trace, "primary_failed", Some(&Error::Deadline));
        let local = rx.try_recv().unwrap();
        let Value::Object(message) = local.usb_event().unwrap().message else {
            panic!("missing USB event");
        };
        assert_eq!(message["event"], Value::Text("jetlinkUsbFrame".into()));
        assert_eq!(message["wire_seq"], Value::Integer(77));
        assert_eq!(message["error_kind"], Value::Text("peer".into()));
        assert!(!message.to_json().unwrap().contains("untrusted detail"));
        let event = serde_json::to_value(local).unwrap();
        assert_eq!(event["frame_id"], 12861);
        assert_eq!(event["stages"][0][0], "usb_receive");
        assert_eq!(event["aux_bytes"], 1234);
        assert!(event["aux_first_receive_us"].as_u64().is_some());
        assert_eq!(event["error"], "peer");
        assert!(!event.to_string().contains("untrusted detail"));
        assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
        drop(rx);
        diagnostics.record(trace, "primary_slow", None);
    }

    #[test]
    fn hello_failure_names_the_check_or_the_step_and_never_the_peers_text() {
        let mut trace = HelloTrace {
            step_ns: 10_000_000_000,
            ..HelloTrace::default()
        };
        let at = |trace: &HelloTrace, error: &Error| {
            let ended = trace.step_ns + 3_000_000;
            let span = [ended - 8_099_098_069, ended];
            serde_json::to_value(trace.failure(Some(error), span, 3)).unwrap()
        };
        assert_eq!(at(&trace, &Error::Closed)["detail"], "connect");
        trace.step("hello_reply");
        trace.partial = Some((None, 17, None));
        let silent = at(&trace, &Error::Deadline);
        assert_eq!(silent["detail"], "hello_reply");
        assert_eq!(silent["phase_ms"], 8099);
        assert_eq!(silent["step_ms"], 3);
        assert_eq!(silent["attempt"], 3);
        assert_eq!(silent["rx_messages"], 0);
        assert_eq!(silent["rx_bytes"], 0);
        assert_eq!(silent["rx_partial"], serde_json::json!([null, 17, null]));
        trace.received(100);
        trace.step("engine_prepare");
        trace.note = Some("engine_error_message");
        let named = at(&trace, &Error::Contract("orin_engine_error"));
        assert_eq!(named["detail"], "orin_engine_error");
        assert_eq!(named["note"], "engine_error_message");
        assert_eq!(named["rx_bytes"], 132);
        let strip = Error::StripPreload(Box::new(Error::Contract("peer error")));
        assert_eq!(at(&trace, &strip)["detail"], "peer error");
        // A new step cannot inherit the previous step's exit.
        trace.step("warmup");
        let peer = at(&trace, &Error::Peer("untrusted detail".into()));
        assert_eq!(peer["detail"], "warmup");
        assert!(!peer.to_string().contains("untrusted"));
    }

    #[test]
    fn an_unwritable_log_never_blocks_or_fails_the_caller() {
        let dir = tempfile::tempdir().unwrap();
        // The log path is a directory: every append and rename fails.
        fs::create_dir(dir.path().join("log.jsonl")).unwrap();
        let diagnostics = Diagnostics::start(&dir.path().join("socket"), "log.jsonl");
        let started = std::time::Instant::now();
        for frame in 0..1000 {
            let trace = FrameTrace::new(frame).slow_done(None, 72_600);
            diagnostics.record(trace, "primary_slow_done", None);
        }
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
        Diagnostics(None).record(FrameTrace::new(1), "primary_slow_done", None);
    }
}

fn error_kind(error: &Error) -> &'static str {
    match error {
        Error::Deadline | Error::SlowFrame => "deadline",
        Error::StripPreload(error) => error_kind(error),
        Error::Closed => "closed",
        Error::Io(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
            ) =>
        {
            "io_timeout"
        }
        Error::Io(_) => "io",
        Error::Contract(_) => "contract",
        Error::Peer(_) => "peer",
        Error::R2InferFailed => "infer_failed",
        Error::Json(_) => "json",
        Error::Parse(_) => "parse",
        Error::Native(_) => "native",
    }
}

#[derive(Clone)]
pub(crate) struct Diagnostics(Option<SyncSender<Record>>);

impl Diagnostics {
    pub(crate) fn start(socket: &Path, name: &str) -> Self {
        let (tx, rx) = mpsc::sync_channel::<Record>(32);
        let path = socket.with_file_name(name);
        let previous = path.with_extension("previous.jsonl");
        let worker = thread::Builder::new()
            .name("jetlink-diagnostics".into())
            .spawn(move || {
                let mut logger = Factory::for_runtime().ok().map(|factory| factory.logger());
                for event in rx {
                    if let (Some(logger), Some(record)) = (&mut logger, event.usb_event()) {
                        let _ = logger.emit(log_site!(), record);
                    }
                    let Ok(mut bytes) = serde_json::to_vec(&event) else {
                        continue;
                    };
                    bytes.push(b'\n');
                    let len = bytes.len() as u64;
                    if len > MAX_LOG_BYTES
                        || (fs::metadata(&path)
                            .is_ok_and(|metadata| metadata.len() > MAX_LOG_BYTES - len)
                            && fs::rename(&path, &previous).is_err())
                    {
                        continue;
                    }
                    if let Ok(mut file) = OpenOptions::new()
                        .append(true)
                        .create(true)
                        .mode(0o600)
                        .open(&path)
                    {
                        let _ = file.write_all(&bytes);
                    }
                }
            });
        Self(worker.ok().map(|_| tx))
    }

    pub(crate) fn disconnect(&self, event: Disconnect, error: Option<&Error>) {
        if let Some(tx) = &self.0 {
            let _ = tx.try_send(Record {
                at_ns: crate::now_ns(),
                outcome: "disconnect",
                error: error.map(error_kind),
                frame: None,
                post_wait: None,
                disconnect: Some(event),
            });
        }
    }

    pub(crate) fn record(&self, trace: FrameTrace, outcome: &'static str, error: Option<&Error>) {
        self.record_with_post_wait(trace, outcome, error, None);
    }

    pub(crate) fn record_with_post_wait(
        &self,
        mut trace: FrameTrace,
        outcome: &'static str,
        error: Option<&Error>,
        post_wait: Option<PostWait>,
    ) {
        if let Some(tx) = &self.0 {
            if error.is_some() {
                trace.mark_failed();
            }
            // Even a deadline or broken IPC during delivery cannot hide the
            // complete failure header already received on the wire.
            let outcome = match trace.peer_status {
                Some(3) => "infer_failed",
                Some(code) if code != 0 => "peer_status",
                _ => outcome,
            };
            let _ = tx.try_send(Record {
                at_ns: crate::now_ns(),
                outcome,
                error: error.map(error_kind),
                frame: Some(trace),
                post_wait,
                disconnect: None,
            });
        }
    }
}
