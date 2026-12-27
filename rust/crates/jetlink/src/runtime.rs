//! Single RPC worker at the frame thread's priority; native execution stays on
//! the frame thread.
use crate::{
    adapter::Adapter,
    contract,
    fault::{Diagnostics, FrameTrace, FrameWait, PostWait},
    ffs::ThreadTime,
    px420_wire::{Profile as Grid8, Scene},
    rpc::ProxyClient,
    transition::{ControlState, Decision, Outcome, Phase, Source, Transition},
    Deadline, Error,
};
use openpilot_modeld::prediction::DrivingPrediction;
use std::{
    net::Shutdown,
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, SyncSender, TryRecvError},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

struct Model {
    client: ProxyClient,
    adapter: Adapter,
    /// Every stage of the last RPC. It returns with the model, so the frame
    /// thread can still report a reply it had stopped waiting for.
    rpc: FrameTrace,
}
enum Work {
    Connect(PathBuf),
    // One reply channel per render request. A cancelled warp drops its
    // receiver, so the next frame can never pick up this map by mistake.
    ReadNoo(SyncSender<Option<openpilot_mapsd::output::Map>>),
    Infer {
        model: Box<Model>,
        warped: Option<Vec<u8>>,
        packed: Vec<f32>,
        frame: u32,
        source_sof: u64,
        deadline: Deadline,
        started: Instant,
        /// When the frame thread handed the warped frame to the worker.
        prepared: Instant,
        trace: FrameTrace,
    },
}
/// Where one peer frame spent its time, in the order it happened: camera warp
/// and input packing on the frame thread, the wait for the RPC worker, the
/// request/reply with the daemon (USB and the peer's inference), and parsing.
/// carrot's model.py reports the same split for a slow frame.
#[derive(Clone, Copy, Debug)]
struct Stages {
    warp: Duration,
    handoff: Duration,
    roundtrip: Duration,
    parse: Duration,
}
impl Stages {
    fn total(&self) -> Duration {
        self.warp + self.handoff + self.roundtrip + self.parse
    }
}
fn slow_frame_line(frame: u32, stages: &Stages) -> String {
    let ms = |duration: Duration| duration.as_secs_f64() * 1000.0;
    format!(
        "Jetlink slow frame {frame}: {:.1} ms; warp {:.1}, handoff {:.1}, roundtrip {:.1}, parse {:.1}",
        ms(stages.total()),
        ms(stages.warp),
        ms(stages.handoff),
        ms(stages.roundtrip),
        ms(stages.parse),
    )
}
enum Complete {
    Connected(Box<Model>),
    Inferred {
        model: Box<Model>,
        output: Result<Box<DrivingPrediction>, Error>,
        frame: u32,
        completed_ns: u64,
        stages: Stages,
    },
}
struct Usage {
    cpu_us: u64,
    voluntary: u64,
    involuntary: u64,
}

impl Usage {
    fn sample() -> Option<Self> {
        let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
        // SAFETY: getrusage initializes the supplied rusage on success.
        let usage = unsafe {
            if libc::getrusage(libc::RUSAGE_THREAD, usage.as_mut_ptr()) != 0 {
                return None;
            }
            usage.assume_init()
        };
        let micros = |t: libc::timeval| t.tv_sec as u64 * 1_000_000 + t.tv_usec as u64;
        Some(Self {
            cpu_us: micros(usage.ru_utime) + micros(usage.ru_stime),
            voluntary: usage.ru_nvcsw as u64,
            involuntary: usage.ru_nivcsw as u64,
        })
    }
}

/// A frame reported as `primary_slow` whose reply is not reported yet.
struct SlowFrame {
    frame: u32,
    wait: Option<FrameWait>,
    post_wait: Option<PostWait>,
    at_us: u64,
}
struct PendingFrame {
    frame: u32,
    source: Source,
    deadline: Deadline,
    handed_off: bool,
    trace: FrameTrace,
}
impl PendingFrame {
    fn standby_deadline(&self) -> Deadline {
        Deadline(
            self.deadline
                .0
                .saturating_sub(FRAME_BUDGET_NS - STANDBY_WAIT_NS),
        )
    }
}
#[derive(Clone, Debug)]
pub struct Status {
    pub decision: Decision,
    pub handoff_mono_time: u64,
    pub delay_mono_time: u64,
    pub generation: String,
    pub frame: u32,
    pub execution_ms: f64,
    pub validated: bool,
    pub link_warning: Option<LinkWarning>,
    pub lane_audit: Option<[f32; 7]>,
    pub parallax: Option<crate::parallax::Action>,
}
#[derive(Clone, Copy, Debug, serde::Serialize)]
pub struct LinkWarning {
    pub kind: &'static str,
    pub observed_at: f64,
    pub frame_id: u32,
    /// Elapsed time for this frame only. A lost RPC has no completed measurement.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub execution_ms: Option<f64>,
}

pub const LINK_WARNING_SECS: f64 = 2.0;
pub struct FrameInput {
    pub controls: ControlState,
    pub frame: u32,
    pub source_sof: u64,
    pub prepare_only: bool,
    pub camera_ready: bool,
    /// Local history boundary only. Observation mode alone cannot distinguish R from P.
    pub reverse: bool,
    pub desire: [f32; 8],
    pub traffic: [f32; 2],
    pub action: [f32; 2],
    /// N16 `navigation` (zeros without a route); ignored by other graphs.
    pub navigation: [f32; crate::model_spec::NAVIGATION_FLOATS],
    pub navigation_mode: i64,
    /// NOO's independent speed and the current navRoute.carrotRouteId.
    pub speed: f32,
    pub route_id: u64,
    /// Reject renders made before the current geometry/owner became active.
    pub route_changed_ns: u64,
}
/// Hard limit for a peer frame and the normal wait without a ready standby.
/// Carrot uses the same client timeout (link.py `timeout=.15`).
pub const FRAME_BUDGET_NS: u64 = 150_000_000;
/// Limit the wait to one frame period when the internal output is ready.
const STANDBY_WAIT_NS: u64 = 50_000_000;
/// A shadow frame slower than this does not qualify the peer for joining.
pub const PROBE_BUDGET: Duration = Duration::from_millis(100);
/// A warm join (JetlinkJoinDriving) needs this many shadow frames in a row
/// answered within a frame period (2 s): a later answer skips the next frame
/// and the peer's history runs unevenly.
pub const WARM_JOIN_FRAMES: u32 = 40;
pub const WARM_FRAME: Duration = Duration::from_millis(50);

/// The peer's frame times over the last two seconds, judged against the
/// comma's 20 Hz. A recurrent graph (N16, Cinque Terre V3) steps its own
/// history once per frame it is sent; a phone that answers in 70 ms (N16 on a
/// Legion Y700's GPU) drops every third camera frame behind it, the graph
/// sees time run unevenly, and its path swung left and right in the car. Too
/// slow on average, the internal model drives and the peer only shadows;
/// it joins again at the usual gate (stopped, or the driver steering) once
/// it is fast again. One slow frame changes nothing.
#[derive(Default)]
pub struct SpeedGate {
    recent: std::collections::VecDeque<f64>,
}
impl SpeedGate {
    /// Joining needs this many frames averaging at most `JOIN_MEAN_MS`.
    pub const JOIN_FRAMES: usize = 20;
    pub const JOIN_MEAN_MS: f64 = 48.0;
    /// Driving, an average over this many frames above `LEAVE_MEAN_MS` leaves.
    pub const LEAVE_FRAMES: usize = 40;
    pub const LEAVE_MEAN_MS: f64 = 52.0;
    pub fn clear(&mut self) {
        self.recent.clear();
    }
    pub fn record(&mut self, ms: f64) {
        if self.recent.len() == Self::LEAVE_FRAMES {
            self.recent.pop_front();
        }
        self.recent.push_back(ms);
    }
    fn mean(&self, frames: usize) -> Option<f64> {
        (self.recent.len() >= frames)
            .then(|| self.recent.iter().rev().take(frames).sum::<f64>() / frames as f64)
    }
    pub fn may_join(&self) -> bool {
        self.mean(Self::JOIN_FRAMES)
            .is_some_and(|mean| mean <= Self::JOIN_MEAN_MS)
    }
    /// The average that makes the driving peer leave, if it is that slow.
    pub fn too_slow(&self) -> Option<f64> {
        self.mean(Self::LEAVE_FRAMES)
            .filter(|mean| *mean > Self::LEAVE_MEAN_MS)
    }
}

pub struct Runtime {
    work: Option<SyncSender<Work>>,
    results: Receiver<Result<Complete, Error>>,
    worker: Option<JoinHandle<()>>,
    identity: Option<contract::Identity>,
    jetson_peer: bool,
    selected_sha: String,
    grid8: Option<(Grid8, u64)>,
    grid8_current: bool,
    r2_reverse: bool,
    abandoned: bool,
    path: PathBuf,
    transition: Transition,
    model: Option<Box<Model>>,
    pending: Option<PendingFrame>,
    connecting: bool,
    cancel: Option<UnixStream>,
    retry_at: Instant,
    /// Local outputs produced so far; a cold first execution precedes any join.
    small_runs: u32,
    controls: ControlState,
    deadline: Deadline,
    started: Instant,
    slow_logged: Option<Instant>,
    late_streak: u32,
    /// A shadow frame (sent while the internal model is published) answered
    /// within `PROBE_BUDGET` since the last loss. Joining waits for it, so a
    /// peer that stopped answering never blocks the frame thread.
    probe_passed: bool,
    /// Shadow frames in a row answered within WARM_FRAME.
    shadow_streak: u32,
    /// The connected graph takes N16 navigation inputs.
    navigation_model: bool,
    speed: SpeedGate,
    /// Stage times of the peer frame collected since the last `begin`.
    last_stages: Option<Stages>,
    frame: u32,
    trace: FrameTrace,
    slow: Option<SlowFrame>,
    post_wait: Option<PostWait>,
    usage_before: Option<Usage>,
    diagnostics: Diagnostics,
    pub status: Status,
    pub detail: String,
}
impl Runtime {
    /// Construct before assigning the realtime frame thread's scheduler/affinity.
    pub fn new(path: &Path) -> Result<Self, Error> {
        let (work_tx, work_rx) = mpsc::sync_channel::<Work>(1);
        let (result_tx, results) = mpsc::sync_channel(1);
        let diagnostics = Diagnostics::start(path, "carrot-jetlink-model-diagnostics.jsonl");
        let worker_diagnostics = diagnostics.clone();
        let worker = thread::Builder::new()
            .name("jetlink-rpc".into())
            .spawn(move || {
                crate::platform::frame_worker();
                while let Ok(work) = work_rx.recv() {
                    if let Some(result) = execute(work, &worker_diagnostics).transpose() {
                        if result_tx.send(result).is_err() {
                            break;
                        }
                    }
                }
            })?;
        let now = Instant::now();
        Ok(Self {
            work: Some(work_tx),
            results,
            worker: Some(worker),
            identity: None,
            jetson_peer: false,
            selected_sha: contract::SHA256.into(),
            grid8: None,
            grid8_current: false,
            r2_reverse: false,
            abandoned: false,
            path: path.to_owned(),
            transition: Transition::default(),
            model: None,
            pending: None,
            connecting: false,
            cancel: None,
            retry_at: now,
            small_runs: 0,
            controls: ControlState {
                join_allowed: false,
                warm_join: false,
            },
            deadline: Deadline(0),
            started: now,
            slow_logged: None,
            late_streak: 0,
            probe_passed: false,
            shadow_streak: 0,
            navigation_model: false,
            speed: SpeedGate::default(),
            last_stages: None,
            frame: 0,
            trace: FrameTrace::new(0),
            slow: None,
            post_wait: None,
            usage_before: None,
            diagnostics,
            status: Status {
                decision: Decision {
                    source: Source::Native,
                    phase: Phase::Off,
                    loss_latched: false,
                    reset_required: false,
                },
                generation: String::new(),
                handoff_mono_time: 0,
                delay_mono_time: 0,
                frame: 0,
                execution_ms: 0.0,
                validated: false,
                link_warning: None,
                lane_audit: None,
                parallax: None,
            },
            detail: String::new(),
        })
    }
    fn send(&self, work: Work) -> Result<(), Error> {
        self.work
            .as_ref()
            .ok_or(Error::Closed)?
            .try_send(work)
            .map_err(|_| Error::Contract("RPC worker busy or stopped"))
    }
    fn cancel(&mut self) {
        if let Some(stream) = self.cancel.take() {
            if let Err(error) = stream.shutdown(Shutdown::Both) {
                if error.kind() != std::io::ErrorKind::NotConnected {
                    eprintln!("jetlink cancellation: {error}");
                }
            }
        }
    }
    fn retire(&mut self, error: impl std::fmt::Display) {
        self.status.lane_audit = None;
        self.status.parallax = None;
        self.status.validated = false;
        self.grid8_current = false;
        let active = self.status.decision.source == Source::Jetlink;
        let active_frame = self
            .pending
            .as_ref()
            .filter(|pending| pending.source == Source::Jetlink && (active || pending.handed_off))
            .map(|pending| pending.frame)
            .or_else(|| active.then_some(self.frame));
        if let Some(frame) = active_frame {
            self.status.handoff_mono_time = crate::now_ns();
            self.warn_link("unstable", frame, None);
            let fault = self.path.with_file_name("carrot-jetlink-fault");
            if let Err(error) = crate::fault::write(&fault, crate::now_ns() as f64 * 1e-9) {
                eprintln!("could not persist active Jetlink fault: {error}");
            }
        }
        self.detail = error.to_string().chars().take(240).collect();
        self.probe_passed = false;
        self.late_streak = 0;
        self.shadow_streak = 0;
        self.speed.clear();
        self.status.decision = self.transition.update(false, self.controls, Outcome::Lost);
    }
    fn retry_delay(&self) -> Duration {
        // Only poll the local owner socket. Its USB reconnect/backoff is
        // independent and a newly ready Jetson must qualify from fresh data.
        if self.jetson_peer {
            Duration::from_millis(250)
        } else {
            Duration::from_secs(5)
        }
    }
    fn lost(&mut self, error: impl std::fmt::Display) {
        if self.status.decision.source == Source::Native && self.pending.is_none() {
            // No active handoff to attribute. Do not keep refreshing an
            // idle, disconnected owner's generation and latency in the HUD.
            self.status.generation.clear();
            self.status.frame = 0;
            self.status.execution_ms = 0.;
        }
        self.retire(error);
        if self.grid8.take().is_some() {
            self.navigation_model = false;
        }
        self.cancel();
        self.model = None;
        self.identity = None;
        self.abandoned = true;
        self.retry_at = Instant::now() + self.retry_delay();
        // A cancelled worker is drained before any new work is submitted.
    }
    fn retire_r2_frame(&mut self) {
        self.reject_r2_frame(Error::SlowFrame);
    }
    fn reject_r2_frame(&mut self, error: Error) {
        // Keep active-loss notification and the supervisor's disengagement
        // fault. Only the local RPC and the USB owner survive this handoff.
        if self.status.decision.source == Source::Jetlink && matches!(error, Error::SlowFrame) {
            self.status.delay_mono_time = crate::now_ns();
            let post_wait = self.post_wait.map(|mut timing| {
                timing.end_us = self.trace.elapsed_us();
                if let Some((before, after)) = self.usage_before.as_ref().zip(Usage::sample()) {
                    timing.cpu_us = after.cpu_us.checked_sub(before.cpu_us);
                    timing.voluntary_ctxt_switches = after.voluntary.checked_sub(before.voluntary);
                    timing.nonvoluntary_ctxt_switches =
                        after.involuntary.checked_sub(before.involuntary);
                }
                timing
            });
            self.diagnostics
                .record_with_post_wait(self.trace, "primary_slow", None, post_wait);
            self.slow = Some(SlowFrame {
                frame: self.frame,
                wait: self.trace.frame_wait,
                post_wait,
                at_us: self.trace.elapsed_us(),
            });
        }
        self.retire(error);
        if let Some(pending) = self.pending.as_mut() {
            pending.handed_off = true;
        }
        if let Some(model) = self.model.as_mut() {
            model.adapter.reset();
        }
        self.slow_done();
    }
    /// `primary_slow` is written while the RPC is still out, so it cannot say
    /// where the time went. Follow it once with the finished stages. A failed
    /// RPC is already reported by the worker, with the same stages.
    fn slow_done(&mut self) {
        let Some(rpc) = self.model.as_ref().map(|model| model.rpc) else {
            return;
        };
        if let Some(slow) = self.slow.take_if(|slow| slow.frame == rpc.frame_id()) {
            if rpc.peer_status == Some(0) {
                self.diagnostics.record_with_post_wait(
                    rpc.slow_done(slow.wait, slow.at_us),
                    "primary_slow_done",
                    None,
                    slow.post_wait,
                );
            }
        }
    }
    fn warn_link(&mut self, kind: &'static str, frame_id: u32, execution_ms: Option<f64>) {
        self.status.link_warning = Some(LinkWarning {
            kind,
            observed_at: crate::now_ns() as f64 * 1e-9,
            frame_id,
            execution_ms,
        });
    }
    fn collect(
        &mut self,
        result: Result<Complete, Error>,
        standby: bool,
    ) -> Option<DrivingPrediction> {
        let output = if self.abandoned {
            self.abandoned = false;
            None
        } else {
            self.collect_live(result, standby)
        };
        self.pending = None;
        self.connecting = false;
        output
    }
    fn collect_live(
        &mut self,
        result: Result<Complete, Error>,
        standby: bool,
    ) -> Option<DrivingPrediction> {
        match result {
            Ok(Complete::Connected(_)) if !self.connecting => {
                self.frame_failed(Error::Contract("Unexpected Jetlink connection result"));
                None
            }
            Ok(Complete::Connected(model)) => {
                // A fast socket reconnect must not shorten or renew the HUD
                // warning. Its original timestamp determines the expiry.
                self.r2_reverse = false;
                self.status.delay_mono_time = 0;
                self.status.frame = 0;
                self.status.execution_ms = 0.;
                self.jetson_peer = model.client.jetson_peer;
                self.status.generation = crate::rpc::encode_generation(model.client.generation);
                self.identity = Some(model.client.identity.clone());
                self.selected_sha = model.client.session.spec.sha256.clone();
                // A new modeld socket can reuse a USB owner generation. Give
                // each accepted connection its own nonzero receipt number.
                self.grid8 = model
                    .client
                    .session
                    .grid8
                    .map(|p| (p, crate::now_ns().max(1)));
                self.grid8_current = false;
                self.navigation_model = model.client.session.spec.navigation()
                    || self.grid8_profile().is_some_and(Grid8::noo);
                self.speed.clear();
                match model.client.cancel_handle() {
                    Ok(handle) => self.cancel = Some(handle),
                    Err(error) => {
                        self.lost(error);
                        return None;
                    }
                }
                self.model = Some(model);
                self.detail.clear();
                None
            }
            Ok(Complete::Inferred {
                mut model,
                output,
                frame,
                completed_ns,
                stages,
            }) => {
                let Some(pending) = self
                    .pending
                    .as_ref()
                    .filter(|pending| pending.frame == frame && completed_ns <= pending.deadline.0)
                else {
                    self.pending_trace().stage("frame_deadline_or_identity");
                    self.frame_failed(Error::Deadline);
                    return None;
                };
                let elapsed = stages.total();
                let sent_by = pending.source;
                let late_standby = standby && completed_ns > pending.standby_deadline().0;
                let discard = pending.handed_off || late_standby;
                let on_time = self.started.elapsed() < WARM_FRAME;
                if self.grid8_profile() == Some(Grid8::NooV8R2)
                    && (discard
                        || output.is_err()
                        || elapsed >= WARM_FRAME
                        || (sent_by == Source::Jetlink && !on_time))
                {
                    model.adapter.reset();
                    self.model = Some(model);
                    if !pending.handed_off {
                        self.reject_r2_frame(output.err().unwrap_or(Error::SlowFrame));
                    } else if let Err(Error::R2InferFailed) = output {
                        // The 50 ms handoff predated this more specific reply.
                        // Preserve the original handoff time and fault latch.
                        self.detail = Error::R2InferFailed.to_string();
                    }
                    self.slow_done();
                    return None;
                }
                // A retired r2 reply can leave this same RPC connected. Only
                // a matched, usable result can clear its diagnostic.
                if self.grid8_profile() == Some(Grid8::NooV8R2) {
                    self.detail.clear();
                }
                if late_standby {
                    self.handoff_to_standby();
                } else if !discard
                    && self.jetson_peer
                    && sent_by == Source::Jetlink
                    && elapsed >= WARM_FRAME
                {
                    // Carry a single event across publications. A late reply
                    // drained after a handoff must not start another phrase.
                    self.status.delay_mono_time = completed_ns;
                }
                self.last_stages = Some(stages);
                // A response can arrive after a later iteration switched to
                // internal. Only work sent as shadow can qualify a new join.
                if sent_by == self.status.decision.source {
                    self.speed.record(elapsed.as_secs_f64() * 1000.0);
                    if sent_by == Source::Native {
                        self.probe_passed = elapsed <= PROBE_BUDGET && self.speed.may_join();
                        self.shadow_streak = if elapsed <= WARM_FRAME {
                            self.shadow_streak.saturating_add(1)
                        } else {
                            0
                        };
                    } else if let Some(mean) = self.speed.too_slow() {
                        // Leaves at the next `begin`; the link stays up.
                        self.probe_passed = false;
                        self.detail = format!(
                            "Jetlink frames average {mean:.0} ms, over the {} ms a 20 Hz frame allows; the internal model drives",
                            SpeedGate::LEAVE_MEAN_MS
                        );
                        eprintln!("{}", self.detail);
                    }
                }
                self.status.execution_ms = elapsed.as_secs_f64() * 1000.0;
                if elapsed > WARM_FRAME && sent_by == Source::Jetlink {
                    self.late_streak = self.late_streak.saturating_add(1);
                    self.warn_link(
                        if self.late_streak >= 2 {
                            "unstable"
                        } else {
                            "delay"
                        },
                        frame,
                        Some(self.status.execution_ms),
                    );
                } else {
                    self.late_streak = 0;
                }
                // As carrot's model.py: report a slow frame at most once a second.
                if elapsed > WARM_FRAME
                    && self
                        .slow_logged
                        .is_none_or(|at| at.elapsed() >= Duration::from_secs(1))
                {
                    self.slow_logged = Some(Instant::now());
                    eprintln!("{}", slow_frame_line(frame, &stages));
                }
                self.status.frame = frame;
                self.grid8_current = !discard
                    && self.grid8.is_some()
                    && self.grid8_profile() == model.client.session.grid8
                    && !self.status.decision.loss_latched
                    && self.jetson_peer
                    && sent_by == Source::Jetlink
                    && self.status.decision.source == Source::Jetlink
                    && self.status.decision.phase == Phase::Active
                    && self.status.validated
                    && self
                        .grid8_profile()
                        .is_some_and(|p| self.selected_sha == p.model())
                    && frame == self.frame
                    && elapsed < WARM_FRAME
                    && on_time;
                self.status.parallax = if self.grid8_current {
                    model.adapter.policy
                } else {
                    None
                };
                self.status.lane_audit =
                    if !discard && self.jetson_peer && sent_by == Source::Jetlink {
                        model.adapter.lane_audit
                    } else {
                        None
                    };
                self.model = Some(model);
                if discard {
                    None
                } else {
                    output.ok().map(|prediction| *prediction)
                }
            }
            Err(error) => {
                if self.connecting {
                    self.detail = error.to_string().chars().take(240).collect();
                    self.retry_at = Instant::now() + self.retry_delay();
                } else if self
                    .pending
                    .as_ref()
                    .is_some_and(|pending| pending.handed_off)
                {
                    self.pending_trace().stage("standby_rpc_result");
                    self.frame_failed(error);
                } else {
                    self.lost(error);
                }
                None
            }
        }
    }
    pub fn grid8_profile(&self) -> Option<Grid8> {
        self.grid8.map(|(profile, _)| profile)
    }

    /// No receipt for shadow, late, discarded, disconnected or previous frames.
    /// An eligible base prediction may still have no Parallax action (mode 0).
    pub fn grid8_receipt(&self) -> Option<(Grid8, u64)> {
        self.grid8.filter(|_| {
            self.grid8_current
                && self.status.frame == self.frame
                && self.status.validated
                && !self.status.decision.loss_latched
                && self.status.decision.source == Source::Jetlink
                && self.status.decision.phase == Phase::Active
                && self.started.elapsed() < WARM_FRAME
        })
    }

    pub fn grid8_scene(&self) -> Option<&Scene> {
        self.grid8_receipt()?;
        self.status.parallax?;
        self.model.as_ref()?.adapter.scene.as_ref()
    }

    /// The Jetson's corrected prefix and the matching map, never a scene
    /// or policy tail. Route zero means no usable map for this camera frame.
    pub fn grid8_noo(&self) -> Option<(&[f32], u64, u64)> {
        if !self.grid8_receipt()?.0.noo() {
            return None;
        }
        self.model.as_ref()?.adapter.noo_row()
    }

    /// Whether this model consumes a navigation map and command.
    pub fn navigation_model(&self) -> bool {
        self.navigation_model
    }
    pub fn selected_sha(&self) -> &str {
        &self.selected_sha
    }
    pub fn begin(&mut self, input: FrameInput, warp: impl FnOnce() -> Result<Vec<u8>, Error>) {
        self.begin_with_parallax(
            input,
            |dest| {
                let image = warp()?;
                if image.len() != dest.len() {
                    return Err(Error::Contract("warped camera shape"));
                }
                dest.copy_from_slice(&image);
                Ok(())
            },
            || None,
        );
    }

    pub fn begin_with_parallax(
        &mut self,
        input: FrameInput,
        warp: impl FnOnce(&mut [u8]) -> Result<(), Error>,
        sample: impl FnOnce() -> Option<crate::parallax::Sample>,
    ) {
        self.status.lane_audit = None;
        self.status.parallax = None;
        self.grid8_current = false;
        let FrameInput {
            controls,
            frame,
            source_sof,
            prepare_only,
            camera_ready,
            reverse,
            desire,
            traffic,
            action,
            navigation,
            navigation_mode,
            speed,
            route_id,
            route_changed_ns,
        } = input;
        self.started = Instant::now();
        self.post_wait = None;
        self.usage_before = None;
        self.last_stages = None;
        self.deadline = Deadline(crate::now_ns().saturating_add(FRAME_BUDGET_NS));
        self.frame = frame;
        self.trace = FrameTrace::new(frame);
        self.controls = controls;
        if self.pending.is_some() || self.connecting {
            let deferred = !self.abandoned
                && self
                    .pending
                    .as_ref()
                    .is_some_and(|pending| pending.handed_off);
            let result = self.results.try_recv();
            let expired = deferred
                && matches!(&result, Err(TryRecvError::Empty))
                && self
                    .pending
                    .as_ref()
                    .is_some_and(|pending| pending.deadline.remaining().is_err());
            // A result can enter the queue between the first poll and the
            // expiry check. Its timestamp and the original deadline decide.
            let result = if expired {
                self.results.try_recv()
            } else {
                result
            };
            match result {
                Ok(result) => {
                    self.collect(result, false);
                }
                Err(TryRecvError::Empty) if expired => {
                    self.pending_trace().stage("standby_rpc_timeout");
                    self.frame_failed(Error::Deadline);
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    self.collect(Err(Error::Closed), false);
                }
            }
            if deferred && self.abandoned {
                self.status.validated = false;
                return;
            }
        }
        if self.model.is_none()
            && self.pending.is_none()
            && !self.connecting
            && Instant::now() >= self.retry_at
        {
            self.abandoned = false;
            match self.send(Work::Connect(self.path.clone())) {
                Ok(()) => self.connecting = true,
                Err(error) => self.lost(error),
            }
        }
        if self.model.as_ref().is_some_and(|model| model.client.dead()) {
            self.lost(Error::Closed);
            return;
        }
        let ready =
            self.model.is_some() && camera_ready && self.small_runs >= 3 && self.pending.is_none();
        // Mode-zero r2 observation still needs real synchronized cameras,
        // calibration and fresh motion. Reset after any missing pair.
        let r2 = self.grid8_profile() == Some(Grid8::NooV8R2);
        let (r2_sample, legacy_sample) = if r2 {
            (
                if ready && !prepare_only {
                    sample()
                } else {
                    None
                },
                None,
            )
        } else {
            (None, Some(sample))
        };
        let ready = ready && (!r2 || r2_sample.is_some());
        if r2 && !ready {
            if let Some(model) = self.model.as_mut() {
                model.adapter.reset();
            }
        }
        self.status.validated = ready;
        self.update_source(ready);
        if !ready {
            return;
        }
        let Some(mut model) = self.model.take() else {
            return;
        };
        // A contiguous R -> D (or R -> N -> D) sequence has no camera
        // gap. Drop reverse history before packing the first non-R sample.
        if self.status.decision.reset_required || (r2 && self.r2_reverse && !reverse) {
            model.adapter.reset();
        }
        self.r2_reverse = r2 && reverse;
        // A camera gap (`prepare_only`) is not a reason to restart the peer
        // model. carrot's model.py runs the full recurrent graph for each
        // received pair and lets the gap show in pose validity. Resetting here
        // cleared the phone's history every few frames whenever its answers
        // took longer than a frame period, and the published path shook.
        let navigation = if navigation_mode == 2
            && model.client.session.spec.sha256 == crate::jetson_pick::T6W5_SHA
        {
            [0.; crate::model_spec::NAVIGATION_FLOATS]
        } else {
            navigation
        };
        // The existing RPC worker is idle until the camera thread finishes
        // QCOM warp and side sampling. Read only the current route's snapshot
        // during that interval. Validate its owner and age after the warp.
        let route_id = if navigation_mode == 1 && !prepare_only {
            route_id
        } else {
            0
        };
        let map = if model.client.session.grid8.is_some_and(Grid8::noo) && route_id != 0 {
            let (tx, rx) = mpsc::sync_channel(1);
            if let Err(error) = self.send(Work::ReadNoo(tx)) {
                self.frame_failed(error);
                return;
            }
            Some(rx)
        } else {
            None
        };
        self.trace.stage("warp");
        let count = model.client.session.packed_count();
        let grid8 = model.client.session.grid8;
        let mut copied = None;
        let warped = match model.client.grid8_camera(frame) {
            Some(slot) => slot,
            None => copied
                .insert(vec![0; contract::WARPED_BYTES])
                .as_mut_slice(),
        };
        let prepared = warp(warped).and_then(|()| {
            self.trace.stage("pack");
            let mut packed = model.adapter.prepare_session(
                warped,
                desire,
                traffic,
                action,
                &navigation,
                count,
            )?;
            if grid8.is_some() && !prepare_only {
                model.adapter.set_sample(
                    frame,
                    &mut packed,
                    r2_sample.or_else(|| legacy_sample.and_then(|get| get())),
                );
                let map = match map {
                    Some(rx) => rx
                        .recv_timeout(WARM_FRAME.saturating_sub(self.started.elapsed()))
                        .map_err(|_| Error::Deadline)?,
                    None => None,
                };
                model.adapter.set_noo(
                    &mut packed,
                    speed,
                    (route_id, route_changed_ns),
                    &navigation,
                    map,
                );
            }
            Ok(packed)
        });
        match prepared {
            Ok(packed) => {
                self.trace.stage("rpc_handoff");
                match self.send(Work::Infer {
                    model,
                    warped: copied,
                    packed,
                    frame,
                    source_sof,
                    deadline: self.deadline,
                    started: self.started,
                    prepared: Instant::now(),
                    trace: self.trace,
                }) {
                    Ok(()) => {
                        self.pending = Some(PendingFrame {
                            frame,
                            source: self.status.decision.source,
                            deadline: self.deadline,
                            handed_off: false,
                            trace: self.trace,
                        });
                    }
                    Err(error) => self.frame_failed(error),
                }
            }
            Err(error) => self.frame_failed(error),
        }
    }
    fn update_source(&mut self, ready: bool) {
        // Probe before joining so an unresponsive peer never holds modeld
        // for the full frame budget while it is still qualifying.
        let controls = ControlState {
            warm_join: self.controls.warm_join && self.shadow_streak >= WARM_JOIN_FRAMES,
            ..self.controls
        };
        let previous = self.status.decision.source;
        self.status.decision =
            self.transition
                .update(ready && self.probe_passed, controls, Outcome::None);
        if previous != self.status.decision.source {
            self.shadow_streak = 0;
            if previous == Source::Jetlink {
                // Requalify on fresh shadow timings, including after a
                // healthy connection leaves because of its active average.
                self.probe_passed = false;
                self.speed.clear();
            }
        }
    }
    /// Warp, hand-off, round trip and parse of this iteration's peer frame in
    /// ms, when one was collected.
    pub fn frame_stages_ms(&self) -> Option<[f64; 4]> {
        let ms = |duration: Duration| duration.as_secs_f64() * 1000.0;
        self.last_stages.map(|stages| {
            [
                ms(stages.warp),
                ms(stages.handoff),
                ms(stages.roundtrip),
                ms(stages.parse),
            ]
        })
    }
    /// True between `begin` and `finish` when this frame went to the peer and
    /// the peer is the published model.
    pub fn awaiting_frame(&self) -> bool {
        self.status.decision.source == Source::Jetlink
            && self.pending.as_ref().is_some_and(|pending| {
                pending.frame == self.frame && pending.source == Source::Jetlink
            })
    }
    /// An internal output produced outside `finish` (the fallback run after a
    /// lost peer frame) counts toward the warm-up that precedes a join.
    pub fn count_native_output(&mut self) {
        self.small_runs = self.small_runs.saturating_add(1);
    }
    pub fn finish(&mut self, native: Option<DrivingPrediction>) -> Option<DrivingPrediction> {
        self.finish_frame(native, false)
    }
    /// Finish with a validated internal prediction from this same frame.
    /// Give the active peer one frame period to finish. If the internal
    /// prediction takes over, the outstanding RPC keeps its original deadline.
    pub fn finish_with_standby(&mut self, native: DrivingPrediction) -> Option<DrivingPrediction> {
        self.finish_frame(Some(native), true)
    }
    fn finish_frame(
        &mut self,
        native: Option<DrivingPrediction>,
        standby: bool,
    ) -> Option<DrivingPrediction> {
        if native.is_some() {
            self.small_runs = self.small_runs.saturating_add(1);
        }
        if self.status.decision.source != Source::Jetlink {
            return native;
        }
        if !self.awaiting_frame() {
            self.trace.stage("no_external_frame");
            self.diagnostics.record(self.trace, "primary_failed", None);
            self.lost("No external frame available");
            return native;
        }
        let begin_us = self.trace.elapsed_us();
        let thread = ThreadTime::now();
        let mut budget = Duration::ZERO;
        let mut woke = "closed";
        let result = self.deadline.remaining().and_then(|remaining| {
            // A late Grid8 prefix can include a NOO steering correction.
            // Retire the whole frame while drivingd can still run its native
            // fallback. Do not wait out the general 150 ms transport budget.
            let remaining = if self.grid8.is_some() {
                remaining.min(WARM_FRAME.saturating_sub(self.started.elapsed()))
            } else {
                remaining
            };
            let wait = self
                .pending
                .as_ref()
                .filter(|_| standby)
                .map_or(remaining, |pending| {
                    pending
                        .standby_deadline()
                        .remaining()
                        .unwrap_or(Duration::ZERO)
                        .min(remaining)
                });
            budget = wait;
            match self.results.recv_timeout(wait) {
                Ok(result) => {
                    woke = "result";
                    Ok(Some(result))
                }
                Err(mpsc::RecvTimeoutError::Timeout)
                    if standby || self.grid8_profile() == Some(Grid8::NooV8R2) =>
                {
                    // Check once more for a worker completion racing the
                    // timeout. The worker timestamp enforces the original cutoff.
                    match self.results.try_recv() {
                        Ok(result) => {
                            woke = "timeout_result";
                            Ok(Some(result))
                        }
                        Err(TryRecvError::Empty) => {
                            woke = "timeout";
                            Ok(None)
                        }
                        Err(TryRecvError::Disconnected) => Err(Error::Deadline),
                    }
                }
                Err(_) => Err(Error::Deadline),
            }
        });
        let spent = (self.started.elapsed() >= WARM_FRAME).then(|| ThreadTime::now().since(thread));
        self.trace.frame_wait = Some(FrameWait {
            begin_us,
            budget_us: budget.as_micros() as u64,
            end_us: self.trace.elapsed_us(),
            woke,
            cpu_us: spent.map(|t| t.cpu_ns / 1_000),
            runqueue_us: spent.and_then(|t| t.wait_ns).map(|ns| ns / 1_000),
        });
        match result {
            Ok(Some(result)) => {
                // One syscall on active R2 replies. No /proc reads or allocation.
                if self.grid8_profile() == Some(Grid8::NooV8R2) {
                    self.usage_before = Usage::sample();
                    self.post_wait = Some(PostWait::default());
                }
                let output = self.collect(result, standby);
                if let Some(timing) = &mut self.post_wait {
                    timing.collect_done_us = Some(self.trace.elapsed_us());
                }
                if output.is_none() {
                    return native;
                }
                if self.status.frame != self.frame
                    || crate::now_ns() > self.deadline.0
                    || (self.grid8.is_some() && self.grid8_receipt().is_none())
                {
                    self.trace.stage("frame_deadline_or_identity");
                    if self.grid8_profile() == Some(Grid8::NooV8R2)
                        && self.status.frame == self.frame
                        && self.grid8_current
                        && self.deadline.remaining().is_ok()
                    {
                        self.retire_r2_frame();
                    } else {
                        self.frame_failed(Error::Deadline);
                    }
                    native
                } else {
                    output
                }
            }
            Ok(None) if self.deadline.remaining().is_ok() => {
                if standby {
                    self.handoff_to_standby();
                } else {
                    self.retire_r2_frame();
                }
                native
            }
            Ok(None) | Err(_) => {
                self.trace.stage("frame_thread_wait");
                self.frame_failed(Error::Deadline);
                native
            }
        }
    }
    fn handoff_to_standby(&mut self) {
        self.status.handoff_mono_time = crate::now_ns();
        if let Some(pending) = &mut self.pending {
            if self.jetson_peer && pending.source == Source::Jetlink && !pending.handed_off {
                self.status.delay_mono_time = self.status.handoff_mono_time;
            }
            pending.handed_off = true;
        }
        self.status.validated = false;
        self.update_source(false);
    }
    pub fn trace_build_begin(&mut self, frame_start: Instant) {
        if let Some(timing) = &mut self.post_wait {
            timing.frame_start_offset_us =
                Some(self.started.duration_since(frame_start).as_micros() as u64);
            timing.build_begin_us = Some(self.trace.elapsed_us());
        }
    }

    pub fn trace_build_done(&mut self) {
        if let Some(timing) = &mut self.post_wait {
            timing.build_done_us = Some(self.trace.elapsed_us());
        }
    }

    pub fn trace_serialize_begin(&mut self) {
        if let Some(timing) = &mut self.post_wait {
            timing.serialize_begin_us = Some(self.trace.elapsed_us());
        }
    }

    pub fn trace_serialize_done(&mut self) {
        if let Some(timing) = &mut self.post_wait {
            timing.serialize_done_us = Some(self.trace.elapsed_us());
        }
    }

    pub fn valid_at_publish(&mut self) -> bool {
        self.valid_at_publish_from(self.started)
    }

    /// The camera frame starts before begin_with_parallax. A current Grid8
    /// prefix must meet the same budget after the model has been serialized.
    pub fn grid8_on_time(&mut self, frame_start: Instant) -> bool {
        !self.grid8_current || self.valid_at_publish_from(frame_start)
    }

    fn valid_at_publish_from(&mut self, frame_start: Instant) -> bool {
        if let Some(timing) = &mut self.post_wait {
            timing.publish_check_us = Some(self.trace.elapsed_us());
        }
        if self.status.decision.source == Source::Jetlink
            && (crate::now_ns() > self.deadline.0
                || (self.grid8_current && frame_start.elapsed() >= WARM_FRAME))
        {
            self.trace.stage("publication_deadline");
            if self.grid8_profile() == Some(Grid8::NooV8R2) && self.deadline.remaining().is_ok() {
                self.retire_r2_frame();
            } else {
                self.diagnostics
                    .record(self.trace, "primary_failed", Some(&Error::Deadline));
                self.lost("Jetlink publication exceeded its frame budget");
            }
            return false;
        }
        !(self.status.decision.loss_latched && crate::now_ns() > self.deadline.0)
    }
    fn pending_trace(&mut self) -> &mut FrameTrace {
        match &mut self.pending {
            Some(pending) if pending.handed_off => &mut pending.trace,
            _ => &mut self.trace,
        }
    }
    fn frame_failed(&mut self, error: Error) {
        // A true timeout also counts when selfdrived is not engaged. The
        // takeover alert always wins. A drained standby request already spoke.
        if self.jetson_peer && matches!(error, Error::Deadline) {
            let now = crate::now_ns();
            if self.pending.as_ref().is_some_and(|p| {
                p.source == Source::Jetlink && !p.handed_off && now >= p.standby_deadline().0
            }) {
                self.status.delay_mono_time = now;
            }
        }
        let trace = *self.pending_trace();
        self.diagnostics
            .record(trace, "primary_failed", Some(&error));
        self.lost(error);
    }
}
fn execute(work: Work, diagnostics: &Diagnostics) -> Result<Option<Complete>, Error> {
    match work {
        Work::ReadNoo(reply) => {
            use openpilot_mapsd::output;
            let _ = reply.send(output::read(Path::new(output::PATH)));
            Ok(None)
        }
        Work::Connect(path) => {
            let client = ProxyClient::connect(&path)?;
            let adapter = Adapter::for_session(&client.session)?;
            Ok(Some(Complete::Connected(Box::new(Model {
                client,
                adapter,
                rpc: FrameTrace::new(0),
            }))))
        }
        Work::Infer {
            mut model,
            warped,
            packed,
            frame,
            source_sof,
            deadline,
            started,
            prepared,
            mut trace,
        } => {
            let picked_up = Instant::now();
            model.client.set_source_sof(source_sof);
            let parsed = (|| {
                let values = model.client.infer_traced(
                    frame,
                    warped.as_deref(),
                    &packed,
                    deadline,
                    model.adapter.reset_next(),
                    &mut trace,
                )?;
                let replied = Instant::now();
                trace.stage("parse");
                let output = Box::new(model.adapter.parse(&values, deadline)?);
                Ok::<_, Error>((Ok(output), replied))
            })();
            let (output, replied) = match parsed {
                Ok(output) => output,
                Err(error @ (Error::SlowFrame | Error::R2InferFailed)) => {
                    if matches!(error, Error::R2InferFailed) {
                        diagnostics.record(trace, "infer_failed", Some(&error));
                    }
                    (Err(error), Instant::now())
                }
                Err(error) => {
                    diagnostics.record(trace, "primary_failed", Some(&error));
                    return Err(error);
                }
            };
            trace.stage("rpc_complete");
            model.rpc = trace;
            Ok(Some(Complete::Inferred {
                model,
                output,
                frame,
                completed_ns: crate::now_ns(),
                stages: Stages {
                    warp: prepared.saturating_duration_since(started),
                    handoff: picked_up.saturating_duration_since(prepared),
                    roundtrip: replied.saturating_duration_since(picked_up),
                    parse: replied.elapsed(),
                },
            }))
        }
    }
}
impl Drop for Runtime {
    fn drop(&mut self) {
        self.cancel();
        self.work.take();
        // Connect is bounded at 500ms and inference by FRAME_BUDGET_NS.
        let until = Instant::now() + Duration::from_millis(600);
        while self
            .worker
            .as_ref()
            .is_some_and(|worker| !worker.is_finished())
            && Instant::now() < until
        {
            match self.results.recv_timeout(Duration::from_millis(5)) {
                Ok(_) => {}
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        if let Some(worker) = self.worker.take() {
            if worker.is_finished() {
                if worker.join().is_err() {
                    eprintln!("jetlink RPC worker panicked");
                }
            } else {
                eprintln!("jetlink RPC worker did not stop within 600ms");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: u32 = 812;
    const STANDBY: f32 = 1.;
    const PEER: f32 = 2.;

    struct TestRuntime {
        runtime: Runtime,
        results: SyncSender<Result<Complete, Error>>,
        work: Receiver<Work>,
        dir: tempfile::TempDir,
    }
    impl TestRuntime {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let mut runtime = Runtime::new(&dir.path().join("jetlink.sock")).unwrap();
            runtime.work.take();
            runtime.worker.take().unwrap().join().unwrap();
            let (work_tx, work) = mpsc::sync_channel(1);
            let (results, result_rx) = mpsc::sync_channel(1);
            runtime.work = Some(work_tx);
            runtime.results = result_rx;
            Self {
                runtime,
                results,
                work,
                dir,
            }
        }
        fn activate(&mut self) {
            self.runtime.controls.warm_join = true;
            self.runtime.shadow_streak = WARM_JOIN_FRAMES;
            self.runtime.probe_passed = true;
            self.runtime.update_source(true);
            assert_eq!(self.runtime.status.decision.source, Source::Jetlink);
            assert_eq!(self.runtime.shadow_streak, 0);
        }
        fn submit(&mut self, frame: u32, remaining_ns: u64) {
            self.runtime.frame = frame;
            self.runtime.trace = FrameTrace::new(frame);
            let deadline = Deadline(crate::now_ns() + remaining_ns);
            self.runtime.deadline = deadline;
            self.runtime.pending = Some(PendingFrame {
                frame,
                source: self.runtime.status.decision.source,
                deadline,
                handed_off: false,
                trace: self.runtime.trace,
            });
        }
        fn begin(&mut self, frame: u32, camera_ready: bool) {
            self.runtime.begin(
                FrameInput {
                    controls: self.runtime.controls,
                    frame,
                    source_sof: 0,
                    prepare_only: false,
                    camera_ready,
                    reverse: false,
                    desire: [0.; 8],
                    traffic: [0.; 2],
                    action: [0.; 2],
                    navigation: [0.; crate::model_spec::NAVIGATION_FLOATS],
                    navigation_mode: 0,
                    speed: 0.,
                    route_id: 0,
                    route_changed_ns: 0,
                },
                || panic!("no new inference should start"),
            );
        }
        fn fault_exists(&self) -> bool {
            self.dir.path().join("carrot-jetlink-fault").exists()
        }
        fn assert_active_loss(&self) {
            assert_eq!(self.runtime.status.decision.source, Source::Native);
            assert_eq!(self.runtime.status.decision.phase, Phase::Lost);
            assert!(self.fault_exists());
            let warning = self.runtime.status.link_warning.unwrap();
            assert_eq!(warning.kind, "unstable");
            assert_eq!(warning.frame_id, FRAME);
            assert_eq!(warning.execution_ms, None);
            assert!(self.runtime.cancel.is_none());
        }
    }

    fn model() -> (Box<Model>, UnixStream) {
        let (stream, mut peer) = UnixStream::pair().unwrap();
        let hello = crate::rpc::Hello {
            ready: true,
            jetson_peer: true,
            generation: "0123456789abcdef0123456789abcdef".into(),
            spec: contract::contract().unwrap(),
            identity: contract::Identity::new(),
            protocol: 2,
            shared_input: false,
        };
        let mut reply = vec![b'J'];
        reply.extend(serde_json::to_vec(&hello).unwrap());
        crate::rpc::send_packet(
            &mut peer,
            &reply,
            Deadline::after(Duration::from_secs(2)).unwrap(),
        )
        .unwrap();
        let client = ProxyClient::from_stream(stream).unwrap();
        let adapter = Adapter::for_spec(&client.session.spec).unwrap();
        let rpc = FrameTrace::new(0);
        (
            Box::new(Model {
                client,
                adapter,
                rpc,
            }),
            peer,
        )
    }

    fn prediction(marker: f32) -> DrivingPrediction {
        use openpilot_modeld::parse::Normal;
        fn zeros<const N: usize>() -> Normal<N> {
            Normal {
                mean: [0.; N],
                std: [0.; N],
            }
        }
        let mut plan = [[0.; 15]; 33];
        plan[0][0] = marker;
        DrivingPrediction {
            plan,
            plan_std: [[0.; 15]; 33],
            pose: zeros(),
            wide_euler: zeros(),
            road_transform: zeros(),
            lanes: zeros(),
            edges: zeros(),
            leads: zeros(),
            lane_prob: [0.; 8],
            lead_prob: [0.; 3],
            meta: [0.; 55],
            desire_state: [0.; 8],
            desire_prediction: [0.; 32],
            direct_action: None,
            direct_curvature: None,
            noo_aux: None,
        }
    }

    fn complete(model: Box<Model>, frame: u32, completed_ns: u64, elapsed_ms: u64) -> Complete {
        Complete::Inferred {
            model,
            output: Ok(Box::new(prediction(PEER))),
            frame,
            completed_ns,
            stages: Stages {
                warp: Duration::ZERO,
                handoff: Duration::ZERO,
                roundtrip: Duration::from_millis(elapsed_ms),
                parse: Duration::ZERO,
            },
        }
    }

    /// Stands in for the USB client and the Jetson behind a real owner.
    struct Jetson {
        session: crate::session_contract::SessionContract,
        delay: Duration,
        fail: bool,
    }
    impl crate::owner::Backend for Jetson {
        fn jetson_peer(&self) -> bool {
            true
        }
        fn session_contract(&self) -> &crate::session_contract::SessionContract {
            &self.session
        }
        fn connect(&mut self) -> Result<contract::Identity, Error> {
            use crate::px420_wire as px;
            let r2 = Grid8::NooV8R2;
            Ok([
                ("artifact_sha256", r2.model()),
                ("grid8_profile", r2.id()),
                ("grid8_source", r2.source()),
                (r2.capability(), r2.spec_sha()),
                (px::R2_PLAN_KEY, px::R2_PLAN_SHA),
            ]
            .map(|(key, value)| (key.to_owned(), value.to_owned()))
            .into())
        }
        fn infer(
            &mut self,
            _: u32,
            _: &[u8],
            _: &[f32],
            _: Deadline,
            _: bool,
        ) -> Result<Vec<f32>, Error> {
            panic!("the owner always traces a frame")
        }
        fn infer_traced(
            &mut self,
            frame: u32,
            _: &[u8],
            _: &[f32],
            _: Deadline,
            _: bool,
            trace: &mut FrameTrace,
        ) -> Result<Vec<f32>, Error> {
            thread::sleep(self.delay);
            trace.wire_seq = Some(frame);
            trace.usb = Some(crate::fault::UsbTrace {
                write_runqueue_wait_ns: Some(11),
                read_runqueue_wait_ns: Some(22),
                owner_receive_ns: Some(33),
                owner_response_ns: Some(44),
                ..Default::default()
            });
            trace.peer_us = Some([29_800, 100, 32_400]);
            trace.peer_reply(frame, if self.fail { 3 } else { 0 });
            if self.fail {
                Err(Error::R2InferFailed)
            } else if self.delay >= WARM_FRAME {
                Err(Error::SlowFrame)
            } else {
                Ok(vec![0.; crate::px420_wire::REPLY])
            }
        }
        fn dead(&self) -> bool {
            false
        }
        fn close(&mut self) {}
    }

    /// The log up to its `last` row. Rows are written in order, so nothing that
    /// was reported before that row can still be missing.
    fn log_before(path: &Path, last: &str) -> Vec<serde_json::Value> {
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            let mut rows = std::fs::read_to_string(path)
                .unwrap_or_default()
                .lines()
                .map_while(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                .collect::<Vec<_>>();
            if rows.last().is_some_and(|row| row["outcome"] == last) {
                rows.pop();
                return rows;
            }
            assert!(Instant::now() < until, "{last} missing from {rows:?}");
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// Drives `frames` active r2 frames through the real RPC and owner, and
    /// returns what modeld and the owner logged. `wake` is when modeld's frame
    /// thread first looks for the reply; zero is at once.
    fn r2_logs(
        delay: Duration,
        fail: bool,
        wake: Duration,
        frames: u32,
    ) -> (Vec<serde_json::Value>, Vec<serde_json::Value>) {
        r2_logs_with_publish(delay, fail, wake, frames, |_| {})
    }

    fn r2_logs_with_publish(
        delay: Duration,
        fail: bool,
        wake: Duration,
        frames: u32,
        publish: impl Fn(&mut Runtime),
    ) -> (Vec<serde_json::Value>, Vec<serde_json::Value>) {
        let mut test = TestRuntime::new();
        let r2 = Grid8::NooV8R2;
        let session = crate::session_contract::SessionContract::negotiated(
            serde_json::to_value(r2.spec().unwrap()).unwrap(),
            crate::wire::Version::V2,
            Some(r2),
        )
        .unwrap();
        let resting = session.resting_packed().unwrap();
        let path = test.dir.path().join("owner.sock");
        let backend = Jetson {
            session,
            delay,
            fail,
        };
        let mut owner = crate::owner::Server::spawn(backend, &path).unwrap();
        let until = Instant::now() + Duration::from_secs(5);
        while !owner.ready.load(std::sync::atomic::Ordering::Acquire) {
            assert!(Instant::now() < until, "{}", owner.error.lock().unwrap());
            thread::sleep(Duration::from_millis(1));
        }
        let connected = execute(Work::Connect(path), &test.runtime.diagnostics)
            .unwrap()
            .unwrap();
        test.runtime.connecting = true;
        test.runtime.collect(Ok(connected), false);
        test.activate();
        for frame in FRAME..FRAME + frames {
            test.submit(frame, FRAME_BUDGET_NS);
            let runtime = &mut test.runtime;
            runtime.started = Instant::now();
            runtime.status.validated = true;
            let mut model = runtime.model.take().unwrap();
            let warped = match model.client.grid8_camera(frame) {
                Some(slot) => {
                    slot.fill(0);
                    None
                }
                None => Some(vec![0; contract::WARPED_BYTES]),
            };
            let work = Work::Infer {
                model,
                warped,
                packed: resting.clone(),
                frame,
                source_sof: 0,
                deadline: runtime.deadline,
                started: runtime.started,
                prepared: Instant::now(),
                trace: runtime.trace,
            };
            let (results, diagnostics) = (test.results.clone(), runtime.diagnostics.clone());
            let rpc = thread::spawn(move || {
                let done = execute(work, &diagnostics).transpose().unwrap();
                results.send(done).unwrap();
            });
            thread::sleep(wake);
            let lost = runtime.finish(None).is_none();
            if !lost {
                publish(runtime);
            }
            rpc.join().unwrap();
            if lost {
                // The next camera frame picks up a reply that is still out. From
                // here on the peer runs in the shadow of the native model.
                test.begin(frame + 1, false);
                assert!(test.runtime.model.is_some());
            }
        }
        test.runtime
            .diagnostics
            .record(FrameTrace::new(0), "end", None);
        let dir = test.dir.path();
        let model = log_before(&dir.join("carrot-jetlink-model-diagnostics.jsonl"), "end");
        owner.stop(Duration::from_secs(2)).unwrap();
        let owner = log_before(
            &dir.join("carrot-jetlink-owner-diagnostics.jsonl"),
            "disconnect",
        );
        (model, owner)
    }

    fn outcomes(rows: &[serde_json::Value]) -> Vec<&str> {
        rows.iter()
            .map(|row| row["outcome"].as_str().unwrap())
            .collect()
    }

    fn assert_finished_rpc(row: &serde_json::Value) {
        let stages = row["stages"].as_array().unwrap();
        for name in [
            "ipc_prepare",
            "ipc_send",
            "ipc_receive",
            "ipc_validate",
            "rpc_complete",
        ] {
            assert!(stages.iter().any(|s| s[0] == name), "{name}: {row}");
        }
        assert_eq!(row["frame_id"], FRAME);
        assert_eq!(row["peer_frame_id"], FRAME);
        assert_eq!(row["peer_status"], 0);
        assert!(row["elapsed_ms"].as_f64().unwrap() > 0.);
        assert!(row["slow_at_us"].as_u64().unwrap() >= 50_000);
        assert!(row["collected_us"].as_u64() >= row["slow_at_us"].as_u64());
    }

    #[test]
    fn r2_publication_timeout_keeps_the_frame_thread_window_on_both_records() {
        let (rows, _) = r2_logs_with_publish(Duration::ZERO, false, Duration::ZERO, 1, |runtime| {
            // Only the camera budget has expired, not the RPC wait.
            let start = runtime.started - WARM_FRAME;
            runtime.trace_build_begin(start);
            runtime.trace_build_done();
            assert!(runtime.valid_at_publish());
            runtime.trace_serialize_begin();
            runtime.trace_serialize_done();
            assert!(!runtime.grid8_on_time(start));
        });
        assert_eq!(outcomes(&rows), ["primary_slow", "primary_slow_done"]);
        let post = &rows[0]["post_wait"];
        assert_eq!(post, &rows[1]["post_wait"]);
        assert_eq!(post["frame_start_offset_us"], 50_000);
        assert_eq!(rows[0]["frame_wait"]["woke"], "result");
        assert!(rows[0]["frame_wait"]["cpu_us"].is_null());
        let mut last = rows[0]["frame_wait"]["end_us"].as_u64().unwrap();
        for key in [
            "collect_done_us",
            "build_begin_us",
            "build_done_us",
            "serialize_begin_us",
            "serialize_done_us",
            "publish_check_us",
            "end_us",
        ] {
            let time = post[key].as_u64().unwrap();
            assert!(time >= last, "{key}: {post}");
            last = time;
        }
        for key in [
            "cpu_us",
            "voluntary_ctxt_switches",
            "nonvoluntary_ctxt_switches",
        ] {
            assert!(post[key].is_u64(), "{key}: {post}");
        }
        assert_eq!(rows[1]["peer_frame_id"], FRAME);
    }

    #[test]
    fn r2_frames_on_time_write_no_diagnostics() {
        let (model, owner) = r2_logs(Duration::ZERO, false, Duration::ZERO, 20);
        assert!(model.is_empty(), "{model:?}");
        assert!(owner.is_empty(), "{owner:?}");
    }

    #[test]
    fn r2_slow_reply_is_followed_by_its_finished_stages_on_both_sides() {
        let delay = Duration::from_millis(70);
        let (model, owner) = r2_logs(delay, false, Duration::ZERO, 1);
        assert_eq!(outcomes(&model), ["primary_slow", "primary_slow_done"]);
        assert!(model[0].get("peer_status").is_none());
        for row in &model {
            assert_eq!(row["frame_wait"]["woke"], "timeout");
            assert!(row.get("post_wait").is_none());
            assert!(row["frame_wait"]["cpu_us"].is_u64());
        }
        assert_finished_rpc(&model[1]);
        assert!(model[1]["elapsed_ms"].as_f64().unwrap() >= 70.);
        assert_eq!(outcomes(&owner), ["primary_slow"]);
        assert!(owner[0]["owner"]["exchange_ms"].as_f64().unwrap() >= 70.);
    }

    /// Frame 29488: the owner answered on time and modeld looked too late.
    #[test]
    fn r2_reply_that_modeld_picked_up_late_is_told_apart_from_a_slow_link() {
        let (model, owner) = r2_logs(Duration::ZERO, false, Duration::from_millis(120), 2);
        assert_eq!(
            outcomes(&model[..2]),
            ["primary_slow", "primary_slow_done"],
            "{model:?}"
        );
        assert_finished_rpc(&model[1]);
        // Found queued: the RPC was done long before the frame thread looked.
        assert_eq!(model[1]["frame_wait"]["woke"], "result");
        assert!(model[1]["elapsed_ms"].as_f64().unwrap() < 100.);
        assert!(model[1]["slow_at_us"].as_u64().unwrap() >= 120_000);

        assert_eq!(outcomes(&owner), ["primary_slow_owner"], "{owner:?}");
        let row = &owner[0];
        assert_eq!(row["frame_id"], FRAME);
        assert_eq!(row["peer_us"], serde_json::json!([29_800, 100, 32_400]));
        assert_eq!(row["usb"]["write_runqueue_wait_ns"], 11);
        assert_eq!(row["usb"]["read_runqueue_wait_ns"], 22);
        assert_eq!(row["usb"]["owner_receive_ns"], 33);
        assert_eq!(row["usb"]["owner_response_ns"], 44);
        let times = &row["owner"];
        assert!(times["request_gap_ms"].as_f64().unwrap() >= 50.);
        assert_eq!(times["next_frame_id"], FRAME + 1);
        assert!(times["replied_ns"].as_u64() > times["received_ns"].as_u64());
        for name in ["ipc_wait_ms", "exchange_ms", "cpu_ms", "loop_ms"] {
            assert!(times[name].is_f64(), "{name}: {row}");
        }
    }

    #[test]
    fn r2_near_miss_is_reported_by_the_owner_once_a_second() {
        let (_, owner) = r2_logs(Duration::from_millis(41), false, Duration::ZERO, 4);
        let near: Vec<_> = owner
            .iter()
            .filter(|row| row["outcome"] == "primary_slow_owner")
            .collect();
        assert!(near.len() <= 1, "{owner:?}");
        for row in owner {
            let times = &row["owner"];
            let held =
                times["replied_ns"].as_u64().unwrap() - times["received_ns"].as_u64().unwrap();
            assert!(held >= 40_000_000, "{row}");
            assert!(times["exchange_ms"].as_f64().unwrap() >= 41.);
        }
    }

    #[test]
    fn r2_infer_failed_after_the_cutoff_keeps_one_failure_record() {
        let delay = Duration::from_millis(70);
        let (model, owner) = r2_logs(delay, true, Duration::ZERO, 1);
        let mut names = outcomes(&model);
        names.sort_unstable();
        assert_eq!(names, ["infer_failed", "primary_slow"]);
        assert_eq!(outcomes(&owner), ["infer_failed"]);
    }

    #[test]
    fn idle_r2_owner_eof_reconnects_without_waiting_for_a_drive_frame() {
        let mut test = TestRuntime::new();
        let (mut old, peer) = model();
        old.client.session.grid8 = Some(Grid8::NooV8R2);
        test.runtime.connecting = true;
        test.runtime.collect(Ok(Complete::Connected(old)), false);
        test.runtime.status.execution_ms = 38.76;
        drop(peer);
        test.begin(FRAME, false);
        assert!(test.runtime.model.is_none());
        assert_eq!(test.runtime.grid8_profile(), None);
        assert!(test.runtime.status.generation.is_empty());
        assert_eq!(test.runtime.status.execution_ms, 0.);
        assert!(test.runtime.retry_at <= Instant::now() + Duration::from_millis(250));
        assert!(!test.fault_exists());
        test.runtime.retry_at = Instant::now();
        test.begin(FRAME + 1, false);
        assert!(matches!(test.work.try_recv(), Ok(Work::Connect(_))));
        let (mut next, _peer) = model();
        next.client.session.spec = crate::jetson_pick::ls2_spec().unwrap();
        next.client.generation = [9; 16];
        test.results.send(Ok(Complete::Connected(next))).unwrap();
        test.begin(FRAME + 2, false);
        assert_eq!(test.runtime.selected_sha(), crate::jetson_pick::LS2_SHA);
        assert_eq!(
            test.runtime.status.generation,
            crate::rpc::encode_generation([9; 16])
        );
        assert!(!test.runtime.status.validated);
    }

    #[test]
    fn r2_joins_in_park_keeps_history_in_drive_and_resets_once_after_reverse() {
        use crate::{
            parallax::{Motion, SideSampler},
            px420_wire as px,
        };
        let mut test = TestRuntime::new();
        let (mut model, _peer) = model();
        let profile = Grid8::NooV8R2;
        model.client.session = crate::session_contract::SessionContract::negotiated(
            serde_json::to_value(profile.spec().unwrap()).unwrap(),
            crate::wire::Version::V2,
            Some(profile),
        )
        .unwrap();
        model.adapter = Adapter::for_session(&model.client.session).unwrap();
        test.runtime.connecting = true;
        test.runtime.collect(Ok(Complete::Connected(model)), false);
        test.runtime.small_runs = 3;
        let receipt = test.runtime.grid8;
        let mut side = SideSampler::default();
        let join = SpeedGate::JOIN_FRAMES as u32;
        for index in 0..=join + 6 {
            let frame = FRAME + index;
            let reverse = (join + 3..=join + 4).contains(&index);
            let drive = index >= join + 2 && !reverse;
            let motion = Motion {
                mode: if drive { 2 } else { 0 },
                speed: 0.,
                curvature: 0.,
                left: false,
                right: false,
                left_blindspot: false,
                right_blindspot: false,
                frame,
                eof: u64::from(frame) * 50_000_000,
            };
            test.runtime.begin_with_parallax(
                FrameInput {
                    controls: ControlState {
                        join_allowed: !drive,
                        warm_join: false,
                    },
                    frame,
                    source_sof: motion.eof - 1,
                    camera_ready: true,
                    reverse,
                    prepare_only: false,
                    desire: [0.; 8],
                    traffic: [1., 0.],
                    action: [0.; 2],
                    navigation: [0.; 47],
                    navigation_mode: 1,
                    speed: 0.,
                    route_id: 0,
                    route_changed_ns: 0,
                },
                |_| Ok(()),
                || {
                    side.sample(
                        motion,
                        &[0; 4],
                        [2, 2, 2],
                        [1., 0., 0., 0., 1., 0., 0., 0., 1.],
                    )
                },
            );
            let Work::Infer {
                mut model, packed, ..
            } = test.work.try_recv().unwrap()
            else {
                panic!("expected a synchronized r2 frame");
            };
            assert_eq!(packed[px::BASE], f32::from(motion.mode));
            assert_eq!(packed[px::ROUTE], 0.);
            if index > join {
                assert_eq!(model.adapter.reset_next(), index == join + 5);
            }
            model
                .adapter
                .parse(&vec![0.; px::REPLY], Deadline::after(WARM_FRAME).unwrap())
                .unwrap();
            test.results
                .send(Ok(complete(model, frame, crate::now_ns(), 28)))
                .unwrap();
            if index >= join {
                assert!(test.runtime.finish(None).is_some());
                assert_eq!(test.runtime.status.decision.phase, Phase::Active);
                assert_eq!(test.runtime.status.execution_ms, 28.);
                assert_eq!(test.runtime.status.frame, frame);
                assert_eq!(test.runtime.grid8_receipt(), receipt);
                assert!(
                    test.runtime.status.parallax.is_none() && test.runtime.grid8_scene().is_none()
                );
            }
        }
        assert!(!test.fault_exists());
    }

    #[test]
    fn r2_control_cutoff_retires_the_prefix_but_preserves_the_rpc_for_reset() {
        for wait in [false, true] {
            let mut test = TestRuntime::new();
            test.activate();
            test.submit(FRAME, FRAME_BUDGET_NS);
            let (mut model, _peer) = model();
            model.client.session.grid8 = Some(Grid8::NooV8R2);
            model.adapter.policy = Some(crate::parallax::Action {
                mode: 2,
                acceleration: 0.2,
                curvature: 0.003,
                should_stop: false,
            });
            let runtime = &mut test.runtime;
            runtime.cancel = Some(model.client.cancel_handle().unwrap());
            runtime.jetson_peer = true;
            runtime.selected_sha = Grid8::NooV8R2.model().into();
            runtime.grid8 = Some((Grid8::NooV8R2, 123));
            runtime.status.validated = true;
            runtime.started = Instant::now() - WARM_FRAME;
            let result = complete(model, FRAME, crate::now_ns(), 50);
            if wait {
                assert!(runtime.finish(None).is_none());
                assert!(runtime.pending.as_ref().unwrap().handed_off);
                assert!(runtime.collect(Ok(result), false).is_none());
            } else {
                test.results.send(Ok(result)).unwrap();
                assert!(runtime.finish(None).is_none());
            }
            assert!(runtime.grid8_receipt().is_none() && runtime.grid8_noo().is_none());
            assert!(runtime.status.parallax.is_none() && !runtime.status.validated);
            assert_eq!(runtime.status.decision.source, Source::Native);
            assert_eq!(runtime.grid8_profile(), Some(Grid8::NooV8R2));
            assert!(runtime.model.as_ref().unwrap().adapter.reset_next());
            assert!(runtime.cancel.is_some() && !runtime.abandoned);
            assert_ne!(runtime.status.delay_mono_time, 0);
            assert!(!runtime.detail.is_empty());
            let handoff = runtime.status.handoff_mono_time;
            let recovered = runtime.model.take().unwrap();
            test.submit(FRAME + 1, FRAME_BUDGET_NS);
            let result = complete(recovered, FRAME + 1, crate::now_ns(), 28);
            assert!(test.runtime.collect(Ok(result), false).is_some());
            assert!(test.runtime.detail.is_empty());
            assert_eq!(test.runtime.status.handoff_mono_time, handoff);
            assert_eq!(test.runtime.status.decision.source, Source::Native);
            assert!(test.fault_exists());
        }
    }

    #[test]
    fn r2_infer_failed_before_or_after_cutoff_keeps_native_and_requires_reset() {
        for late in [false, true] {
            let mut test = TestRuntime::new();
            test.activate();
            test.submit(FRAME, FRAME_BUDGET_NS);
            let (mut model, _peer) = model();
            model.client.session.grid8 = Some(Grid8::NooV8R2);
            let runtime = &mut test.runtime;
            runtime.cancel = Some(model.client.cancel_handle().unwrap());
            runtime.jetson_peer = true;
            runtime.grid8 = Some((Grid8::NooV8R2, 123));
            runtime.status.validated = true;
            runtime.started = Instant::now();
            let mut result = complete(model, FRAME, crate::now_ns(), if late { 67 } else { 25 });
            if let Complete::Inferred { output, .. } = &mut result {
                *output = Err(Error::R2InferFailed);
            }
            if late {
                runtime.started -= WARM_FRAME;
                assert!(runtime.finish(None).is_none());
                let handoff = runtime.status.handoff_mono_time;
                assert!(runtime.collect(Ok(result), false).is_none());
                assert_eq!(runtime.status.handoff_mono_time, handoff);
            } else {
                test.results.send(Ok(result)).unwrap();
                assert_eq!(
                    runtime.finish(Some(prediction(STANDBY))).unwrap().plan[0][0],
                    STANDBY
                );
            }
            assert!(runtime.detail.contains("INFER_FAILED"));
            assert!(runtime.grid8_receipt().is_none() && runtime.grid8_noo().is_none());
            assert!(runtime.status.parallax.is_none() && !runtime.status.validated);
            assert_eq!(runtime.status.decision.source, Source::Native);
            assert!(runtime.model.as_ref().unwrap().adapter.reset_next());
            assert!(runtime.cancel.is_some() && !runtime.abandoned);
            assert!(test.fault_exists());
        }
    }

    #[test]
    fn r2_without_qualified_motion_stays_native_and_requires_a_fresh_reset() {
        let mut test = TestRuntime::new();
        let (mut model, _peer) = model();
        let profile = Grid8::NooV8R2;
        model.client.session = crate::session_contract::SessionContract::negotiated(
            serde_json::to_value(profile.spec().unwrap()).unwrap(),
            crate::wire::Version::V2,
            Some(profile),
        )
        .unwrap();
        model.adapter = Adapter::for_session(&model.client.session).unwrap();
        let packed = model
            .adapter
            .prepare_session(
                &vec![0; contract::WARPED_BYTES],
                [0.; 8],
                [1., 0.],
                [0.; 2],
                &[0.; 47],
                profile.packed_count(),
            )
            .unwrap();
        assert_eq!(packed.len(), profile.packed_count());
        model
            .adapter
            .parse(
                &vec![0.; crate::px420_wire::REPLY],
                Deadline::after(WARM_FRAME).unwrap(),
            )
            .unwrap();
        assert!(!model.adapter.reset_next());
        test.runtime.model = Some(model);
        test.runtime.small_runs = 3;
        test.runtime.grid8 = Some((profile, 123));
        test.runtime.selected_sha = profile.model().into();
        test.activate();
        test.begin(FRAME, true);
        assert!(test.work.try_recv().is_err());
        assert_eq!(test.runtime.status.decision.source, Source::Native);
        assert!(test.runtime.model.as_ref().unwrap().adapter.reset_next());
        assert!(test.runtime.grid8_receipt().is_none());
    }

    #[test]
    fn noo_read_overlaps_warp_and_cannot_escape_a_failed_frame() {
        use crate::px420_wire as px;
        use openpilot_mapsd::output::{Map, MAP_BYTES};
        for (mode, fail, wrong_route) in [
            (Grid8::Px421, false, false),
            (Grid8::NooV8, true, false),
            (Grid8::NooV8, false, false),
            (Grid8::NooV8, false, true),
        ] {
            let mut test = TestRuntime::new();
            let (mut model, _peer) = model();
            model.client.session = crate::session_contract::SessionContract::negotiated(
                serde_json::to_value(crate::parallax::spec().unwrap()).unwrap(),
                crate::wire::Version::V2,
                Some(mode),
            )
            .unwrap();
            model.adapter = Adapter::for_session(&model.client.session).unwrap();
            let runtime = &mut test.runtime;
            runtime.model = Some(model);
            runtime.small_runs = 3;
            runtime.grid8 = Some((mode, 123));
            runtime.selected_sha = px::MODEL_SHA.into();
            let mut pending = None;
            let mut navigation = [0.; 47];
            navigation[10] = 1.;
            let now = crate::now_ns();
            runtime.begin_with_parallax(
                FrameInput {
                    controls: runtime.controls,
                    frame: FRAME,
                    source_sof: 0,
                    prepare_only: false,
                    camera_ready: true,
                    reverse: false,
                    desire: [0.; 8],
                    traffic: [1., 0.],
                    action: [0.; 2],
                    navigation,
                    navigation_mode: 1,
                    speed: 10.,
                    route_id: 123,
                    route_changed_ns: now,
                },
                |dest| {
                    if mode == Grid8::NooV8 {
                        let Ok(Work::ReadNoo(reply)) = test.work.try_recv() else {
                            panic!("map read must start before warp")
                        };
                        if fail {
                            pending = Some(reply);
                            return Err(Error::Contract("failed warp"));
                        }
                        reply
                            .send(Some(Map {
                                route_id: if wrong_route { 124 } else { 123 },
                                valid: true,
                                rendered_ns: now,
                                image: vec![7; MAP_BYTES],
                            }))
                            .unwrap();
                    } else {
                        assert!(test.work.try_recv().is_err());
                    }
                    dest.fill(137);
                    Ok(())
                },
                || None,
            );
            if fail {
                assert!(pending.unwrap().send(None).is_err());
                assert!(test.work.try_recv().is_err());
                continue;
            }
            let Ok(Work::Infer { warped, packed, .. }) = test.work.try_recv() else {
                panic!("missing current frame")
            };
            assert!(warped.unwrap().iter().all(|&x| x == 137));
            assert_eq!(packed.len(), mode.packed_count());
            if mode == Grid8::NooV8 {
                if wrong_route {
                    assert!(packed[px::ROUTE..].iter().all(|&x| x == 0.));
                } else {
                    assert_eq!(packed[px::ROUTE + 3], 123.);
                    assert_eq!(packed[px::COMMAND + 10], 1.);
                    assert_eq!(packed[px::PIXELS], 0x0707 as f32);
                }
            }
        }
    }

    #[test]
    fn parallax_action_only_on_a_valid_current_active_sub_50ms_frame() {
        for (active, same, elapsed, valid, accept) in [
            (true, true, 49, true, true),
            (true, true, 50, true, false),
            (false, true, 28, true, false),
            (true, false, 28, true, false),
            (true, true, 28, false, false),
        ] {
            let mut test = TestRuntime::new();
            let (mut model, _peer) = model();
            if active {
                test.activate();
            }
            test.submit(FRAME, FRAME_BUDGET_NS);
            let runtime = &mut test.runtime;
            runtime.jetson_peer = true;
            runtime.selected_sha = crate::jetson_pick::PARALLAX_SHA.into();
            runtime.grid8 = Some((Grid8::Px421, 123));
            model.client.session.grid8 = Some(Grid8::Px421);
            runtime.status.validated = valid;
            runtime.started = Instant::now();
            if !same {
                runtime.frame += 1;
            }
            model.adapter.policy = Some(crate::parallax::Action {
                mode: 3,
                acceleration: 0.2,
                curvature: 0.003,
                should_stop: false,
            });
            runtime.collect(Ok(complete(model, FRAME, 0, elapsed)), false);
            assert_eq!(runtime.status.parallax.is_some(), accept);
            assert_eq!(runtime.grid8_receipt().is_some(), accept);
            runtime.lost(Error::Closed);
            assert!(runtime.status.parallax.is_none());
            assert_eq!(runtime.grid8_receipt(), None);
            assert_eq!(runtime.grid8_profile(), None);
        }
    }

    #[test]
    fn grid8_drain_or_shadow_is_not_a_publication_timeout() {
        for shadow in [false, true] {
            let mut test = TestRuntime::new();
            if !shadow {
                test.activate();
            }
            test.submit(FRAME, FRAME_BUDGET_NS);
            if shadow {
                test.activate();
            } else {
                test.runtime.pending.as_mut().unwrap().handed_off = true;
            }
            let (mut model, _peer) = model();
            model.client.session.grid8 = Some(Grid8::NooV8);
            let runtime = &mut test.runtime;
            runtime.jetson_peer = true;
            runtime.selected_sha = crate::jetson_pick::PARALLAX_SHA.into();
            runtime.grid8 = Some((Grid8::NooV8, 1));
            runtime.status.validated = true;
            runtime.started = Instant::now();
            runtime.collect(Ok(complete(model, FRAME, 0, 25)), false);
            assert!(runtime.grid8_receipt().is_none());
            assert!(runtime.valid_at_publish());
            assert!(runtime.model.is_some());
            assert_eq!(runtime.grid8_profile(), Some(Grid8::NooV8));
            assert!(!test.fault_exists());
        }
    }

    #[test]
    fn grid8_serialization_deadline_only_rejects_the_current_active_prefix() {
        let mut test = TestRuntime::new();
        test.activate();
        test.submit(FRAME, FRAME_BUDGET_NS);
        let runtime = &mut test.runtime;
        runtime.grid8 = Some((Grid8::NooV8, 1));
        let start = Instant::now() - WARM_FRAME;
        assert!(runtime.grid8_on_time(start));
        runtime.grid8_current = true;
        assert!(runtime.valid_at_publish());
        assert!(!runtime.grid8_on_time(start));
        assert_eq!(runtime.status.decision.source, Source::Native);
        assert!(runtime.grid8_receipt().is_none());
        assert!(runtime.grid8_noo().is_none());
    }

    #[test]
    fn grid8_expired_prefix_returns_to_native_before_publication() {
        let mut test = TestRuntime::new();
        test.activate();
        test.submit(FRAME, FRAME_BUDGET_NS);
        let (mut model, _peer) = model();
        model.client.session.grid8 = Some(Grid8::NooV8);
        let runtime = &mut test.runtime;
        runtime.jetson_peer = true;
        runtime.selected_sha = crate::jetson_pick::PARALLAX_SHA.into();
        runtime.grid8 = Some((Grid8::NooV8, 1));
        runtime.status.validated = true;
        runtime.started = Instant::now();
        test.results
            .send(Ok(complete(model, FRAME, 0, 50)))
            .unwrap();
        assert!(runtime.finish(None).is_none());
        assert_eq!(runtime.status.decision.source, Source::Native);
        assert_eq!(runtime.grid8_receipt(), None);
        assert!(runtime.grid8_noo().is_none());
    }

    #[test]
    fn link_warning_keeps_the_measured_frame_until_the_next_event() {
        let mut test = TestRuntime::new();
        let (mut model, _peer) = model();
        test.activate();
        for (frame, elapsed, kind, warned_frame, warned_ms) in [
            (28177, 59, "delay", 28177, 59.0),
            (28178, 38, "delay", 28177, 59.0),
            (28179, 61, "delay", 28179, 61.0),
            (28180, 66, "unstable", 28180, 66.0),
            (28181, 72, "unstable", 28181, 72.0),
        ] {
            test.submit(frame, FRAME_BUDGET_NS);
            let result = complete(model, frame, 0, elapsed);
            test.runtime.collect(Ok(result), false);
            let status = &test.runtime.status;
            assert_eq!(status.execution_ms, elapsed as f64);
            let warning = status.link_warning.unwrap();
            assert_eq!(warning.kind, kind);
            assert_eq!(warning.frame_id, warned_frame);
            assert_eq!(warning.execution_ms, Some(warned_ms));
            model = test.runtime.model.take().unwrap();
        }
        test.runtime.lost(Error::Deadline);
        assert_eq!(test.runtime.status.link_warning.unwrap().execution_ms, None);
        let warning = test.runtime.status.link_warning.unwrap();
        let handoff = test.runtime.status.handoff_mono_time;
        assert_ne!(handoff, 0);
        test.runtime.retry_at = Instant::now();
        test.begin(28182, false);
        assert!(matches!(test.work.try_recv(), Ok(Work::Connect(_))));
        test.runtime.collect(Ok(Complete::Connected(model)), false);
        let retained = test.runtime.status.link_warning.unwrap();
        assert_eq!(retained.observed_at, warning.observed_at);
        assert_eq!(retained.frame_id, warning.frame_id);
        assert_eq!(retained.kind, "unstable");
        assert_eq!(test.runtime.status.handoff_mono_time, handoff);
        assert!(test.fault_exists());
    }

    #[test]
    fn delay_voice_for_a_primary_timeout_preserves_loss_and_excludes_early_disconnects() {
        for (remaining, audible) in [(0, true), (149_000_000, false)] {
            let mut test = TestRuntime::new();
            test.activate();
            test.runtime.jetson_peer = true;
            test.submit(FRAME, remaining);
            test.runtime.frame_failed(Error::Deadline);
            assert_eq!(test.runtime.status.delay_mono_time != 0, audible);
            assert!(test.fault_exists());
        }
    }

    #[test]
    fn voice_marks_only_slow_primary_jetson_work_and_clears_on_connect() {
        for (jetson, primary, elapsed, audible) in [
            (true, true, 49_999_999, false),
            (true, true, 50_000_000, true),
            (true, true, 51_000_000, true),
            (false, true, 51_000_000, false),
            (true, false, 51_000_000, false),
        ] {
            let mut test = TestRuntime::new();
            let (mut peer, _stream) = model();
            assert!(peer.client.jetson_peer);
            peer.client.jetson_peer = jetson;
            test.runtime.status.delay_mono_time = 999;
            test.runtime.connecting = true;
            test.runtime.collect(Ok(Complete::Connected(peer)), false);
            assert_eq!(test.runtime.status.delay_mono_time, 0);
            if primary {
                test.activate();
            }
            test.submit(FRAME, 90_000_000);
            let done = test.runtime.deadline.0 - FRAME_BUDGET_NS + elapsed;
            let mut result = complete(test.runtime.model.take().unwrap(), FRAME, done, 0);
            if let Complete::Inferred { stages, .. } = &mut result {
                stages.roundtrip = Duration::from_nanos(elapsed);
            }
            test.runtime.collect(Ok(result), false);
            assert_eq!(
                test.runtime.status.delay_mono_time,
                if audible { done } else { 0 }
            );
        }
    }

    #[test]
    fn standby_prioritizes_a_queued_on_time_peer_and_hands_off_a_51_ms_reply() {
        for elapsed_ms in [50, 51] {
            let mut test = TestRuntime::new();
            let (model, _peer) = model();
            test.runtime.cancel = Some(model.client.cancel_handle().unwrap());
            test.activate();
            // Call finish after the soft cutoff but with time left on the RPC.
            test.submit(FRAME, 80_000_000);
            let completed_ns = test.runtime.deadline.0 - (150 - elapsed_ms) * 1_000_000;
            test.results
                .send(Ok(complete(model, FRAME, completed_ns, elapsed_ms)))
                .unwrap();
            let output = test
                .runtime
                .finish_with_standby(prediction(STANDBY))
                .unwrap();
            assert_eq!(test.runtime.small_runs, 1);
            assert!(test.runtime.pending.is_none());
            assert!(test.runtime.cancel.is_some());
            assert!(!test.fault_exists());
            if elapsed_ms == 50 {
                assert_eq!(test.runtime.status.handoff_mono_time, 0);
                assert_eq!(output.plan[0][0], PEER);
                assert_eq!(test.runtime.status.decision.source, Source::Jetlink);
                assert!(test.runtime.status.link_warning.is_none());
            } else {
                assert_ne!(test.runtime.status.handoff_mono_time, 0);
                assert_eq!(output.plan[0][0], STANDBY);
                assert_eq!(test.runtime.status.decision.source, Source::Native);
                assert_eq!(test.runtime.status.link_warning.unwrap().kind, "delay");
                assert!(test.runtime.model.is_some());
                assert!(!test.runtime.probe_passed);
                assert_eq!(test.runtime.shadow_streak, 0);
            }
        }
    }

    #[test]
    fn standby_drains_the_original_rpc_before_accepting_new_work() {
        let mut test = TestRuntime::new();
        let (model, _peer) = model();
        test.runtime.jetson_peer = true;
        test.runtime.cancel = Some(model.client.cancel_handle().unwrap());
        test.activate();
        test.submit(FRAME, 80_000_000);
        test.runtime.warn_link("delay", FRAME - 1, Some(55.0));
        let deadline = test.runtime.deadline.0;
        let output = test
            .runtime
            .finish_with_standby(prediction(STANDBY))
            .unwrap();
        assert_eq!(output.plan[0][0], STANDBY);
        assert_eq!(test.runtime.status.decision.source, Source::Native);
        assert_eq!(
            test.runtime.status.link_warning.unwrap().frame_id,
            FRAME - 1
        );
        assert!(!test.fault_exists());
        test.begin(FRAME + 1, true);
        assert!(matches!(test.work.try_recv(), Err(TryRecvError::Empty)));
        let pending = test.runtime.pending.as_ref().unwrap();
        assert!(pending.handed_off);
        assert_eq!(pending.deadline.0, deadline);
        let announced = test.runtime.status.delay_mono_time;
        assert_ne!(announced, 0);
        // Collect after the original deadline, while the worker's stamp
        // still shows that its result completed within the original budget.
        let expired = crate::now_ns() - 1;
        test.runtime.pending.as_mut().unwrap().deadline = Deadline(expired);
        test.results
            .send(Ok(complete(model, FRAME, expired - 99_000_000, 51)))
            .unwrap();
        test.begin(FRAME + 2, false);
        assert!(test.runtime.pending.is_none());
        assert_eq!(test.runtime.status.delay_mono_time, announced);
        assert!(test.runtime.model.is_some());
        assert!(test.runtime.cancel.is_some());
        assert_eq!(test.runtime.status.decision.source, Source::Native);
        assert!(!test.fault_exists());
        assert!(test.runtime.speed.recent.is_empty());
        assert_eq!(test.runtime.shadow_streak, 0);
    }

    #[test]
    fn deferred_active_failure_keeps_the_original_fault_and_rejects_stale_results() {
        for case in [
            "rpc error",
            "wrong frame",
            "late response",
            "missing response",
        ] {
            let mut test = TestRuntime::new();
            let (model, _peer) = model();
            test.runtime.cancel = Some(model.client.cancel_handle().unwrap());
            test.activate();
            test.submit(FRAME, 80_000_000);
            assert!(test
                .runtime
                .finish_with_standby(prediction(STANDBY))
                .is_some());
            let deadline = test.runtime.pending.as_ref().unwrap().deadline.0;
            let stale = match case {
                "rpc error" => {
                    test.results.send(Err(Error::Closed)).unwrap();
                    None
                }
                "wrong frame" => {
                    test.results
                        .send(Ok(complete(model, FRAME + 1, deadline - 1, 149)))
                        .unwrap();
                    None
                }
                "late response" => {
                    test.results
                        .send(Ok(complete(model, FRAME, deadline + 1, 151)))
                        .unwrap();
                    None
                }
                _ => {
                    test.runtime.pending.as_mut().unwrap().deadline = Deadline(0);
                    Some(model)
                }
            };
            test.begin(FRAME + 1, true);
            test.assert_active_loss();
            assert!(matches!(test.work.try_recv(), Err(TryRecvError::Empty)));
            if let Some(model) = stale {
                assert!(test.runtime.pending.is_some());
                test.results
                    .send(Ok(complete(model, FRAME, deadline, 150)))
                    .unwrap();
                test.begin(FRAME + 2, true);
                assert!(test.runtime.pending.is_none());
                assert!(test.runtime.model.is_none());
                assert!(test.runtime.cancel.is_none());
                assert!(test.fault_exists());
                assert_eq!(test.runtime.status.link_warning.unwrap().frame_id, FRAME);
                assert_eq!(test.runtime.shadow_streak, 0);
            }
        }
    }

    #[test]
    fn legacy_finish_preserves_native_pass_through_and_the_normal_wait() {
        let mut test = TestRuntime::new();
        let output = test.runtime.finish(Some(prediction(STANDBY))).unwrap();
        assert_eq!(output.plan[0][0], STANDBY);
        assert_eq!(test.runtime.small_runs, 1);
        let (model, _peer) = model();
        test.activate();
        test.submit(FRAME, 80_000_000);
        let completed_ns = test.runtime.deadline.0 - 99_000_000;
        test.results
            .send(Ok(complete(model, FRAME, completed_ns, 51)))
            .unwrap();
        let output = test.runtime.finish(Some(prediction(STANDBY))).unwrap();
        assert_eq!(output.plan[0][0], PEER);
        assert_eq!(test.runtime.status.decision.source, Source::Jetlink);
        assert_eq!(test.runtime.small_runs, 2);
        assert!(!test.fault_exists());
        test.submit(FRAME, 0);
        assert!(test.runtime.finish(None).is_none());
        test.assert_active_loss();
        assert_eq!(test.runtime.small_runs, 2);
    }

    #[test]
    fn missing_active_submission_still_faults_with_a_ready_standby() {
        let mut test = TestRuntime::new();
        test.activate();
        test.runtime.frame = FRAME;
        let output = test
            .runtime
            .finish_with_standby(prediction(STANDBY))
            .unwrap();
        assert_eq!(output.plan[0][0], STANDBY);
        test.assert_active_loss();
        assert_eq!(test.runtime.small_runs, 1);
    }

    #[test]
    fn leaving_on_average_requires_a_new_run_of_shadow_frames() {
        let mut test = TestRuntime::new();
        let (mut model, _peer) = model();
        test.activate();
        for frame in 0..SpeedGate::LEAVE_FRAMES as u32 {
            test.submit(frame, FRAME_BUDGET_NS);
            assert!(test
                .runtime
                .collect(Ok(complete(model, frame, 0, 70)), false)
                .is_some());
            model = test.runtime.model.take().unwrap();
        }
        assert!(test.runtime.speed.too_slow().is_some());
        test.runtime.update_source(true);
        assert_eq!(test.runtime.status.decision.source, Source::Native);
        assert!(test.runtime.speed.recent.is_empty());
        assert!(!test.runtime.probe_passed);
        for frame in 0..WARM_JOIN_FRAMES {
            test.submit(frame, FRAME_BUDGET_NS);
            assert!(test
                .runtime
                .collect(Ok(complete(model, frame, 0, 20)), false)
                .is_some());
            model = test.runtime.model.take().unwrap();
            test.runtime.update_source(true);
            assert_eq!(
                test.runtime.status.decision.source,
                if frame + 1 == WARM_JOIN_FRAMES {
                    Source::Jetlink
                } else {
                    Source::Native
                },
            );
        }
        assert_eq!(test.runtime.shadow_streak, 0);
    }

    #[test]
    fn speed_gate_keeps_a_fast_peer_and_benches_a_slow_one() {
        let mut gate = SpeedGate::default();
        for _ in 0..19 {
            gate.record(45.);
        }
        assert!(!gate.may_join(), "too few frames to judge");
        gate.record(45.);
        assert!(gate.may_join());
        // The user's N16 on a Snapdragon 8 Gen 2 (route cb4): 45.5 ms on
        // average, one frame in thirty over 50 ms, a rare one near 97 ms.
        for i in 0..80 {
            gate.record(match i % 30 {
                0 => 52.,
                15 if i == 45 => 97.,
                _ => 45.5,
            });
        }
        assert!(
            gate.too_slow().is_none(),
            "a rare slow frame never benches it"
        );
        for _ in 0..20 {
            gate.record(45.5);
        }
        assert!(gate.may_join());
        // N16 on a Legion Y700's GPU.
        let mut slow = SpeedGate::default();
        for _ in 0..40 {
            slow.record(70.);
        }
        assert!(!slow.may_join());
        assert!(slow
            .too_slow()
            .is_some_and(|mean| (mean - 70.).abs() < 1e-9));
        slow.clear();
        assert!(slow.too_slow().is_none());
    }

    #[test]
    fn slow_frame_line_keeps_the_total_first_and_names_each_stage() {
        let stages = Stages {
            warp: Duration::from_micros(4_200),
            handoff: Duration::from_micros(300),
            roundtrip: Duration::from_micros(57_000),
            parse: Duration::from_micros(1_500),
        };
        assert_eq!(stages.total(), Duration::from_micros(63_000));
        assert_eq!(
            slow_frame_line(812, &stages),
            "Jetlink slow frame 812: 63.0 ms; warp 4.2, handoff 0.3, roundtrip 57.0, parse 1.5"
        );
    }
}
