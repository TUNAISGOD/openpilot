//! Bounded local record of why commIssue or commIssueAvgFreq was raised. The
//! control loop only queues a snapshot; a full queue, a missing worker or a
//! failed write loses diagnostics and never touches events or alerts.
use super::{effects::Effects, views::Views, Controller};
use crate::state::State as ControlState;
use openpilot_messaging::{
    frequency::MovingAverage,
    state::{State, Topic},
};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, SyncSender, TrySendError},
    thread::{self, JoinHandle},
    time::{SystemTime, UNIX_EPOCH},
};

pub(crate) const PATH: &str = "/dev/shm/carrot-selfdrived-comm-issue.jsonl";
const MAX_LOG_BYTES: u64 = 512 * 1024;
/// An unchanged cause is written again at most this often.
const REPEAT_S: f64 = 1.0;
/// Changes are written at once, but a cause flapping at 100 Hz must not rotate
/// its own beginning out of the log.
const MAX_RECORDS_PER_S: u32 = 20;
const MAX_FAULT_CHARS: usize = 64;
const CONTEXT_TOPICS: [&str; 5] = [
    "deviceState",
    "managerState",
    "modelV2",
    "radarState",
    "livePose",
];
const SOURCES: usize = 3;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Cause {
    JetlinkFault,
    RadarInvalid,
    Alive,
    Frequency,
    Valid,
}

impl Cause {
    /// The emit site: its three checks exclude each other within a frame.
    fn source(self) -> usize {
        match self {
            Self::JetlinkFault => 0,
            Self::RadarInvalid => 1,
            Self::Alive | Self::Frequency | Self::Valid => 2,
        }
    }
    fn reason(self) -> &'static str {
        match self {
            Self::JetlinkFault => "jetlink_fault",
            Self::RadarInvalid => "radar_invalid",
            Self::Alive => "comm_issue_alive",
            Self::Frequency => "comm_issue_freq",
            Self::Valid => "comm_issue_valid",
        }
    }
    fn event_name(self) -> &'static str {
        match self {
            Self::Frequency => "commIssueAvgFreq",
            _ => "commIssue",
        }
    }
}

/// Services failing the same tests as `State::all_checks`, so one that
/// selfdrived ignores is never listed as a cause.
#[derive(Clone, PartialEq, Serialize)]
struct Offenders {
    invalid: Vec<&'static str>,
    not_alive: Vec<&'static str>,
    not_freq_ok: Vec<&'static str>,
}

impl Offenders {
    fn read(state: &State) -> Self {
        let names = |failed: fn(&Topic) -> bool| {
            state
                .topics()
                .iter()
                .filter(|topic| failed(topic))
                .map(|topic| topic.service.name)
                .collect()
        };
        Self {
            invalid: names(|topic| !topic.ignores_valid() && !topic.valid),
            not_alive: names(|topic| !topic.ignores_alive() && !topic.alive),
            not_freq_ok: names(|topic| topic.checks_frequency() && !topic.frequency_ok),
        }
    }
    fn topics(&self, state: &State, now: f64) -> BTreeMap<&'static str, TopicSnapshot> {
        self.not_alive
            .iter()
            .chain(&self.not_freq_ok)
            .chain(&self.invalid)
            .chain(&CONTEXT_TOPICS)
            .filter_map(|name| Some((*name, TopicSnapshot::read(state.topic(name).ok()?, now))))
            .collect()
    }
}

#[derive(Serialize)]
struct TopicSnapshot {
    seen: bool,
    valid: bool,
    alive: bool,
    freq_ok: bool,
    receive_age_ms: Option<f64>,
    avg_hz: Option<f64>,
    recent_hz: Option<f64>,
    min_hz: f64,
    max_hz: f64,
    receive_frame: i64,
}

impl TopicSnapshot {
    fn read(topic: &Topic, now: f64) -> Self {
        let hz = |average: &MovingAverage| {
            let interval = average.average();
            (interval > 0.0).then(|| rounded(1.0 / interval))
        };
        Self {
            seen: topic.seen,
            valid: topic.valid,
            alive: topic.alive,
            freq_ok: topic.frequency_ok,
            receive_age_ms: topic
                .seen
                .then(|| rounded((now - topic.receive_time) * 1000.0)),
            avg_hz: hz(&topic.tracker.average),
            recent_hz: hz(&topic.tracker.recent),
            min_hz: rounded(topic.tracker.min_frequency),
            max_hz: rounded(topic.tracker.max_frequency),
            receive_frame: topic.receive_frame,
        }
    }
}

fn rounded(value: f64) -> f64 {
    (value * 1000.0).round() / 1000.0
}

#[derive(Serialize)]
struct Record {
    mono_s: f64,
    wall_s: Option<f64>,
    frame: i64,
    reason: &'static str,
    event_name: &'static str,
    /// What a `cleared` record ends.
    #[serde(skip_serializing_if = "Option::is_none")]
    cleared_reason: Option<&'static str>,
    /// Since this emit site first raised the event without a gap.
    active_ms: f64,
    enabled: bool,
    state: ControlState,
    lagging: bool,
    model_starting_current: bool,
    jetlink_handoff_blocked: Option<bool>,
    /// The fault file as read for this frame, even when it is too old to count.
    jetlink_fault_raw: Option<String>,
    jetlink_fault_age_s: Option<f64>,
    #[serde(flatten)]
    offenders: Offenders,
    topics: BTreeMap<&'static str, TopicSnapshot>,
    /// Records the rate cap or a full queue withheld since the previous one.
    #[serde(skip_serializing_if = "Option::is_none")]
    suppressed: Option<u32>,
}

/// The last record written for an emit site that is still raising its event.
struct Active {
    cause: Cause,
    offenders: Offenders,
    fault: Option<String>,
    since: f64,
    written: f64,
}

/// Disabled until [`Controller::start_comm_diagnostics`] gives it a file.
#[derive(Default)]
pub(crate) struct CommIssueLog {
    sink: Option<SyncSender<Record>>,
    causes: [Option<Cause>; SOURCES],
    active: [Option<Active>; SOURCES],
    fault_raw: Option<String>,
    window: (f64, u32),
    suppressed: u32,
}

impl CommIssueLog {
    fn start(path: &Path) -> Self {
        let (sink, records) = mpsc::sync_channel(32);
        Self {
            sink: spawn(path.to_owned(), records).ok().map(|_| sink),
            ..Self::default()
        }
    }
    /// An emit site raised its event in the current frame.
    pub(super) fn note(&mut self, cause: Cause) {
        self.causes[cause.source()] = Some(cause);
    }
    pub(super) fn observe_fault(&mut self, raw: Option<String>) {
        self.fault_raw = raw;
    }
    fn admit(&mut self, now: f64) -> bool {
        if now - self.window.0 >= 1.0 {
            self.window = (now, 0);
        }
        self.window.1 += 1;
        self.window.1 <= MAX_RECORDS_PER_S
    }
    fn send(&mut self, record: Record) -> bool {
        let Some(sink) = &self.sink else {
            return false;
        };
        match sink.try_send(record) {
            Ok(()) => true,
            Err(TrySendError::Full(_)) => false,
            Err(TrySendError::Disconnected(_)) => {
                self.sink = None;
                false
            }
        }
    }
}

impl Controller {
    /// Keep commIssue causes in `path`, with one previous file beside it.
    pub(crate) fn start_comm_diagnostics(&mut self, path: &Path) {
        self.comm_log = CommIssueLog::start(path);
    }

    /// Runs once per frame after its events are decided and before the state
    /// machine consumes them, so `enabled` and `state` are what the event met.
    pub(super) fn record_comm_issue(
        &mut self,
        state: &State,
        lagging: bool,
        effects: &mut impl Effects,
    ) {
        let causes = std::mem::take(&mut self.comm_log.causes);
        if self.comm_log.sink.is_none()
            || (causes.iter().all(Option::is_none)
                && self.comm_log.active.iter().all(Option::is_none))
        {
            return;
        }
        let now = effects.monotonic();
        let offenders = Offenders::read(state);
        let fault: Option<String> = self
            .comm_log
            .fault_raw
            .as_ref()
            .map(|raw| raw.trim().chars().take(MAX_FAULT_CHARS).collect());
        for (source, cause) in causes.into_iter().enumerate() {
            let previous = self.comm_log.active[source].as_ref();
            // A new fault timestamp is a new fault; elsewhere it is context.
            let fault_key = fault
                .as_ref()
                .filter(|_| cause == Some(Cause::JetlinkFault));
            let (reason, event_name, cleared_reason) = match (cause, previous) {
                (None, None) => continue,
                (Some(cause), Some(last))
                    if last.cause == cause
                        && last.offenders == offenders
                        && last.fault.as_ref() == fault_key
                        && now - last.written < REPEAT_S =>
                {
                    continue
                }
                (Some(cause), _) => (cause.reason(), cause.event_name(), None),
                (None, Some(last)) => (
                    "cleared",
                    last.cause.event_name(),
                    Some(last.cause.reason()),
                ),
            };
            let since = previous.map_or(now, |last| last.since);
            let fault_key = fault_key.cloned();
            // A withheld record leaves `active` alone, so the next frame retries.
            if !self.comm_log.admit(now) {
                self.comm_log.suppressed = self.comm_log.suppressed.saturating_add(1);
                continue;
            }
            let record = Record {
                mono_s: now,
                wall_s: SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .ok()
                    .map(|elapsed| elapsed.as_secs_f64()),
                frame: state.frame(),
                reason,
                event_name,
                cleared_reason,
                active_ms: rounded((now - since) * 1000.0),
                enabled: self.enabled,
                state: self.state_machine.state,
                lagging,
                model_starting_current: self.model_starting_current,
                jetlink_handoff_blocked: Views { state }
                    .controls()
                    .ok()
                    .map(|controls| controls.get_jetlink_handoff_blocked()),
                jetlink_fault_age_s: fault
                    .as_ref()
                    .and_then(|raw| raw.parse::<f64>().ok())
                    .map(|timestamp| rounded(now - timestamp)),
                jetlink_fault_raw: fault.clone(),
                topics: offenders.topics(state, now),
                offenders: offenders.clone(),
                suppressed: (self.comm_log.suppressed > 0).then_some(self.comm_log.suppressed),
            };
            if self.comm_log.send(record) {
                self.comm_log.suppressed = 0;
                self.comm_log.active[source] = cause.map(|cause| Active {
                    cause,
                    offenders: offenders.clone(),
                    fault: fault_key,
                    since,
                    written: now,
                });
            } else {
                self.comm_log.suppressed = self.comm_log.suppressed.saturating_add(1);
            }
        }
    }
}

fn spawn(path: PathBuf, records: Receiver<Record>) -> io::Result<JoinHandle<()>> {
    thread::Builder::new()
        .name("comm-issue-log".into())
        .spawn(move || {
            yield_to_control_loop();
            let previous = path.with_extension("previous.jsonl");
            for record in records {
                if let Ok(mut line) = serde_json::to_vec(&record) {
                    line.push(b'\n');
                    let _ = append(&path, &previous, &line, MAX_LOG_BYTES);
                }
            }
        })
}

/// The thread inherits selfdrived's FIFO priority and core; a write must only
/// use time the 100 Hz loop leaves over.
fn yield_to_control_loop() {
    // SAFETY: sched_param has integer/time fields; zero is valid for GNU and musl's reserved layout.
    let settings: libc::sched_param = unsafe { std::mem::zeroed() };
    // SAFETY: the initialized sched_param remains borrowed for this synchronous call;
    // pid zero addresses only the calling thread. Failure leaves the policy as it was.
    let _ = unsafe { libc::sched_setscheduler(0, libc::SCHED_OTHER, &settings) };
}

fn append(path: &Path, previous: &Path, line: &[u8], limit: u64) -> io::Result<()> {
    let len = line.len() as u64;
    if len > limit {
        return Ok(());
    }
    if fs::metadata(path).is_ok_and(|metadata| metadata.len() > limit - len) {
        fs::rename(path, previous)?;
    }
    OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(path)?
        .write_all(line)
}

#[cfg(test)]
#[path = "comm_diagnostics_tests.rs"]
mod tests;
