"""R2-only host adapter. The caller verifies the plan and the standalone PX420 host."""
from concurrent.futures import ThreadPoolExecutor
import json
import logging
import os
from pathlib import Path
import sys
import time

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parent))
from graphs import R2
import replay
from r2_reply import Projection, PREFIX, REPLY, strict_policy

log = logging.getLogger('jetlink.server')
ERROR_LOG_INTERVAL_NS = 1_000_000_000


def _u32(value):
  return max(0, min(0xFFFF_FFFF, int(value)))


class Policy:
  """One request owner, one PX worker and the existing USB read-ahead thread.

  GPU feedback never crosses the CPU. Only the PX preparation which does not
  depend on this frame's camera output may overlap the captured CUDA graph.
  """
  def __init__(self, engine, projection, clear_async):
    self.engine = engine
    self.projection = projection
    self.clear_async = clear_async
    self.last_queued_ns = 0
    self.reset()
    self.worker = ThreadPoolExecutor(max_workers=1, thread_name_prefix='r2-px')

  def close(self):
    self.worker.shutdown(wait=True)

  def reset(self):
    self.last = None
    self.projection.reset()
    self.engine.device_state.reset()

  def step(self, body):
    pending = None
    self.last_queued_ns = 0
    try:
      q = replay.decode(body, map_buffer=self.engine.host_input('nav_map'))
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
      pending = self.worker.submit(self.projection.prepare, q)
      for name, array in q.inputs.items():
        if name != 'nav_map':
          np.copyto(self.engine.host_input(name), array, casting='safe')
      queued = time.monotonic_ns()
      self.last_queued_ns = queued
      outputs = self.engine.run()
      self.engine.device_state.validate()
      raw = outputs['outputs']
      if raw.shape != (1, 22240) or raw.dtype != '<f4' or not np.isfinite(raw).all():
        raise ValueError('Invalid r2 output')
      row = self.projection.finish(q, raw[0], pending.result())
      self.last = q.frame, q.eof, q.route
      return row, queued
    except BaseException:
      if pending is not None:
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
  projection = Projection(noo_math, strict_policy(px, split=False)(camera))
  policy = Policy(engine, projection, cudart.memset_async)
  return Loaded(spec.sha256, spec, engine, None, {}, policy)


def session_type(parent, protocol):
  class R2Session(parent):
    def _log_infer_error(self, now, frame, seq, exc, gpu, queue, total):
      last = getattr(self, '_r2_err_log_ns', None)
      if last is None or now - last >= ERROR_LOG_INTERVAL_NS:
        suppressed = getattr(self, '_r2_err_suppressed', 0)
        self._r2_err_log_ns = now
        self._r2_err_suppressed = 0
        kind = 'timeout' if isinstance(exc, TimeoutError) else 'failed'
        detail = ' '.join(str(exc).split())[:120]
        suffix = f' suppressed={suppressed}' if suppressed else ''
        log.warning(
            'r2 infer %s frame=%d seq=%d exc=%s gpu_us=%d queue_us=%d total_us=%d msg=%s%s',
            kind, frame, seq, type(exc).__name__, gpu, queue, total, detail, suffix,
        )
      else:
        self._r2_err_suppressed = getattr(self, '_r2_err_suppressed', 0) + 1

    def _infer(self, loaded, msg):
      start = time.monotonic_ns()
      frame = 0
      queued = 0
      now = None
      policy = loaded.policy
      try:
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
        self._log_infer_error(now, _u32(frame), msg.seq, exc, gpu, queue, total)
        policy.reset()
        self._policy = None
        self._send(protocol.Msg.INFER_RESP, msg.seq, (protocol.pack_infer_resp(frame, protocol.Status.INFER_FAILED, gpu, queue, total),))
        return
      self._send(protocol.Msg.INFER_RESP, msg.seq, parts)
      self.frames += 1
      self.host.frame_stats.record(total, gpu)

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
