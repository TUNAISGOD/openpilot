"""R2-only host adapter. The caller verifies the plan and the standalone PX420 host."""
from collections import deque
from concurrent.futures import ThreadPoolExecutor
import gc
import json
import logging
import os
from pathlib import Path
import sys
import time

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parent))
from graphs import R2
import r2_diag as diag
import replay
from r2_reply import Projection, PREFIX, REPLY, strict_policy

log = logging.getLogger('jetlink.server')
ERROR_LOG_INTERVAL_NS = 1_000_000_000
DEFER_FULL_GC = 2**31 - 1


def _u32(value):
  return max(0, min(0xFFFF_FFFF, int(value)))


class LiveProjection(Projection):
  """Reset the pinned V4 context immediately, release its detached history in slices."""
  RELEASE_BATCH = 256

  def __init__(self, math, policy):
    self.retired = deque()
    super().__init__(math, policy)

  def _stores(self):
    ctx = self._px.runner.context
    bank = ctx.snap
    return (ctx.frames, ctx.side_tokens, ctx.past, ctx.tick_frame, ctx.history.rows,
            bank.times, bank.stations, bank.decisions, bank.poses, bank.rows)

  def reset(self):
    # Keep references across V4Context.reset(). Never reuse a slot or touch
    # a container still owned by the live context. No USB or TRT buffers here.
    old = self._stores()
    super().reset()
    for store, current in zip(old, self._stores(), strict=True):
      if store and store is not current:
        self.retired.append(store)

  def prepare(self, q):
    try:
      return super().prepare(q)
    finally:
      self._release()

  def _release(self):
    # At most ten new entries per accepted camera frame. Also drain on
    # repeated resets, so a short stream cannot build a backlog.
    remaining = self.RELEASE_BATCH
    while self.retired and remaining:
      store = self.retired[0]
      pop = store.popitem if isinstance(store, dict) else store.pop
      n = min(remaining, len(store))
      for _ in range(n):
        pop()
      remaining -= n
      if not store:
        self.retired.popleft()


class Policy:
  """One request owner, one PX worker and the existing USB read-ahead thread.

  GPU feedback never crosses the CPU. Only the PX preparation which does not
  depend on this frame's camera output may overlap the captured CUDA graph.
  """
  def __init__(self, engine, projection, clear_async, gpu=None):
    self.engine = engine
    self.projection = projection
    self.clear_async = clear_async
    self.last_queued_ns = 0
    self.gpu = gpu
    self.begin()
    self.reset()
    self.px_ready = gpu.gate_px() if gpu is not None else None
    self.worker = ThreadPoolExecutor(max_workers=1, thread_name_prefix='r2-px')
    diag.GC.install()
    # One loaded R2 engine per interpreter. Keep automatic young collections
    # on all threads, but defer the process-wide full scan across camera resets.
    self.thresholds = gc.get_threshold()
    gc.set_threshold(*self.thresholds[:2], DEFER_FULL_GC)

  def close(self):
    if self.thresholds is None:
      return
    self.worker.shutdown(wait=True)
    gc.set_threshold(*self.thresholds)
    self.thresholds = None
    diag.GC.remove()
    if self.gpu is not None:
      self.gpu.close()
    # A disconnected Session may still hold this policy until its next HELLO.
    self.engine = self.gpu = self.projection = self.worker = None

  def begin(self):
    # Timestamps of one frame. Only the PX worker writes the px_ keys, before its future completes.
    self.trace = {'start': diag.now()}
    if self.gpu is not None:
      self.gpu.clear()

  def reset(self):
    self.last = None
    trace, start = self.trace, diag.now()
    # Freeing the PX history costs time in proportion to the frames since its last reset.
    trace.setdefault('px_reset_frames', getattr(self.projection, '_ticks', None))
    self.projection.reset()
    trace['px_reset_us'] = trace.get('px_reset_us', 0) + (diag.now() - start) // 1000
    self.engine.device_state.reset()

  def _prepare(self, q, trace):
    trace['px_dequeued'] = diag.now()
    if self.px_ready is not None:
      # Let the five pre-launch clears and the replay submit before PX takes the GIL.
      self.px_ready.wait()
    trace['px_start'], cpu = diag.now(), diag.cpu_now()
    if q.reset:
      trace['px_prev_ticks'] = getattr(self.projection, '_ticks', None)
    try:
      return self.projection.prepare(q)
    finally:
      trace.update(px_end=diag.now(), px_cpu_us=(diag.cpu_now() - cpu) // 1000, px_thread=diag.thread_name(diag.threading.get_ident()))

  def step(self, body):
    pending = None
    self.last_queued_ns = 0
    trace = self.trace
    try:
      q = replay.decode(body, map_buffer=self.engine.host_input('nav_map'))
      trace['decoded'] = diag.now()
      if not q.eof:
        # jetlinkd's final parked reset has no camera timestamp. Discard all
        # histories on both sides and require a new reset on the first camera.
        if not q.reset or q.route or any(body[8:]):
          raise ValueError('Missing r2 camera sample')
        self.reset()
        return np.zeros(REPLY, '<f4'), 0
      if q.reset:
        self.engine.device_state.reset()
      else:
        if self.last is None or q.frame != self.last[0] + 1 or not 35_000_000 <= q.eof - self.last[1] <= 65_000_000:
          raise ValueError('RESET_QUEUES required')
        if q.route != self.last[2]:
          for name in replay.NAV_STATE:
            binding = self.engine.inputs[name]
            self.clear_async(binding.device_ptr, binding.nbytes, self.engine.stream)
      if self.px_ready is not None:
        self.px_ready.clear()
      trace['submit'] = diag.now()
      pending = self.worker.submit(self._prepare, q, trace)
      trace['submitted'] = diag.now()
      for name, array in q.inputs.items():
        if name != 'nav_map':
          np.copyto(self.engine.host_input(name), array, casting='safe')
      queued = time.monotonic_ns()
      self.last_queued_ns = queued
      trace['copied'] = diag.now()
      outputs = self.engine.run()
      trace['ran'] = diag.now()
      if self.px_ready is not None and not self.px_ready.is_set():
        raise RuntimeError('Missing r2 graph replay')
      self.engine.device_state.validate()
      raw = outputs['outputs']
      if raw.shape != (1, 22240) or raw.dtype != '<f4' or not np.isfinite(raw).all():
        raise ValueError('Invalid r2 output')
      trace['checked'] = diag.now()
      prepared = pending.result()
      trace['joined'] = diag.now()
      row = self.projection.finish(q, raw[0], prepared)
      trace['finished'] = diag.now()
      self.last = q.frame, q.eof, q.route
      return row, queued
    except BaseException:
      if pending is not None:
        if self.px_ready is not None:
          self.px_ready.set()  # Copy, pre-launch or launch failed. Never leave the worker waiting.
        pending.exception()  # Drain before resetting state or reusing USB memory.
      self.reset()
      raise


def warm(engine, spec, camera):
  from jetlink import noo_math, parallax_wire as px
  from jetlink.server.session import Loaded
  from jetlink.server.backends.trt import cudart

  R2.check(spec.to_dict())
  if os.environ.get('OPENBLAS_NUM_THREADS') != '1' or os.environ.get('OMP_NUM_THREADS') != '1':
    raise RuntimeError('Use single-threaded BLAS for PX420')
  for bindings, shapes in ((engine.inputs, replay.INPUTS), (engine.outputs, replay.OUTPUTS)):
    if bindings.keys() != shapes.keys() or any(
        list(bindings[k].shape) != shape or bindings[k].dtype != replay._dtype(k, np.float16) for k, shape in shapes.items()):
      raise ValueError('Wrong r2 bindings')
  engine.configure_state_feedback(replay.STATE_PAIRS)
  for name in engine.inputs:
    engine.host_input(name).fill(0)
  engine.host_input('traffic_convention')[0, 0] = 1
  engine.warm()
  state = engine.device_state
  if (engine.graph_exec is None or state is None or state.stream != engine.stream
      or {a.name: b.name for a, b in state.pairs} != replay.STATE_PAIRS):
    raise ValueError('r2 requires all five device queues on the captured stream')
  projection = LiveProjection(noo_math, strict_policy(px, split=False)(camera))
  # Hook only after the graph capture and its first replay.
  policy = Policy(engine, projection, cudart.memset_async, diag.GpuTimer(engine, cudart))
  return Loaded(spec.sha256, spec, engine, None, {}, policy)


def session_type(parent, protocol, timing=None):
  schedstats = diag.schedstats()
  diag.log.info('r2 diag v2 sched_schedstats=%s', schedstats)

  class R2Session(parent):
    def _log_infer_error(self, now, frame, seq, exc, gpu, queue, total, cuda=None):
      last = getattr(self, '_r2_err_log_ns', None)
      if last is None or now - last >= ERROR_LOG_INTERVAL_NS:
        suppressed = getattr(self, '_r2_err_suppressed', 0)
        self._r2_err_log_ns = now
        self._r2_err_suppressed = 0
        kind = 'timeout' if isinstance(exc, TimeoutError) else 'failed'
        detail = ' '.join(str(exc).split())[:120]
        suffix = f' suppressed={suppressed}' if suppressed else ''
        log.warning(
            'r2 infer %s frame=%d seq=%d exc=%s gpu_us=%d queue_us=%d total_us=%d cuda_elapsed_us=%s msg=%s%s',
            kind, frame, seq, type(exc).__name__, gpu, queue, total, cuda, detail, suffix,
        )
        return True
      self._r2_err_suppressed = getattr(self, '_r2_err_suppressed', 0) + 1
      return False

    def _infer(self, loaded, msg):
      start = time.monotonic_ns()
      frame = 0
      queued = 0
      now = None
      policy = loaded.policy
      try:
        policy.begin()
        frame, flags = protocol.unpack_infer_req(msg.payload)
        if (not self._nx4_policy or not self._parallax_negotiated or not self._usb2() or self._ccnc is None
            or loaded.sha256 != R2.spec['sha256'] or (self._policy is not policy and not flags & replay.RESET_QUEUES)):
          raise ValueError('Unqualified r2 session')
        row, queued = policy.step(msg.payload)
        self._policy = policy
        gpu = loaded.engine.last_gpu_us if queued else 0
        now = time.monotonic_ns()
        total = (now - start) // 1000
        if total >= 50_000:
          raise TimeoutError('r2 deadline')
        header = protocol.pack_infer_resp(frame, protocol.Status.OK, gpu, (queued - start) // 1000 if queued else 0, total)
        parts = [header, row]
        if flags & replay.WANT_STATE:
          parts.append(json.dumps(self.telemetry.read()).encode())
      except Exception as exc:
        if now is None:
          now = time.monotonic_ns()
        measured_queued = queued or getattr(policy, 'last_queued_ns', 0)
        gpu = _u32(getattr(loaded.engine, 'last_gpu_us', 0) or 0) if measured_queued else 0
        queue = _u32((measured_queued - start) // 1000) if measured_queued else 0
        total = _u32((now - start) // 1000)
        # Same order as before. Only the durations and one event query are new here.
        failed = diag.now()
        cuda = policy.gpu.read() if policy.gpu is not None else None
        logged = self._log_infer_error(now, _u32(frame), msg.seq, exc, gpu, queue, total, cuda)
        reset = diag.now()
        policy.reset()
        done = diag.now()
        self._policy = None
        self._send(protocol.Msg.INFER_RESP, msg.seq, (protocol.pack_infer_resp(frame, protocol.Status.INFER_FAILED, gpu, queue, total),))
        diag.report(timing, policy, start, _u32(frame), msg.seq, total, failed=True, detail=logged,
                    log_us=(reset - failed) // 1000, reset_us=(done - reset) // 1000, sched_schedstats=schedstats)
        return
      self._send(protocol.Msg.INFER_RESP, msg.seq, parts)
      self.frames += 1
      self.host.frame_stats.record(total, gpu)
      diag.report(timing, policy, start, frame, msg.seq, total)
      # Only the validated, all-zero, no-camera reset returns queued == 0.
      # Never infer idle from mode, speed, a camera reset, or a failed frame.
      if not queued and gc.isenabled() and gc.get_count()[2] >= max(1, policy.thresholds[2]):
        gc.collect(2)

  return R2Session


def probe(runtime, plan, tag):
  import runpy
  runpy.run_path(str(runtime / 'tools/jetlink/server.py'))
  from jetlink.server.backends.trt import TrtBackend
  from jetlink.server.backends.trt.engine import TrtEngine
  from jetlink.spec import ModelSpec
  if os.getuid() == 0 or TrtBackend().tag() != tag:
    raise ValueError('Unprivileged Orin probe required')
  spec = ModelSpec.from_dict(json.loads(plan.with_suffix('.json').read_bytes())['spec'])
  camera = ModelSpec.from_dict(json.loads((runtime / 'openpilot/selfdrive/modeld/jetlink/jetson_model.json').read_bytes()))
  engine = TrtEngine(str(plan))
  try:
    loaded = warm(engine, spec, camera)
    try:
      scalars = np.zeros(replay.PIXELS, '<f4')
      scalars[8:12] = 1, 0, .48, .375
      image = bytes(replay.CAMERA_BYTES)
      for frame in range(36):
        eof = 1_000_000_000 + frame * 50_000_000
        scalars[12:23] = 2, 6, 0, 0, 0, frame, 0, 0, eof >> 16, eof & 65535, 1
        row, _ = loaded.policy.step(replay.HEADER.pack(frame, int(frame == 0)) + image + scalars.tobytes())
        if row[PREFIX] != (2 if frame >= 30 else 0):
          raise ValueError('r2 warmup failed')
    finally:
      loaded.policy.close()
  finally:
    engine.close()


if __name__ == '__main__':
  probe(Path(sys.argv[1]), Path(sys.argv[2]), sys.argv[3])
