pub mod maintenance;
use crate::{
    contract::{self, Identity},
    fault::{Diagnostics, Disconnect, FrameTrace, HelloTrace, OwnerTimes},
    rpc, Deadline, Error,
};
use openpilot_logging::{log_site, producer::Factory, runtime::RuntimeDiagnostics, Number};
use std::{
    fs,
    io::Read,
    net::Shutdown,
    os::unix::{
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc, Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

/// carrot's jetlink client FRAME_TIMEOUT: past it the far end is gone, not slow.
const FRAME_TIMEOUT: Duration = Duration::from_secs(3);

pub trait Backend: Send + 'static {
    /// Audio routing hint from HELLO. Never used for admission or control.
    fn jetson_peer(&self) -> bool;
    fn after_reply(&mut self) -> Result<(), Error> {
        Ok(())
    }
    #[doc(hidden)]
    fn after_primary(
        &mut self,
        _aux_until: Option<Deadline>,
        _trace: &mut FrameTrace,
    ) -> Result<(), Error> {
        self.after_reply()
    }
    fn idle(&mut self) -> Result<(), Error> {
        Ok(())
    }
    /// Called once per accepted modeld connection, before any frame.
    fn session_start(&mut self, _generation: [u8; 16]) -> Result<(), Error> {
        Ok(())
    }
    fn source_sof(&mut self, _source_sof: u64) {}
    /// The peer's own report for the last answered frame, in ms: inference,
    /// time queued before it, and its total.
    fn last_timings(&self) -> Option<[f64; 3]> {
        None
    }
    fn session_contract(&self) -> &crate::session_contract::SessionContract {
        crate::session_contract::SessionContract::native_default()
    }
    fn connect(&mut self) -> Result<Identity, Error>;
    fn infer(
        &mut self,
        frame: u32,
        warped: &[u8],
        packed: &[f32],
        deadline: Deadline,
        reset: bool,
    ) -> Result<Vec<f32>, Error>;
    #[doc(hidden)]
    fn infer_traced(
        &mut self,
        frame: u32,
        warped: &[u8],
        packed: &[f32],
        deadline: Deadline,
        reset: bool,
        _trace: &mut FrameTrace,
    ) -> Result<Vec<f32>, Error> {
        self.infer(frame, warped, packed, deadline, reset)
    }
    /// Last sequence (including idle/control messages) and terminal USB I/O direction.
    fn wire_diagnostic(&self) -> (Option<u32>, Option<&'static str>) {
        (None, None)
    }
    /// The step a connection that never became ready had reached.
    #[doc(hidden)]
    fn hello_diagnostic(&self) -> HelloTrace {
        HelloTrace::default()
    }
    fn dead(&self) -> bool;
    fn close(&mut self);
}
#[derive(Default)]
pub struct GadgetOwner {
    enabled: bool,
}
impl GadgetOwner {
    pub fn enabled(&self) -> bool {
        self.enabled
    }
    pub fn enable(
        &mut self,
        egpu_present: bool,
        setup: impl FnOnce() -> Result<(), Error>,
    ) -> Result<(), Error> {
        if self.enabled {
            return Ok(());
        }
        if egpu_present {
            return Err(Error::Contract("eGPU owns USB"));
        }
        setup()?;
        self.enabled = true;
        Ok(())
    }
    pub fn disable(&mut self, teardown: impl FnOnce() -> Result<(), Error>) -> Result<(), Error> {
        if !self.enabled {
            return Ok(());
        }
        teardown()?;
        self.enabled = false;
        Ok(())
    }
}

pub fn infer_request(
    backend: &mut impl Backend,
    generation: [u8; 16],
    payload: &[u8],
) -> Result<(Vec<u8>, Deadline, Duration), Error> {
    let mut trace = FrameTrace::new(request_frame(payload).unwrap_or_default());
    infer_request_traced(backend, generation, payload, &mut trace)
}

fn request_frame(payload: &[u8]) -> Option<u32> {
    if payload.first() != Some(&b'I') {
        return None;
    }
    Some(u32::from_le_bytes(payload.get(17..21)?.try_into().ok()?))
}

fn infer_request_traced(
    backend: &mut impl Backend,
    generation: [u8; 16],
    payload: &[u8],
    trace: &mut FrameTrace,
) -> Result<(Vec<u8>, Deadline, Duration), Error> {
    trace.stage("owner_request_validation");
    let packed_count = backend.session_contract().packed_count();
    let base = 1 + rpc::REQUEST_BYTES + contract::WARPED_BYTES + packed_count * 4;
    if ![base, base + 8].contains(&payload.len()) || payload[0] != b'I' {
        return Err(Error::Contract("inference request"));
    }
    if payload[1..17] != generation || payload[29] > 1 {
        return Err(Error::Contract("request identity/reset"));
    }
    let frame = u32::from_le_bytes(
        payload[17..21]
            .try_into()
            .map_err(|_| Error::Contract("frame"))?,
    );
    let deadline = Deadline(u64::from_le_bytes(
        payload[21..29]
            .try_into()
            .map_err(|_| Error::Contract("deadline"))?,
    ));
    if deadline.remaining()? > Duration::from_nanos(crate::runtime::FRAME_BUDGET_NS) {
        return Err(Error::Contract("frame budget exceeds the modeld limit"));
    }
    let offset = 1 + rpc::REQUEST_BYTES;
    let warped = &payload[offset..offset + contract::WARPED_BYTES];
    let packed = rpc::decode_floats(&payload[offset + contract::WARPED_BYTES..base])?;
    let source_sof = if payload.len() == base + 8 {
        u64::from_le_bytes(
            payload[base..]
                .try_into()
                .map_err(|_| Error::Contract("source SOF"))?,
        )
    } else {
        0
    };
    backend.source_sof(source_sof);
    backend.session_contract().check_input(warped, &packed)?;
    // The peer gets carrot's FRAME_TIMEOUT, not modeld's frame budget. A frame
    // that misses the budget is one dropped frame for modeld, which leaves and
    // joins again; only a stall this long means the far end is gone. Using the
    // 50 ms budget here closed the link, and the phone saw the cable drop and
    // come back every 20-30 s.
    let link = Deadline::after(FRAME_TIMEOUT)?;
    let exchange_started = Instant::now();
    trace.stage("peer_exchange");
    let result = backend.infer_traced(frame, warped, &packed, link, payload[29] == 1, trace);
    let exchange = exchange_started.elapsed();
    trace.stage("owner_output_validation");
    let (kind, output) = match result {
        Err(error @ (Error::SlowFrame | Error::R2InferFailed))
            if backend.session_contract().grid8 == Some(crate::px420_wire::Profile::NooV8R2) =>
        {
            // Local receipts only. Neither can carry a driving prediction.
            let kind = if matches!(error, Error::R2InferFailed) {
                rpc::INFER_FAILED
            } else {
                rpc::SLOW_FRAME
            };
            (kind, Vec::new())
        }
        result => {
            let output = result?;
            backend.session_contract().check_output(&output)?;
            (b'R', output)
        }
    };
    deadline.remaining()?;
    let mut response = Vec::with_capacity(21 + output.len() * 4);
    response.push(kind);
    response.extend(generation);
    response.extend(frame.to_le_bytes());
    for value in output {
        response.extend(value.to_le_bytes());
    }
    Ok((response, deadline, exchange))
}

fn reply_auxiliary_deadline(kind: u8, stream: &UnixStream, deadline: Deadline) -> Option<Deadline> {
    if kind == b'R' {
        auxiliary_deadline(stream, deadline)
    } else {
        // Return an already-expired deadline so aux_schedule applies its 100 ms
        // backoff after a late ('S') or failed ('F') reply without sending anything.
        Some(Deadline(0))
    }
}

fn auxiliary_deadline(stream: &UnixStream, deadline: Deadline) -> Option<Deadline> {
    use rustix::event::{poll, PollFd, PollFlags, Timespec};
    // A readable socket (including EOF) has priority over post-reply work.
    let mut fds = [PollFd::new(stream, PollFlags::IN)];
    let nowait = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    if poll(&mut fds, Some(&nowait)).ok()? != 0 {
        return None;
    }
    let time_after_target =
        crate::runtime::FRAME_BUDGET_NS - crate::runtime::WARM_FRAME.as_nanos() as u64;
    Some(Deadline(deadline.0.checked_sub(time_after_target)?))
}

fn thread_cpu_ms() -> f64 {
    let now = rustix::time::clock_gettime(rustix::time::ClockId::ThreadCPUTime);
    (now.tv_sec as f64 + now.tv_nsec as f64 * 1e-9) * 1000.0
}

/// One answered frame as carrot's daemon.py records it in `runtimeTiming`
/// (component `jetlinkd`), with the same metric names where the meaning is the
/// same. `ipc_receive_ms` includes the normal idle wait for modeld's request.
struct FrameTimes {
    receive_ms: f64,
    request_bytes: usize,
    exchange_ms: f64,
    reply_ms: f64,
    tail_ms: f64,
    loop_ms: f64,
    cpu_ms: f64,
    peer: Option<[f64; 3]>,
}
impl FrameTimes {
    fn metrics(&self) -> Vec<(String, Number)> {
        let mut metrics = vec![
            ("ipc_receive_ms", Number::Float(self.receive_ms)),
            (
                "ipc_request_bytes",
                Number::Integer(i64::try_from(self.request_bytes).unwrap_or(i64::MAX)),
            ),
            ("usb_exchange_ms", Number::Float(self.exchange_ms)),
            ("ipc_reply_ms", Number::Float(self.reply_ms)),
            ("reply_tail_ms", Number::Float(self.tail_ms)),
            ("loop_ms", Number::Float(self.loop_ms)),
            ("thread_cpu_ms", Number::Float(self.cpu_ms)),
        ];
        if let Some([gpu, queue, total]) = self.peer {
            metrics.extend([
                ("server_gpu_ms", Number::Float(gpu)),
                ("server_queue_ms", Number::Float(queue)),
                ("server_total_ms", Number::Float(total)),
            ]);
        }
        metrics
            .into_iter()
            .map(|(name, value)| (name.to_owned(), value))
            .collect()
    }
}

/// Connections started since the last one that became ready. Diagnostics only.
static HELLO_ATTEMPT: AtomicU32 = AtomicU32::new(0);

/// An r2 reply normally takes about 36 ms here. Report from this point, short
/// of the 50 ms that `primary_slow` covers. Phones often need longer than this.
const NEAR_SLOW: Duration = Duration::from_millis(40);
/// modeld normally asks again about 14 ms after a reply. Silence for a whole
/// frame period means it missed a camera frame.
const REQUEST_GAP_NS: u64 = crate::runtime::WARM_FRAME.as_nanos() as u64;

/// Evidence for a frame that was slow for modeld but not for the owner. The
/// two processes see different clocks run out, so the owner keeps the last
/// answered frame until the next request shows that modeld did not follow on.
#[derive(Default)]
struct SlowWatch {
    last: Option<(FrameTrace, OwnerTimes)>,
    gap: Option<(FrameTrace, OwnerTimes)>,
    logged: Option<Instant>,
    suppressed: u32,
}
impl SlowWatch {
    /// A new model connection says nothing about the previous one's frames.
    fn connected(&mut self) {
        self.last = None;
    }
    /// Only sets the evidence aside; `flush` writes it after the reply.
    fn request(&mut self, frame: u32, received_ns: u64) {
        self.gap = self.last.take().and_then(|(trace, mut times)| {
            let gap = received_ns.saturating_sub(times.replied_ns);
            (gap >= REQUEST_GAP_NS).then(|| {
                times.request_gap_ms = Some(gap as f64 / 1e6);
                times.next_frame_id = Some(frame);
                (trace, times)
            })
        });
    }
    fn answered(&mut self, trace: FrameTrace, times: OwnerTimes) {
        // Failed frames have their own records, with every stage.
        self.last = (trace.peer_status == Some(0)).then_some((trace, times));
    }
    fn flush(&mut self, failures: &Diagnostics) {
        if let Some((trace, times)) = self.gap.take() {
            self.record(failures, trace, times);
        }
    }
    /// At most one `primary_slow_owner` a second.
    fn record(&mut self, failures: &Diagnostics, mut trace: FrameTrace, mut times: OwnerTimes) {
        if self
            .logged
            .is_some_and(|at| at.elapsed() < Duration::from_secs(1))
        {
            self.suppressed = self.suppressed.saturating_add(1);
            return;
        }
        self.logged = Some(Instant::now());
        times.suppressed = Some(std::mem::take(&mut self.suppressed)).filter(|n| *n != 0);
        trace.owner = Some(times);
        failures.record(trace, "primary_slow_owner", None);
    }
}

struct OwnerLog<'a> {
    failures: &'a Diagnostics,
    phase: &'static str,
    last_frame_id: Option<u32>,
    last_peer_status: Option<u32>,
}

impl OwnerLog<'_> {
    fn reason(
        &self,
        error: Option<&Error>,
        teardown: Option<bool>,
        usb: Option<&'static str>,
    ) -> &'static str {
        if let Some(detached) = teardown {
            return if detached { "detach" } else { "owner_exit" };
        }
        match error {
            None => "owner_exit",
            Some(Error::Contract(
                "model picked on the comma" | "parked Orin model preparation requested",
            )) => "picked_in_park",
            _ if self.phase == "hello" => "hello_failed",
            _ if self.phase == "primary" && self.last_peer_status.is_some_and(|s| s != 0) => {
                "peer_status"
            }
            Some(Error::Deadline) if self.phase == "idle" => "idle_timeout",
            Some(Error::Io(e))
                if self.phase == "idle"
                    && matches!(
                        e.kind(),
                        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                    ) =>
            {
                "idle_timeout"
            }
            Some(Error::Deadline) => "deadline",
            _ => usb.unwrap_or(self.phase),
        }
    }
}

pub struct Server {
    stop: Arc<AtomicBool>,
    teardown: Arc<std::sync::OnceLock<bool>>,
    connection: Arc<Mutex<Option<UnixStream>>>,
    done: mpsc::Receiver<Result<(), Error>>,
    worker: Option<JoinHandle<()>>,
    pub ready: Arc<AtomicBool>,
    pub error: Arc<Mutex<String>>,
    pub generation: [u8; 16],
    path: PathBuf,
    stop_invoked: bool,
}
impl Server {
    /// Starts only the local worker. The caller owns gadget setup and the process lock.
    pub fn spawn(mut backend: impl Backend, path: &Path) -> Result<Self, Error> {
        let mut generation = [0; 16];
        fs::File::open("/dev/urandom")?.read_exact(&mut generation)?;
        let stop = Arc::new(AtomicBool::new(false));
        let ready = Arc::new(AtomicBool::new(false));
        let error = Arc::new(Mutex::new(String::new()));
        let worker_error = Arc::clone(&error);
        let connection = Arc::new(Mutex::new(None));
        let (done_tx, done) = mpsc::channel();
        let worker_stop = Arc::clone(&stop);
        let teardown = Arc::new(std::sync::OnceLock::new());
        let worker_teardown = Arc::clone(&teardown);
        let worker_ready = Arc::clone(&ready);
        let worker_connection = Arc::clone(&connection);
        let worker_path = path.to_owned();
        let failures = Diagnostics::start(path, "carrot-jetlink-owner-diagnostics.jsonl");
        let worker = thread::Builder::new()
            .name("jetlink-usb-owner".into())
            .spawn(move || {
                let started_ns = crate::now_ns();
                let attempt = HELLO_ATTEMPT
                    .fetch_add(1, Ordering::Relaxed)
                    .saturating_add(1);
                let mut log = OwnerLog {
                    failures: &failures,
                    phase: "hello",
                    last_frame_id: None,
                    last_peer_status: None,
                };
                let result = serve(
                    &mut backend,
                    &worker_path,
                    generation,
                    &worker_stop,
                    &worker_ready,
                    &worker_connection,
                    &mut log,
                );
                // A post-reply selector change exits serve before its normal
                // per-client cleanup. Release the cancellation clone now so
                // modeld sees EOF without waiting for the manager to stop us.
                if let Ok(mut slot) = worker_connection.lock() {
                    slot.take();
                }
                // Capture the initiating cause before publishing an error
                // that makes the manager cancel this same owner.
                let (last_wire_seq, usb) = backend.wire_diagnostic();
                let reason = log.reason(result.as_ref().err(), worker_teardown.get().copied(), usb);
                if let Err(error) = &result {
                    if let Ok(mut slot) = worker_error.lock() {
                        *slot = error.to_string().chars().take(240).collect();
                    }
                }
                worker_ready.store(false, Ordering::Release);
                let ended_ns = crate::now_ns();
                failures.disconnect(
                    Disconnect {
                        reason,
                        generation: rpc::encode_generation(generation),
                        phase: log.phase,
                        errno: match &result {
                            Err(Error::Io(e)) => e.raw_os_error(),
                            _ => None,
                        },
                        uptime_ns: ended_ns.saturating_sub(started_ns),
                        last_frame_id: log.last_frame_id,
                        last_wire_seq,
                        last_peer_status: log.last_peer_status,
                        parked: crate::park::in_park() || crate::park::offroad(),
                        onroad: openpilot_params::Params::for_runtime()
                            .ok()
                            .and_then(|p| p.get_bool("IsOnroad").ok()),
                        // A connection still in this phase never left it.
                        hello: (log.phase == "hello").then(|| {
                            backend.hello_diagnostic().failure(
                                result.as_ref().err(),
                                [started_ns, ended_ns],
                                attempt,
                            )
                        }),
                    },
                    result.as_ref().err(),
                );
                backend.close();
                if let Err(error) = done_tx.send(result) {
                    eprintln!("jetlink owner receiver closed: {error}");
                }
            })?;
        Ok(Self {
            stop,
            teardown,
            connection,
            done,
            worker: Some(worker),
            ready,
            error,
            generation,
            path: path.to_owned(),
            stop_invoked: false,
        })
    }
    /// Set before cancelling I/O so the resulting endpoint error is attributable.
    pub fn note_teardown(&self, detached: bool) {
        let _ = self.teardown.set(detached);
    }

    /// A kernel-stuck USB worker is detached after the bound; it never blocks modeld shutdown.
    pub fn stop(&mut self, timeout: Duration) -> Result<(), Error> {
        self.stop_invoked = true;
        self.stop.store(true, Ordering::Release);
        if let Some(connection) = self
            .connection
            .lock()
            .map_err(|_| Error::Contract("connection mutex poisoned"))?
            .take()
        {
            if let Err(error) = connection.shutdown(Shutdown::Both) {
                if error.kind() != std::io::ErrorKind::NotConnected {
                    return Err(error.into());
                }
            }
        }
        if self.worker.is_none() {
            return Ok(());
        }
        let worker_result = self
            .done
            .recv_timeout(timeout)
            .map_err(|_| Error::Deadline)?;
        if let Err(error) = worker_result {
            eprintln!("jetlink owner ended: {error}");
        }
        if let Some(worker) = self.worker.take() {
            worker
                .join()
                .map_err(|_| Error::Contract("owner worker panicked"))?;
        }
        match fs::remove_file(&self.path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        Ok(())
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        if !self.stop_invoked {
            if let Err(error) = self.stop(Duration::from_secs(2)) {
                eprintln!("jetlink owner stop: {error}");
            }
        }
    }
}
fn serve(
    backend: &mut impl Backend,
    path: &Path,
    generation: [u8; 16],
    stop: &AtomicBool,
    ready: &AtomicBool,
    connection: &Mutex<Option<UnixStream>>,
    log: &mut OwnerLog<'_>,
) -> Result<(), Error> {
    let failures = log.failures;
    let identity = backend.connect()?;
    HELLO_ATTEMPT.store(0, Ordering::Relaxed);
    log.phase = "owner_exit";
    if stop.load(Ordering::Acquire) {
        return Ok(());
    }
    // Never unlink a potentially live owner; the process-lock holder removes its stale socket before spawn.
    let listener = UnixListener::bind(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    listener.set_nonblocking(true)?;
    ready.store(true, Ordering::Release);
    // rlog evidence of where a frame's time went. A missing log sink only
    // loses the evidence; it never stops the link.
    let params = openpilot_params::Params::for_runtime().ok();
    let onroad = || {
        params
            .as_ref()
            .is_some_and(|params| params.get_bool("IsOnroad").unwrap_or(false))
    };
    let mut scheduling = crate::platform::OnroadScheduling::default();
    let mut logger = Factory::for_runtime().ok().map(|factory| factory.logger());
    let mut diagnostics =
        RuntimeDiagnostics::new("jetlinkd", 1.0).with_peak_metric("usb_exchange_ms");
    let mut aux_logged = None::<Instant>;
    let mut slow = SlowWatch::default();
    use crate::{park::r2, px420_wire::Profile};
    let private = path == Path::new(r2::SOCKET);
    let mut timing = if private && backend.session_contract().grid8 == Some(Profile::NooV8R2) {
        Some(fs::File::create_new(Path::new(r2::ROOT).join(format!(
            "peer-{}.jsonl",
            rpc::encode_generation(generation)
        )))?)
    } else {
        None
    };
    let maintenance = if backend.jetson_peer()
        && maintenance::updatable(
            backend.session_contract().grid8,
            &backend.session_contract().spec.sha256,
        ) {
        maintenance::listener(path)
    } else {
        None
    };
    while !stop.load(Ordering::Acquire) {
        if let Some(request) = maintenance::requested(&maintenance, generation) {
            return maintenance::hold(request, ready, stop, r2::update_allowed);
        }
        scheduling.update(onroad);
        let (mut stream, _) = match listener.accept() {
            Ok(pair) => pair,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                log.phase = "idle";
                backend.idle()?;
                log.phase = "owner_exit";
                thread::park_timeout(Duration::from_millis(5));
                continue;
            }
            Err(error) => return Err(error.into()),
        };
        *connection
            .lock()
            .map_err(|_| Error::Contract("connection mutex poisoned"))? = Some(stream.try_clone()?);
        let hello = rpc::recv_packet(&mut stream, Deadline::after(Duration::from_millis(500))?);
        if matches!(hello.as_deref(), Ok(b"H")) {
            log.phase = "session_start";
            backend.session_start(generation)?;
            log.phase = "owner_exit";
            let info = rpc::Hello {
                ready: true,
                jetson_peer: backend.jetson_peer(),
                generation: rpc::encode_generation(generation),
                spec: backend.session_contract().raw().clone(),
                protocol: backend.session_contract().version as u16,
                identity: identity.clone(),
                shared_input: true,
            };
            let mut reply = vec![b'J'];
            reply.extend(serde_json::to_vec(&info)?);
            if rpc::send_packet(
                &mut stream,
                &reply,
                Deadline::after(Duration::from_millis(500))?,
            )
            .is_ok()
            {
                let mut shared: Option<crate::shared_input::Reader> = None;
                let mut first_request = true;
                slow.connected();
                while !stop.load(Ordering::Acquire) {
                    if let Some(request) = maintenance::requested(&maintenance, generation) {
                        let _ = stream.shutdown(Shutdown::Both);
                        return maintenance::hold(request, ready, stop, r2::update_allowed);
                    }
                    scheduling.update(onroad);
                    let loop_started = Instant::now();
                    let cpu_started = thread_cpu_ms();
                    let payload = match rpc::recv_packet(
                        &mut stream,
                        Deadline::after(Duration::from_secs(1))?,
                    ) {
                        Ok(payload) => payload,
                        Err(_) => break,
                    };
                    // As carrot's daemon.py: the slot is offered only as the
                    // first request of a connection.
                    if first_request && payload == crate::shared_input::SETUP {
                        first_request = false;
                        match crate::shared_input::Reader::offer(
                            &mut stream,
                            backend.session_contract().packed_count(),
                            Deadline::after(Duration::from_millis(500))?,
                        ) {
                            Ok(reader) => {
                                shared = Some(reader);
                                continue;
                            }
                            Err(_) => break,
                        }
                    }
                    first_request = false;
                    let payload = if payload.first() == Some(&crate::shared_input::TOKEN_KIND) {
                        match shared.as_mut().map(|reader| reader.read(&payload)) {
                            Some(Ok(request)) => request,
                            _ => break,
                        }
                    } else {
                        payload
                    };
                    let received = Instant::now();
                    let received_ns = crate::now_ns();
                    let frame = request_frame(&payload).unwrap_or_default();
                    slow.request(frame, received_ns);
                    if private && (!r2::private_parked() || timing.is_none()) {
                        return Err(Error::Contract("unleased or non-r2 diagnostic frame"));
                    }
                    let mut trace = FrameTrace::new(frame);
                    let result = infer_request_traced(backend, generation, &payload, &mut trace);
                    if trace.wire_seq.is_some() {
                        log.last_frame_id = Some(frame);
                        log.last_peer_status = trace.peer_status;
                    }
                    let (reply, deadline, exchange) = match result {
                        Ok(result) => result,
                        Err(error) => {
                            slow.flush(failures);
                            failures.record(trace, "primary_failed", Some(&error));
                            if backend.dead() {
                                log.phase = "primary";
                                return Err(error);
                            }
                            break;
                        }
                    };
                    let answered = Instant::now();
                    trace.stage("owner_ipc_reply");
                    if let Err(error) = rpc::send_packet(&mut stream, &reply, deadline) {
                        slow.flush(failures);
                        failures.record(trace, "primary_failed", Some(&error));
                        break;
                    }
                    let replied = Instant::now();
                    let replied_ns = crate::now_ns();
                    // Only the private owner sees the wire timing header. Capture
                    // it after the reply without changing USB or model RPC framing.
                    if let Some(file) = &mut timing {
                        use std::io::Write;
                        let [gpu, before_gpu, host] =
                            trace.peer_us.ok_or(Error::Contract("missing r2 timings"))?;
                        let usb_ns = trace
                            .usb
                            .and_then(|u| u.read_done_ns?.checked_sub(u.write_first_submit_ns));
                        writeln!(
                            file,
                            "{}",
                            serde_json::json!({"frame":frame, "gpu_us":gpu,
                            "pre_gpu_us":before_gpu, "host_us":host, "usb_exchange_ns":exchange.as_nanos(),
                            "usb_submit_to_read_ns":usb_ns})
                        )?;
                    }
                    trace.stage("after_primary_reply");
                    let ready = reply_auxiliary_deadline(reply[0], &stream, deadline);
                    if let Err(error) = backend.after_primary(ready, &mut trace) {
                        log.phase = "post_reply_failed";
                        slow.flush(failures);
                        failures.record(trace, "post_reply_failed", Some(&error));
                        return Err(error);
                    }
                    let ms = |from: Instant, to: Instant| {
                        to.saturating_duration_since(from).as_secs_f64() * 1000.0
                    };
                    let finished = Instant::now();
                    let cpu_ms = thread_cpu_ms() - cpu_started;
                    let times = OwnerTimes {
                        received_ns,
                        replied_ns,
                        ipc_wait_ms: ms(loop_started, received),
                        exchange_ms: exchange.as_secs_f64() * 1000.0,
                        reply_ms: ms(answered, replied),
                        tail_ms: ms(replied, finished),
                        loop_ms: ms(loop_started, finished),
                        cpu_ms,
                        request_gap_ms: None,
                        next_frame_id: None,
                        suppressed: None,
                    };
                    slow.flush(failures);
                    slow.answered(trace, times);
                    let mut timed = trace;
                    timed.owner = Some(times);
                    let held = replied.duration_since(received);
                    if reply[0] == rpc::INFER_FAILED {
                        failures.record(timed, "infer_failed", Some(&Error::R2InferFailed));
                    } else if trace.aux_ack_timeout {
                        failures.record(timed, "aux_ack_timeout", None);
                    } else if held >= crate::runtime::WARM_FRAME {
                        failures.record(timed, "primary_slow", None);
                    } else if trace.aux_deferred
                        && aux_logged.is_none_or(|at| at.elapsed() >= Duration::from_secs(1))
                    {
                        aux_logged = Some(Instant::now());
                        failures.record(trace, "aux_deferred", None);
                    }
                    if (NEAR_SLOW..crate::runtime::WARM_FRAME).contains(&held)
                        && reply[0] == b'R'
                        && backend.session_contract().grid8 == Some(Profile::NooV8R2)
                    {
                        slow.record(failures, trace, times);
                    }
                    if let Some(logger) = &mut logger {
                        let times = FrameTimes {
                            receive_ms: times.ipc_wait_ms,
                            request_bytes: payload.len(),
                            exchange_ms: times.exchange_ms,
                            reply_ms: times.reply_ms,
                            tail_ms: times.tail_ms,
                            loop_ms: times.loop_ms,
                            cpu_ms,
                            peer: backend.last_timings(),
                        };
                        // Observability must not interrupt the link.
                        let _ = diagnostics.record(
                            logger,
                            log_site!(),
                            times.metrics(),
                            trace.context(),
                        );
                    }
                }
            }
        }
        *connection
            .lock()
            .map_err(|_| Error::Contract("connection mutex poisoned"))? = None;
    }
    Ok(())
}

#[cfg(test)]
mod frame_times_tests {
    use super::*;

    #[test]
    fn queued_primary_ipc_preempts_auxiliary_and_aux_never_owns_the_hard_budget() {
        use std::io::Write;

        let (owner, mut proxy) = UnixStream::pair().unwrap();
        let hard = Deadline::after(Duration::from_nanos(crate::runtime::FRAME_BUDGET_NS)).unwrap();
        let aux = auxiliary_deadline(&owner, hard).unwrap();
        assert_eq!(hard.0 - aux.0, 100_000_000);
        proxy.write_all(b"I").unwrap();
        assert!(auxiliary_deadline(&owner, hard).is_none());
    }

    #[test]
    fn teardown_distinguishes_management_actions_idle_and_peer_failures() {
        let dir = tempfile::tempdir().unwrap();
        let failures = Diagnostics::start(&dir.path().join("socket"), "test.jsonl");
        let mut log = OwnerLog {
            failures: &failures,
            phase: "hello",
            last_frame_id: None,
            last_peer_status: None,
        };
        assert_eq!(
            log.reason(Some(&Error::Deadline), None, None),
            "hello_failed"
        );
        log.phase = "idle";
        assert_eq!(
            log.reason(Some(&Error::Deadline), None, Some("usb_read_err")),
            "idle_timeout"
        );
        assert_eq!(
            log.reason(Some(&Error::Closed), None, Some("usb_write_err")),
            "usb_write_err"
        );
        assert_eq!(
            log.reason(Some(&Error::Closed), Some(true), Some("usb_read_err")),
            "detach"
        );
        assert_eq!(
            log.reason(
                Some(&Error::Contract("model picked on the comma")),
                None,
                None
            ),
            "picked_in_park"
        );
        log.phase = "primary";
        assert_eq!(log.reason(Some(&Error::Deadline), None, None), "deadline");
        log.last_peer_status = Some(3);
        assert_eq!(
            log.reason(Some(&Error::Peer("failed".into())), None, None),
            "peer_status"
        );
        assert_eq!(
            log.reason(Some(&Error::Closed), Some(false), Some("usb_read_err")),
            "owner_exit"
        );
    }

    #[test]
    fn slow_watch_reports_one_gap_a_second_and_counts_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let failures = Diagnostics::start(&dir.path().join("socket"), "slow.jsonl");
        let answered = |frame, replied_ns, status| {
            let mut trace = FrameTrace::new(frame);
            trace.peer_reply(frame, status);
            let times = OwnerTimes {
                received_ns: replied_ns - 36_000_000,
                replied_ns,
                ipc_wait_ms: 14.,
                exchange_ms: 35.,
                reply_ms: 0.1,
                tail_ms: 0.2,
                loop_ms: 50.,
                cpu_ms: 3.,
                request_gap_ms: None,
                next_frame_id: None,
                suppressed: None,
            };
            (trace, times)
        };
        let mut slow = SlowWatch::default();
        let mut step = |frame: u32, status, gap_ms: u64| {
            let replied_ns = u64::from(frame) * 1_000_000_000;
            let (trace, times) = answered(frame, replied_ns, status);
            slow.answered(trace, times);
            slow.request(frame + 1, replied_ns + gap_ms * 1_000_000);
            slow.flush(&failures);
        };
        step(1, 0, 14); // Normal 20 Hz.
        step(2, 3, 200); // Already reported as infer_failed.
        step(3, 0, 125);
        step(4, 0, 90); // Within the same second.
        slow.logged = Some(Instant::now() - Duration::from_secs(2));
        let (trace, times) = answered(6, 6_000_000_000, 0);
        slow.record(&failures, trace, times);
        // A reconnect is not a gap between two frames.
        slow.answered(trace, times);
        slow.connected();
        slow.request(7, 9_000_000_000);
        assert!(slow.gap.is_none());

        let until = Instant::now() + Duration::from_secs(5);
        let rows = loop {
            let text = fs::read_to_string(dir.path().join("slow.jsonl")).unwrap_or_default();
            if text.lines().count() >= 2 && text.ends_with('\n') {
                break text
                    .lines()
                    .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
                    .collect::<Vec<_>>();
            }
            assert!(Instant::now() < until, "{text}");
            thread::sleep(Duration::from_millis(1));
        };
        assert_eq!(rows.len(), 2);
        assert!(rows
            .iter()
            .all(|row| row["outcome"] == "primary_slow_owner"));
        assert_eq!(rows[0]["frame_id"], 3);
        assert_eq!(rows[0]["owner"]["request_gap_ms"], 125.);
        assert_eq!(rows[0]["owner"]["next_frame_id"], 4);
        assert!(rows[0]["owner"].get("suppressed").is_none());
        assert_eq!(rows[1]["frame_id"], 6);
        assert_eq!(rows[1]["owner"]["suppressed"], 1);
        assert!(rows[1]["owner"].get("request_gap_ms").is_none());
    }

    #[test]
    fn metrics_use_carrots_names_and_add_the_peer_report_only_when_known() {
        let mut times = FrameTimes {
            receive_ms: 12.0,
            request_bytes: 1000,
            exchange_ms: 41.5,
            reply_ms: 0.4,
            tail_ms: 0.1,
            loop_ms: 54.0,
            cpu_ms: 3.0,
            peer: None,
        };
        let names = |times: &FrameTimes| -> Vec<String> {
            times.metrics().into_iter().map(|(name, _)| name).collect()
        };
        assert_eq!(
            names(&times),
            [
                "ipc_receive_ms",
                "ipc_request_bytes",
                "usb_exchange_ms",
                "ipc_reply_ms",
                "reply_tail_ms",
                "loop_ms",
                "thread_cpu_ms"
            ]
        );
        times.peer = Some([29.6, 0.1, 29.8]);
        assert_eq!(
            names(&times)[7..],
            ["server_gpu_ms", "server_queue_ms", "server_total_ms"]
        );
        assert_eq!(FrameTrace::new(77).context().len(), 1);
    }

    #[test]
    fn slow_and_failed_replies_return_expired_aux_deadline_for_backoff() {
        let (stream, _peer) = UnixStream::pair().unwrap();
        let future = Deadline::after(Duration::from_millis(25)).unwrap();
        assert!(reply_auxiliary_deadline(b'R', &stream, future).is_some_and(|d| d.0 > 0));
        assert_eq!(
            reply_auxiliary_deadline(b'S', &stream, future).map(|d| d.0),
            Some(0)
        );
        assert_eq!(
            reply_auxiliary_deadline(rpc::INFER_FAILED, &stream, future).map(|d| d.0),
            Some(0)
        );
    }
}
