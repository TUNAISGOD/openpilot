"""CPU only. GC, CUDA event and stage diagnostics of the r2 host, on top of the unchanged test_r2_diag.py."""
from collections import OrderedDict, deque
import gc
import json
import os
from pathlib import Path
import runpy
import struct
import sys
import tempfile
import threading
import time
from types import SimpleNamespace as NS
import unittest
import weakref
from unittest.mock import Mock, patch

HERE = Path(__file__).resolve().parent
sys.path[:0] = [str(HERE), str(HERE.parent), str(HERE.parent / 'px_link')]
import test_r2_diag as v1
import protocol
import r2_diag as diag
import r2_host
import replay
with patch.dict(os.environ, JETLINK_TIMING='0'):
  import frame_timing as timing

MS = 1_000_000
link = NS(**runpy.run_path(str(HERE.parent / 'px_link/nx4_px_link.py')))
# The live engine file must keep the calls which the timer hooks. See test_engine_source.
ENGINE = HERE.parents[3] / 'third_party/jetlink/jetlink/server/backends/trt/engine.py'


def collection(observer, start, stop, generation=2):
  with patch.object(diag, 'now', side_effect=[start, stop]):
    observer.callback('start', {'generation': generation})
    observer.callback('stop', {'generation': generation, 'collected': 0, 'uncollectable': 0})


class Cuda:
  """cudart as TrtEngine uses it. Records every call, so an added wait would be visible."""
  cudaSuccess = 0

  def __init__(self, ready=True):
    self.calls = []
    self.ready = ready
    self.fail = None
    self.graph_launch = lambda graph, stream: self.call('launch', graph, stream)
    self._rt = NS(cudaEventCreateWithFlags=lambda flags: (0, self.call('create', flags) or object()),
                  cudaEventQuery=lambda event: (self.call('query') or (0 if self.ready else 600),),
                  cudaEventElapsedTime=lambda a, b: (0, self.call('elapsed') or 27.6543))

  def call(self, name, *args):
    self.calls.append((name, *args))
    if self.fail == name:
      raise RuntimeError(name)

  def check(self, result):
    if result[0]:
      raise RuntimeError(result[0])
    return result[1] if len(result) == 2 else None

  def event_record(self, event, stream):
    self.call('record', stream)

  def event_sync(self, event):
    self.call('reply')

  def event_destroy(self, event):
    self.call('destroy')

  def names(self):
    return [c[0] for c in self.calls]


class Engine(v1.FakeEngine):
  """The device-state path of TrtEngine.run(), which calls graph_launch through the module."""
  def __init__(self, cuda):
    super().__init__()
    self.cuda = cuda

  def run(self):
    self.cuda.graph_launch(self.graph_exec, self.stream)
    self.cuda.event_sync(self.device_state)
    return super().run()


class Gc(unittest.TestCase):
  def setUp(self):
    self.gc = diag.GcObserver(size=4)
    self.addCleanup(self.gc.remove)

  def test_install_is_idempotent_and_removal_is_complete(self):
    before = list(gc.callbacks)
    self.gc.install()
    self.gc.install()
    self.assertEqual(gc.callbacks, [*before, self.gc.callback])
    self.gc.remove()
    self.gc.remove()
    self.assertEqual(gc.callbacks, before)

  def test_policy_owns_the_observer(self):
    before = list(gc.callbacks)
    policy = r2_host.Policy(v1.FakeEngine(), v1.FakeProjection(), Mock())
    self.assertEqual(gc.callbacks, [*before, diag.GC.callback])
    policy.close()
    self.assertEqual(gc.callbacks, before)

  def test_real_collections_on_other_threads(self):
    self.gc.install()
    enabled = gc.isenabled()
    start = diag.now()
    worker = threading.Thread(target=gc.collect, args=(1,), name='ccnc-aux-heavy_0')
    worker.start()
    worker.join()
    result = self.gc.take(start, diag.now())
    self.assertEqual((result['gc_thread'], result['gc_overlap']), ('ccnc-aux-heavy_0', 1))
    self.assertGreaterEqual(result['gc_max_gen'], 1)
    self.assertGreaterEqual(result['gc_at_us'], 0)
    self.assertEqual(gc.isenabled(), enabled)

  def test_overlap_window_and_longest_event(self):
    collection(self.gc, 1 * MS, 2 * MS, 0)       # before this frame
    self.assertEqual(self.gc.take(5 * MS, 9 * MS), dict(
      gc_count=1, gc_max_gen=0, gc_max_us=1000, gc_total_us=1000, gc_start_ns=MS, gc_at_us=-4000,
      gc_thread=threading.current_thread().name, gc_overlap=0))
    self.assertEqual(self.gc.take(9 * MS, 10 * MS), {})
    collection(self.gc, 8 * MS, 11 * MS, 2)      # began during the previous frame, finished in this one
    collection(self.gc, 12 * MS, 13 * MS, 1)
    result = self.gc.take(10 * MS, 20 * MS)
    self.assertEqual((result['gc_count'], result['gc_max_gen'], result['gc_max_us'], result['gc_total_us'], result['gc_overlap']),
                     (2, 2, 3000, 4000, 1))

  def test_ring_is_bounded_and_counts_every_event(self):
    for i in range(11):
      collection(self.gc, i * MS, i * MS + 1000 * (i + 1), 0)
    self.assertEqual(len(self.gc.ring), 4)
    result = self.gc.take(0, 1)
    self.assertEqual((result['gc_count'], result['gc_max_us'], result['gc_total_us']), (11, 11, 8 + 9 + 10 + 11))

  def test_unmatched_or_failing_callback_is_ignored(self):
    self.gc.callback('stop', {'generation': 2})
    with patch.object(diag, 'now', side_effect=OSError):
      self.gc.callback('start', {'generation': 2})
    self.gc.callback('stop', {'generation': 2})
    self.assertEqual(self.gc.take(0, 1), {})

  def test_collection_started_while_reading_is_kept_for_the_next_frame(self):
    collection(self.gc, 0, MS)
    real, late = max, [True]

    def interrupted(*args, **kwargs):
      if late:
        late.clear()
        collection(self.gc, 2 * MS, 3 * MS)
      return real(*args, **kwargs)

    with patch.object(diag, 'max', interrupted, create=True):
      self.assertEqual(self.gc.take(0, 9)['gc_count'], 1)
    self.assertEqual(self.gc.take(0, 9)['gc_start_ns'], 2 * MS)

  def test_warning_threshold_and_rate_limit(self):
    short = dict(gc_max_us=1_999, gc_overlap=1)
    long = dict(gc_max_us=2_000, gc_overlap=0)
    second = diag.LOG_INTERVAL_NS
    with patch.object(diag.log, 'warning') as warn:
      with patch.object(diag, 'now', side_effect=[second, second + 1, 2 * second - 1, 2 * second]):
        self.gc.warn({}, 1, True)
        self.gc.warn(short, 2, False)
        self.gc.warn(dict(short, gc_overlap=0), 3, True)
        warn.assert_not_called()
        self.gc.warn(long, 4, False)
        self.gc.warn(short, 5, True)
        self.gc.warn(long, 6, False)
        self.gc.warn(short, 7, True)
    lines = [c.args[0] % c.args[1:] for c in warn.call_args_list]
    self.assertEqual([line.split()[2] for line in lines], ['frame=4', 'frame=7'])
    self.assertIn('suppressed=0', lines[0])
    self.assertIn('suppressed=2', lines[1])


class Gpu(unittest.TestCase):
  def timer(self, **kw):
    cuda = Cuda(**kw)
    engine = Engine(cuda)
    original = cuda.graph_launch
    return cuda, engine, original, diag.GpuTimer(engine, cuda)

  def test_events_bracket_the_launch_before_the_reply_wait(self):
    cuda, engine, original, timer = self.timer()
    self.assertEqual(cuda.calls, [('create', 0), ('create', 0)])  # default flags, timing enabled
    cuda.calls.clear()
    engine.run()
    self.assertEqual(cuda.names(), ['record', 'launch', 'record', 'reply'])
    self.assertEqual(timer.read(), 27654)
    self.assertEqual(timer.read(), 27654)
    self.assertEqual(cuda.names()[4:], ['query', 'elapsed'])  # one query, never a synchronization
    timer.close()
    self.assertIs(cuda.graph_launch, original)
    self.assertEqual(cuda.names()[6:], ['destroy', 'destroy'])

  def test_not_ready_is_none_then_available_later_and_never_from_an_older_frame(self):
    cuda, engine, _, timer = self.timer(ready=False)
    engine.run()
    self.assertIsNone(timer.read())
    self.assertNotIn('elapsed', cuda.names())
    cuda.ready = True
    self.assertEqual(timer.read(), 27654)
    cuda.ready = False
    engine.run()
    self.assertIsNone(timer.read())
    timer.clear()
    cuda.ready = True
    self.assertIsNone(timer.read())
    self.assertFalse(timer.launched)

  def test_other_graphs_and_streams_pass_through(self):
    cuda, engine, _, timer = self.timer()
    cuda.calls.clear()
    cuda.graph_launch('other', engine.stream)
    cuda.graph_launch(engine.graph_exec, 2)
    self.assertEqual(cuda.names(), ['launch', 'launch'])
    self.assertFalse(timer.launched)

  def test_event_failures_disable_timing_only(self):
    for fail in ('record', 'query', 'elapsed'):
      cuda, engine, _, timer = self.timer()
      cuda.fail = fail
      for _ in range(2):
        self.assertIn('outputs', engine.run())
        self.assertIsNone(timer.read())
      self.assertEqual((cuda.names().count('launch'), cuda.names().count('reply'), timer.events), (2, 2, []))
      self.assertEqual(cuda.names().count(fail), 1)

  def test_launch_error_propagates(self):
    cuda, engine, _, timer = self.timer()
    cuda.fail = 'launch'
    with self.assertRaisesRegex(RuntimeError, 'launch'):
      engine.run()
    self.assertIsNone(timer.read())

  def test_disabled_or_unavailable_leaves_cudart_unchanged(self):
    for env in ({'JETLINK_TIMING': '0'}, {'JETLINK_TIMING_CUDA': '0'}):
      with patch.dict(os.environ, env):
        cuda, engine, original, timer = self.timer()
      self.assertEqual((cuda.calls, cuda.graph_launch), ([], original))
      timer.close()
    broken = NS(memset_async=Mock())
    timer = diag.GpuTimer(NS(), broken)
    timer.close()
    self.assertEqual(vars(broken).keys(), {'memset_async'})

  def test_engine_source(self):
    # The pinned 4.2.1 host differs from this copy only outside run() and capture_graph().
    source = ENGINE.read_text(encoding='utf-8')
    run = source[source.index('  def run(self)'):source.index('  def infer(self')]
    self.assertLess(run.index('before_run()'), run.index('cudart.graph_launch(self.graph_exec, self.stream)'))
    self.assertLess(run.index('cudart.graph_launch('), run.index('cudart.event_sync(self.device_state.reply)'))
    # Why this patch exists: the engine itself never had a timing hook.
    self.assertNotIn('DeviceTimer', source)


class Session(v1.R2DiagnosticsTest):
  """Repeats the v1 tests with the timer attached, inside the real frame_timing row and Timed session."""
  def setUp(self):
    super().setUp()
    tmp = tempfile.TemporaryDirectory()
    self.addCleanup(tmp.cleanup)
    self.rec = timing.Recorder(Path(tmp.name) / 'rows')
    for p in (patch.object(timing, '_writer', self.rec), patch.object(diag, 'schedstats', return_value=0)):
      p.start()
      self.addCleanup(p.stop)
    self.policy.close()
    self.cuda = Cuda()
    self.engine = Engine(self.cuda)
    self.policy = r2_host.Policy(self.engine, v1.FakeProjection(), Mock(), diag.GpuTimer(self.engine, self.cuda))
    self.addCleanup(self.policy.close)
    diag.GC.take(0, 0)
    diag.GC.logged = None
    old, wire = self.session, Mock()

    class Parent(v1.ParentSession):
      def _send(self, *args):
        wire(*args)

    cls = link.timed_session(r2_host.session_type(Parent, protocol, timing), protocol, 'r2', timing)
    self.session = cls.__new__(cls)
    self.session.__dict__.update({k: v for k, v in vars(old).items() if k != '_send'}, _rx=(), t=NS(), _policy=self.policy)
    self.session.host.loaded = NS(sha256=r2_host.R2.spec['sha256'], policy=self.policy, engine=self.engine)
    self.wire = wire

  def _call(self, body, seq=9454):
    self.wire.reset_mock()
    self.session.on_infer(NS(seq=seq, payload=memoryview(body)))
    self.wire.assert_called_once()
    kind, sent, parts = self.wire.call_args.args[:3]
    self.assertEqual((kind, sent, len(parts[0])), (protocol.Msg.INFER_RESP, seq, 20))
    self.parts = parts
    self.row = self.rec.pending.get_nowait()
    json.dumps(self.row, allow_nan=False)
    return protocol.unpack_infer_resp(parts[0])

  def test_success_row_has_every_stage(self):
    with patch.object(r2_host.log, 'warning') as warn, patch.object(diag.log, 'warning') as detail:
      frame, status, *_ = self._call(self._make_req(frame=7), seq=5)
    self.assertEqual((frame, status, len(self.parts)), (7, protocol.Status.OK, 2))
    warn.assert_not_called()
    self.assertFalse([c for c in detail.call_args_list if 'r2 infer' in c.args[0]])
    names = {name for name, *_ in diag.STAGES} | {'px_cpu_us', 'gpu_launch_us'}
    for name in names:
      self.assertIs(type(self.row[name]), int, name)
      self.assertGreaterEqual(self.row[name], 0, name)
    self.assertEqual((self.row['px_thread'], self.row['cuda_elapsed_us'], self.row['frame_id']), ('r2-px_0', 27654, 7))
    self.assertNotIn('reset_us', self.row)

  def test_stage_attribution(self):
    slow = {'decode_us': (r2_host.replay, 'decode'), 'engine_wall_us': (self.engine, 'run'),
            'px_prep_us': (self.policy.projection, 'prepare'), 'finish_us': (self.policy.projection, 'finish')}
    for field, (owner, name) in slow.items():
      real = getattr(owner, name)

      def wait(*args, _real=real, **kwargs):
        time.sleep(.015)
        return _real(*args, **kwargs)

      with patch.object(owner, name, wait):
        self._call(self._make_req(frame=7))
      self.assertGreaterEqual(self.row[field], 15_000, field)
      if field == 'px_prep_us':  # waiting is not CPU time, and the caller waits for the worker at the join
        self.assertLess(self.row['px_cpu_us'], 10_000)
        self.assertGreater(self.row['px_join_us'], 5_000)
      else:
        self.assertFalse([k for k in slow if k not in (field, 'px_prep_us') and self.row[k] >= 15_000], field)

  def test_host_stall_while_launching(self):
    # Such a stall is also inside cuda_elapsed_us. Only this field tells it from a slow GPU.
    launch = self.policy.gpu.graph_launch
    with patch.object(self.policy.gpu, 'graph_launch', lambda *args: (time.sleep(.015), launch(*args))[1]):
      self._call(self._make_req(frame=7))
    self.assertGreaterEqual(self.row['gpu_launch_us'], 15_000)
    self._call(self._make_req(frame=7))
    self.assertLess(self.row['gpu_launch_us'], 10_000)

  def test_worker_queue_wait(self):
    busy = threading.Event()
    self.policy.worker.submit(busy.wait)
    threading.Timer(.02, busy.set).start()
    self._call(self._make_req(frame=7))
    self.assertGreaterEqual(self.row['px_queue_wait_us'], 10_000)
    self.assertLess(self.row['px_prep_us'], 10_000)

  def test_failure_order_and_post_reply_detail(self):
    events = []
    self.wire.side_effect = lambda *_: events.append('send')
    self.policy.projection._ticks = 6006

    def reset():
      events.append('reset')
      time.sleep(.012)

    def warning(fmt, *args):
      events.append((fmt % args).split(' frame=')[0])
      self.lines.append(fmt % args)
      time.sleep(.005)

    self.lines = []
    self.engine.raw[:] = float('nan')
    with (patch.object(self.policy.projection, 'reset', reset), patch.object(r2_host.log, 'warning', warning), patch.object(diag.log, 'warning', warning),
          patch.object(self.engine.device_state, 'reset', lambda: time.sleep(.003)), patch.object(diag, 'GC', diag.GcObserver())):
      self.assertEqual(self._call(self._make_req(frame=8), seq=6)[1], protocol.Status.INFER_FAILED)
      # The first reset belongs to step(). The rest keeps the v1 order: log, reset, reply. New output follows the reply.
      self.assertEqual(events, ['reset', 'r2 infer failed', 'reset', 'send', 'r2 infer detail'])
      row = self.row
      self.assertGreaterEqual(row['log_us'], 5_000)
      self.assertGreaterEqual(row['reset_us'], 15_000)      # projection and device state, _infer() only
      self.assertGreaterEqual(row['px_reset_us'], 24_000)   # projection only, both resets
      self.assertEqual((row['px_reset_frames'], row['sched_schedstats'], row['cuda_elapsed_us']), (6006, 0, 27654))
      self.assertIn(' cuda_elapsed_us=27654 msg=Invalid r2 output', self.lines[0])
      for name in ('log_us', 'reset_us', 'px_reset_us', 'decode_us', 'engine_wall_us', 'sched_schedstats'):
        self.assertIn(f' {name}={row[name]}', self.lines[1])
      self.assertLess(len(self.lines[1]), 600)
      # Rate limited like v1. The row is still complete.
      events.clear()
      self._call(self._make_req(frame=9), seq=7)
      self.assertEqual(events, ['reset', 'reset', 'send'])
      self.assertIn('reset_us', self.row)

  def test_unfinished_trailing_copy_does_not_delay_the_reply(self):
    self.cuda.ready = False
    self.engine.raw[:] = float('nan')
    self.wire.side_effect = lambda *_: setattr(self.cuda, 'ready', True)
    with patch.object(r2_host.log, 'warning') as warn:
      self._call(self._make_req(frame=8))
    self.assertIn('cuda_elapsed_us=None', warn.call_args_list[0].args[0] % warn.call_args_list[0].args[1:])
    self.assertEqual(self.row['cuda_elapsed_us'], 27654)  # queried again after the reply
    self.assertEqual(self.cuda.names().count('reply'), 1)
    self.cuda.ready = False
    self.engine.raw[:] = 0
    self.wire.side_effect = None
    self._call(self._make_req(frame=8))
    self.assertIsNone(self.row['cuda_elapsed_us'])

  def test_frame_rejected_before_the_step_has_no_stale_fields(self):
    self._call(self._make_req(frame=7))
    self.session._nx4_policy = False
    with patch.object(r2_host.log, 'warning'):
      self._call(self._make_req(frame=8))
    self.assertFalse({'decode_us', 'engine_wall_us', 'gpu_launch_us', 'cuda_elapsed_us', 'px_cpu_us'} & set(self.row))
    self.assertIn('reset_us', self.row)

  def test_collection_during_a_failed_frame_is_reported_after_the_reply(self):
    events = []
    self.wire.side_effect = lambda *_: events.append('send')
    self.engine.raw[:] = float('nan')
    real = self.engine.run

    def run():
      worker = threading.Thread(target=gc.collect, name='carrot-host-health')
      worker.start()
      worker.join()
      return real()

    with (patch.object(self.engine, 'run', run),
          patch.object(r2_host.log, 'warning', lambda fmt, *args: events.append(fmt % args)),
          patch.object(diag.log, 'warning', lambda fmt, *args: events.append(fmt % args))):
      self._call(self._make_req(frame=8))
    self.assertEqual((self.row['gc_thread'], self.row['gc_max_gen'], self.row['gc_overlap']), ('carrot-host-health', 2, 1))
    self.assertEqual([e.split(' frame=')[0] for e in events], ['r2 infer failed', 'send', 'r2 infer detail', 'r2 gc'])

  def test_broken_diagnostics_never_change_the_reply(self):
    with patch.object(diag, 'stages', side_effect=RuntimeError):
      self.assertEqual(self._call(self._make_req(frame=7))[1], protocol.Status.OK)
    self.cuda.fail = 'record'
    self.assertEqual(self._call(self._make_req(frame=7))[1], protocol.Status.OK)

  def test_without_frame_timing(self):
    with patch.object(timing, '_writer', None), patch.object(r2_host.log, 'warning'), patch.object(diag.log, 'warning') as warn:
      self.session._nx4_policy = False
      self.session.on_infer(NS(seq=1, payload=memoryview(self._make_req(frame=7))))
    self.assertIn('r2 infer detail', warn.call_args_list[0].args[0])


class AsyncCuda(Cuda):
  """A graph runs independently of Python until the reply event is ready."""
  duration_ns = 0

  def call(self, name, *args):
    super().call(name, *args)
    if name == 'launch':
      self.launched = diag.now()

  def event_sync(self, event):
    super().event_sync(event)
    remaining = self.launched + self.duration_ns - diag.now()
    if remaining > 0:
      time.sleep(remaining / 1e9)


class Projection(v1.FakeProjection):
  burn_ns = 0

  def reset(self):
    self._ticks = 0

  def prepare(self, q):
    if q.reset:
      self.reset()
    self._ticks += 1
    stop = time.thread_time_ns() + self.burn_ns
    while time.thread_time_ns() < stop:
      pass


def history_policy():
  ctx = NS()

  def reset():
    ctx.frames, ctx.past = {}, {}
    ctx.side_tokens, ctx.tick_frame = OrderedDict(), OrderedDict()
    ctx.history = NS(rows=deque())
    ctx.snap = NS(times=[], stations=[], decisions=[], poses=[], rows=[])

  reset()
  return NS(runner=NS(context=ctx), reset=reset, prepare=lambda motion, traffic: (0, None))


class History(unittest.TestCase):
  def test_reset_detaches_all_history_and_repeated_resets_pay_down_backlog(self):
    px = history_policy()
    ctx = px.runner.context
    live = r2_host.LiveProjection(None, px)
    stores = live._stores()
    for store in stores:
      if isinstance(store, dict):
        store.update(dict.fromkeys(range(6006)))
      else:
        store.extend(range(6006))
    live._ticks, live._last, live._turn, live._steer = 6006, (6, 1), 7, .1
    live._amplitude.fill(1)

    def prepare(motion, traffic):
      self.assertTrue(all(not store for store in live._stores()))
      ctx.frames[0] = 'current'
      return 0, None

    px.prepare = prepare
    req = NS(reset=True, motion=[0], inputs={'traffic_convention': None})
    remaining = sum(map(len, stores))
    for i in range(300):
      live.prepare(req)
      remaining = max(0, remaining + int(i > 0) - live.RELEASE_BATCH)
      self.assertEqual(sum(map(len, live.retired)), remaining)
      self.assertEqual(ctx.frames, {0: 'current'})
      self.assertEqual((live._ticks, live._last, live._turn, live._steer, live._amplitude[0]), (1, None, None, 0., 0.))
    self.assertFalse(live.retired)
    self.assertFalse(any(stores))

  def test_prepare_error_still_releases_a_slice(self):
    px = history_policy()
    live = r2_host.LiveProjection(None, px)
    old = px.runner.context.frames
    old.update(dict.fromkeys(range(6006)))
    px.prepare = Mock(side_effect=ValueError('bad sensor'))
    with self.assertRaisesRegex(ValueError, 'bad sensor'):
      live.prepare(NS(reset=True, motion=[0], inputs={'traffic_convention': None}))
    self.assertEqual(len(old), 6006 - live.RELEASE_BATCH)
    self.assertFalse(px.runner.context.frames)


class Stall(unittest.TestCase):
  def open(self, cuda=None):
    self.cuda = cuda or AsyncCuda()
    self.engine = Engine(self.cuda)
    self.projection = Projection()
    self.clear = Mock()
    self.original = self.cuda.graph_launch
    timer = diag.GpuTimer(self.engine, self.cuda)
    self.policy = r2_host.Policy(self.engine, self.projection, self.clear, timer)
    self.addCleanup(self.policy.close)
    self.local = NS()
    cls = r2_host.session_type(v1.ParentSession, protocol, NS(_local=self.local))
    s = self.s = cls.__new__(cls)
    loaded = NS(sha256=r2_host.R2.spec['sha256'], policy=self.policy, engine=self.engine)
    s.host = NS(lock=threading.Lock(), loaded=loaded, frame_stats=Mock())
    s._nx4_policy = s._parallax_negotiated = True
    s._ccnc, s._policy, s.frames = object(), None, 0
    s._usb2 = lambda: True
    s._send = Mock()

  def request(self, frame=1, *, reset=True, route=0, idle=False):
    body = bytearray(v1.R2DiagnosticsTest()._make_req())
    replay.HEADER.pack_into(body, 0, frame, int(reset))
    eof = 1_000_000_000 + frame * 50_000_000
    offset = replay.HEADER.size + replay.CAMERA_BYTES
    struct.pack_into('<6f', body, offset + (replay.BASE + 4) * 4,
                     frame >> 16, frame & 65535, eof >> 48, (eof >> 32) & 65535, (eof >> 16) & 65535, eof & 65535)
    if idle:
      body = body[:8] + bytes(replay.MIN_SIZE - 8)
    if route:
      body.extend(bytes(replay.MAP_BYTES))
      struct.pack_into('<f', body, offset + (replay.ROUTE + 3) * 4, route)
      body[-1] = 1
    self.local.row = {}
    self.s._send.reset_mock()
    self.s.on_infer(NS(seq=23, payload=memoryview(body)))
    self.s._send.assert_called_once()
    kind, seq, self.parts = self.s._send.call_args.args
    self.assertEqual((kind, seq, len(self.parts[0])), (protocol.Msg.INFER_RESP, 23, 20))
    return protocol.unpack_infer_resp(self.parts[0])

  def test_captured_timeouts_detach_before_send_without_bulk_release(self):
    # Replay the captured deadline decisions. The first two resets are inside
    # prepare(), the third follows a normal camera step with 17,824 ticks.
    self.open()
    for frame, gpu, queue, total, ticks in ((91709, 36269, 14364, 52239, 1), (106983, 35074, 14892, 51937, 1),
                                            (124829, 28271, 30889, 60647, 17824)):
      px = history_policy()
      live = self.policy.projection = r2_host.LiveProjection(None, px)
      live.finish = v1.FakeProjection().finish
      previous = frame - 1, 1_000_000_000 + (frame - 1) * 50_000_000
      self.policy.last = (*previous, 0)
      self.s._policy = self.policy
      live._last, live._ticks = previous, 6100 if ticks == 1 else ticks - 1
      old = px.runner.context.frames
      old.update(dict.fromkeys(range(6006)))
      sent = []
      def snapshot(*_, sent=sent, old=old, px=px, live=live):
        sent.append((len(old), len(px.runner.context.frames), live._ticks))

      self.s._send.side_effect = snapshot
      self.engine.last_gpu_us = gpu
      with patch.object(r2_host.time, 'monotonic_ns', side_effect=[1, queue * 1000 + 1, total * 1000 + 1]):
        self.assertEqual(self.request(frame, reset=ticks == 1), (frame, protocol.Status.INFER_FAILED, gpu, queue, total))
      self.assertEqual(len(self.parts), 1)
      self.assertEqual(self.local.row['px_reset_frames'], ticks)
      self.assertEqual(self.local.row.get('px_prev_ticks'), 6100 if ticks == 1 else None)
      self.assertEqual(sent, [(6006 - (live.RELEASE_BATCH if ticks == 1 else 0), 0, 0)])
      self.assertIsNone(self.s._policy)
      before = len(old)
      self.assertEqual(self.request(frame + 3)[1], protocol.Status.OK)
      self.assertEqual(len(old), before - live.RELEASE_BATCH)

  def test_long_gil_holds_overlap_graph_even_on_camera_reset(self):
    self.open()
    self.cuda.duration_ns = 28_000_000
    self.policy.worker.submit(lambda: None).result()
    host_input = self.engine.host_input

    def pinned(key):
      if key == 'new_img':
        time.sleep(.001)  # Give PX the GIL during the first copy, as NumPy can do.
      return host_input(key)

    self.engine.host_input = pinned
    self.addCleanup(sys.setswitchinterval, sys.getswitchinterval())
    sys.setswitchinterval(.060)  # Model one long uninterrupted DECREF cascade.
    for frame, ms in ((91709, 25), (106983, 30), (124829, 35)):
      self.projection.burn_ns = ms * 1_000_000
      self.projection._ticks = 6100
      _, status, _, _, total = self.request(frame)
      self.assertEqual(status, protocol.Status.OK)
      self.assertLess(total, 45_000)
      self.assertGreaterEqual(self.policy.trace['px_start'], self.cuda.launched)
      row = self.local.row
      self.assertEqual((row['px_prev_ticks'], self.projection._ticks, row['px_thread']), (6100, 1, 'r2-px_0'))
      self.assertGreaterEqual(row['px_cpu_us'], ms * 1000)
      self.assertEqual((row['cuda_elapsed_us'], len(self.parts), self.parts[1].nbytes), (27654, 2, 2214 * 4))
      self.assertTrue(all(row[k] >= 0 for k, *_ in diag.STAGES))

  def test_no_early_release_with_missing_or_disabled_timing(self):
    for switch in ('JETLINK_TIMING_CUDA', 'JETLINK_TIMING', 'create', 'record'):
      cuda = AsyncCuda()
      cuda.fail = switch
      with patch.dict(os.environ, {switch: '0'}):
        self.open(cuda)
        self.cuda.graph_launch(object(), self.engine.stream)
        self.cuda.graph_launch(self.engine.graph_exec, self.engine.stream + 1)
        self.assertFalse(self.policy.px_ready.is_set())
        self.assertEqual(self.request()[1], protocol.Status.OK)
        self.assertGreaterEqual(self.policy.trace['px_start'], self.cuda.launched)
        self.assertNotIn('elapsed', cuda.names())
        self.assertEqual(self.request(2, reset=False)[1], protocol.Status.OK)
        self.assertEqual('gpu_launch_us' in self.local.row, switch == 'record')
        self.assertIsNone(self.local.row.get('cuda_elapsed_us'))
        self.policy.close()
        self.assertIs(cuda.graph_launch, self.original)

  def test_failure_before_launch_drains_and_rearms(self):
    self.open()
    self.assertEqual(self.request()[1], protocol.Status.OK)
    original = self.engine.host_input

    def fail(key):
      if key == 'new_img':
        raise ValueError('copy')
      return original(key)

    with patch.object(self.engine, 'host_input', fail):
      self.assertEqual(self.request(2, reset=False)[1], protocol.Status.INFER_FAILED)
    self.assertEqual(self.projection._ticks, 0)
    self.assertIsNone(self.s._policy)
    self.cuda.fail = 'launch'
    self.assertEqual(self.request(3)[1], protocol.Status.INFER_FAILED)
    self.cuda.fail = None
    with patch.object(self.engine, 'run', return_value={'outputs': self.engine.raw}):
      self.assertEqual(self.request(4)[1], protocol.Status.INFER_FAILED)
    self.assertEqual(self.request(5, reset=False)[1], protocol.Status.INFER_FAILED)
    self.assertEqual(self.request(6)[1], protocol.Status.OK)
    self.assertEqual(self.projection._ticks, 1)

  def test_route_change_then_exact_deadline_and_recovery(self):
    self.open()
    self.assertEqual(self.request(1, route=1)[1], protocol.Status.OK)
    self.assertEqual(self.request(2, reset=False, route=2)[1], protocol.Status.OK)
    self.assertEqual([c.args[0] for c in self.clear.call_args_list], [self.engine.inputs[n].device_ptr for n in replay.NAV_STATE])
    self.assertEqual(self.projection._ticks, 2)
    with patch.object(r2_host.time, 'monotonic_ns', side_effect=[1, 2_000_001, 50_000_001]):
      self.assertEqual(self.request(3), (3, 3, self.engine.last_gpu_us, 2000, 50000))
    self.assertEqual(len(self.parts), 1)
    self.assertEqual((self.local.row['px_prev_ticks'], self.local.row['px_reset_frames'], self.projection._ticks), (2, 1, 0))
    self.assertEqual(self.request(4, reset=False)[1], protocol.Status.INFER_FAILED)
    self.assertEqual(self.request(5)[1], protocol.Status.OK)

  def test_only_idle_reset_after_send_collects_old_cycles(self):
    class Cycle:
      pass

    self.addCleanup(gc.set_threshold, *gc.get_threshold())
    gc.set_threshold(80, 2, 1)
    self.open()
    self.assertTrue(gc.isenabled())
    self.assertEqual(gc.get_threshold()[:2], (80, 2))
    gc.collect()
    events = []

    def observe(phase, info):
      if phase == 'start':
        events.append(info['generation'])

    gc.callbacks.append(observe)
    self.addCleanup(gc.callbacks.remove, observe)
    obj = Cycle()
    obj.cycle = obj
    ref = weakref.ref(obj)
    gc.collect(1)
    del obj
    host_input = self.engine.host_input

    def pressure(key):
      if key == 'new_img':
        [[] for _ in range(2000)]  # 124829: GC overlapped the copy
      return host_input(key)

    with patch.object(self.engine, 'host_input', pressure), patch.object(
        self.projection, 'prepare', side_effect=lambda q: [[] for _ in range(2000)]):
      for frame in (81654, 91709, 106983, 124828, 124829):
        self.assertEqual(self.request(frame, reset=frame != 124829)[1], protocol.Status.OK)
    self.assertIn(0, events)
    self.assertGreater(events.count(1), 1)
    self.assertNotIn(2, events)
    self.assertIsNotNone(ref())
    self.s._send.side_effect = lambda *_: events.append('send')
    self.assertEqual(self.request(6, idle=True)[1], protocol.Status.OK)
    self.assertFalse(self.parts[1].any())
    self.assertIsNone(ref())
    self.assertEqual(events.count(2), 1)
    self.assertLess(events.index('send'), events.index(2))
    self.policy.close()
    self.assertEqual(gc.get_threshold(), (80, 2, 1))


class Startup(unittest.TestCase):
  def test_schedstats_is_logged_once(self):
    with tempfile.TemporaryDirectory() as tmp:
      path = Path(tmp) / 'sched'
      self.assertIsNone(diag.schedstats(path))
      for value in (0, 1):
        path.write_text(f'{value}\n')
        self.assertEqual(diag.schedstats(path), value)
    with patch.object(diag, 'schedstats', return_value=0), patch.object(diag.log, 'info') as info:
      r2_host.session_type(v1.ParentSession, protocol)
    self.assertEqual([c.args[0] % c.args[1:] for c in info.call_args_list], ['r2 diag v2 sched_schedstats=0'])


if __name__ == '__main__':
  unittest.main()
