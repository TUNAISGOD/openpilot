"""r2 stall diagnostics. Never wait, synchronize, or retain a packet, image or model tensor."""
import gc
import logging
import os
from pathlib import Path
import threading
import time

# A child logger. The existing 'r2 infer' warning and its rate limit stay in r2_host.
log = logging.getLogger('jetlink.server.r2')
# Bound once, like frame_timing.now. CLOCK_MONOTONIC on Linux.
now = time.monotonic_ns
cpu_now = time.thread_time_ns

GC_SLOW_US = 2_000
SLOW_FRAME_US = 40_000  # normally about 31 ms, the deadline is 50 ms
LOG_INTERVAL_NS = 1_000_000_000
# (field, from, to). Each stage starts where the previous one ended, so a stall cannot hide between them.
STAGES = (('decode_us', 'start', 'decoded'), ('submit_us', 'decoded', 'submitted'), ('copy_us', 'submitted', 'copied'),
          ('engine_wall_us', 'copied', 'ran'), ('px_join_us', 'checked', 'joined'), ('finish_us', 'ran', 'finished'),
          ('px_queue_wait_us', 'submit', 'px_dequeued'), ('px_gate_us', 'px_dequeued', 'px_start'),
          ('px_prep_us', 'px_start', 'px_end'))


def schedstats(path='/proc/sys/kernel/sched_schedstats'):
  """1 or 0. None if unreadable. Without 1 a missing runqueue_wait_ns is not a zero wait."""
  try:
    return int(Path(path).read_text().strip() == '1')
  except OSError:
    return None


def thread_name(ident):
  # current_thread() would allocate a dummy for a foreign thread and enumerate() takes a lock.
  thread = getattr(threading, '_active', {}).get(ident)
  return thread.name[:32] if thread is not None else str(ident)


class GcObserver:
  """Fixed ring of finished collections. Python never nests or overlaps two of them.

  The reader is the inference thread. It uses the counter instead of iterating a
  deque, because its own allocation may start a collection which appends here.
  """
  def __init__(self, size=32):
    self.ring = [None] * size
    self.count = self.seen = 0
    self.open = None
    self.logged = None
    self.suppressed = 0

  def install(self):
    if self.callback not in gc.callbacks:
      gc.callbacks.append(self.callback)

  def remove(self):
    while self.callback in gc.callbacks:
      gc.callbacks.remove(self.callback)
    self.open = None

  def callback(self, phase, info):
    # On the thread which triggered the collection, with every other Python thread held off by the GIL.
    try:
      if phase == 'start':
        self.open = now()
      elif phase == 'stop' and self.open is not None:
        start, self.open = self.open, None
        ident = threading.get_ident()
        self.ring[self.count % len(self.ring)] = start, now(), info['generation'], ident, thread_name(ident)
        self.count += 1
    except Exception:
      pass

  def take(self, start, end):
    """Summarize what finished since the previous call. start and end bound this frame."""
    count = self.count
    first, self.seen = self.seen, count
    events = [self.ring[i % len(self.ring)] for i in range(max(first, count - len(self.ring)), count)]
    if not events:
      return {}
    longest = max(events, key=lambda e: e[1] - e[0])
    return dict(gc_count=count - first, gc_max_gen=max(e[2] for e in events), gc_max_us=(longest[1] - longest[0]) // 1000,
                gc_total_us=sum(e[1] - e[0] for e in events) // 1000, gc_start_ns=longest[0], gc_at_us=(longest[0] - start) // 1000,
                gc_thread=longest[4], gc_overlap=int(any(e[0] < end and e[1] > start for e in events)))

  def warn(self, fields, frame, slow):
    if not fields or not (fields['gc_max_us'] >= GC_SLOW_US or (slow and fields['gc_overlap'])):
      return
    stamp = now()
    if self.logged is not None and stamp - self.logged < LOG_INTERVAL_NS:
      self.suppressed += 1
      return
    self.logged, suppressed, self.suppressed = stamp, self.suppressed, 0
    log.warning('r2 gc frame=%d slow=%d %s suppressed=%d', frame, slow, text(fields), suppressed)


GC = GcObserver()


class GpuTimer:
  """GPU timestamps around the captured r2 graph, including its trailing state copies.

  The reply event has timing disabled and is part of the graph. These two are
  separate, recorded on the same stream outside the graph, and only ever queried.
  The end is recorded right after the launch. Recorded after run() instead, a host
  thread waiting for the GIL would look like a slow GPU. A host stall between the
  three calls can still stretch the value, so launch_us is their host time.
  """
  def __init__(self, engine, cudart):
    self.engine, self.cudart = engine, cudart
    self.events = []
    self.graph_launch = None
    self.px_ready = None
    self.timed = False
    self.clear()
    if '0' in (os.environ.get('JETLINK_TIMING'), os.environ.get('JETLINK_TIMING_CUDA')):
      return
    try:
      for _ in range(2):
        self.events.append(cudart.check(cudart._rt.cudaEventCreateWithFlags(0)))
      self.graph_launch = cudart.graph_launch
      cudart.graph_launch = self.launch
      self.timed = True
    except Exception:
      self.close()

  def clear(self):
    self.launched = self.pending = False
    self.value = self.launch_us = None

  def gate_px(self):
    # Reuse the post-capture hook even with timing disabled or unavailable.
    # CPU replay engines have no graph launch to intercept.
    if self.graph_launch is None:
      self.graph_launch = getattr(self.cudart, 'graph_launch', None)
      if self.graph_launch is None:
        return None
      self.cudart.graph_launch = self.launch
    self.px_ready = threading.Event()
    return self.px_ready

  def launch(self, graph, stream):
    # TrtEngine.run() calls this through the module. Launch errors propagate unchanged.
    if graph is not self.engine.graph_exec or stream != self.engine.stream:
      return self.graph_launch(graph, stream)
    if self.timed:  # Keep launch_us even after a failed event has disabled CUDA timestamps.
      self.clear()
      start = now()
      started = self.record(0, stream)
      result = self.graph_launch(graph, stream)
      self.pending = started and self.record(1, stream)
      self.launch_us = (now() - start) // 1000
      self.launched = True
    else:
      result = self.graph_launch(graph, stream)
    if self.px_ready is not None:
      self.px_ready.set()
    return result

  def record(self, index, stream):
    if not self.events:
      return False
    try:
      self.cudart.event_record(self.events[index], stream)
      return True
    except Exception:
      self.drop()
      return False

  def read(self):
    """Microseconds, or None while the trailing copy is unfinished. The caller may ask again."""
    if self.pending:
      try:
        rt = self.cudart._rt
        if rt.cudaEventQuery(self.events[1])[0] == self.cudart.cudaSuccess:
          self.pending = False
          self.value = round(1000 * self.cudart.check(rt.cudaEventElapsedTime(*self.events)))
      except Exception:
        self.drop()
    return self.value

  def drop(self):
    self.pending = False
    while self.events:
      try:
        self.cudart.event_destroy(self.events.pop())
      except Exception:
        pass

  def close(self):
    if self.graph_launch is not None and self.cudart.graph_launch == self.launch:
      self.cudart.graph_launch = self.graph_launch
    self.drop()


def text(fields):
  return ' '.join(f'{k}={v}' for k, v in fields.items())


def stages(trace):
  """Integer microseconds of the stages this frame reached. A missing field was not reached."""
  result = {name: (trace[b] - trace[a]) // 1000 for name, a, b in STAGES if a in trace and b in trace}
  result.update((k, trace[k]) for k in ('px_cpu_us', 'px_thread', 'px_reset_us', 'px_reset_frames', 'px_prev_ticks') if k in trace)
  return result


def report(timing, policy, start, frame, seq, total, *, failed=False, detail=False, **extra):
  """After the reply. Add this frame's fields to the open frame_timing row and log only failures and long collections."""
  try:
    fields = {**stages(policy.trace), **extra}
    gpu = policy.gpu
    if gpu is not None and gpu.launched:
      fields.update(gpu_launch_us=gpu.launch_us, cuda_elapsed_us=gpu.read())
    collected = GC.take(start, now())
    fields.update(collected)
    row = getattr(getattr(timing, '_local', None), 'row', None)
    if row is not None:
      row.update(fields)
    if detail:
      log.warning('r2 infer detail frame=%d seq=%d %s', frame, seq, text(fields))
    GC.warn(collected, frame, failed or total >= SLOW_FRAME_US)
  except Exception:
    pass  # Diagnostics never fail a frame which was already answered.
