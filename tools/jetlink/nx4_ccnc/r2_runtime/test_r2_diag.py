"""Unit tests for r2_host failure diagnostics and timing preservation."""
import sys
import threading
from pathlib import Path
from types import SimpleNamespace as NS
import unittest
from unittest.mock import Mock, patch

import numpy as np

HERE = Path(__file__).resolve().parent
APK = HERE.parent / 'apk_noo'
REPO = HERE.parents[3]
sys.path[:0] = [str(HERE), str(APK), str(REPO / 'third_party/jetlink')]

import protocol
import r2_host
import replay


class ParentSession:
  """Minimal Session.on_infer equivalent (standalone without Jetson backends)."""
  def on_infer(self, msg):
    with self.host.lock:
      return self._infer(self.host.loaded, msg)


class FakeEngine:
  stream = 1
  last_gpu_us = 28_100
  graph_exec = object()

  def __init__(self):
    self.arrays = {
        k: np.zeros(shape, replay._dtype(k, np.float16))
        for k, shape in replay.INPUTS.items()
    }
    self.device_state = NS(stream=self.stream, reset=Mock(), validate=Mock(), pairs=[])
    self.inputs = {k: NS(device_ptr=i, nbytes=4) for i, k in enumerate(replay.INPUTS)}
    self.raw = np.zeros((1, 22240), '<f4')

  def host_input(self, key):
    return self.arrays[key]

  def run(self):
    return {'outputs': self.raw}


class FakeProjection:
  def reset(self):
    pass

  def prepare(self, q):
    return None

  def finish(self, q, raw, prepared):
    return np.zeros(r2_host.REPLY, '<f4')


class R2DiagnosticsTest(unittest.TestCase):
  def setUp(self):
    self.engine = FakeEngine()
    self.policy = r2_host.Policy(self.engine, FakeProjection(), Mock())
    self.addCleanup(self.policy.close)
    loaded = NS(sha256=r2_host.R2.spec['sha256'], policy=self.policy, engine=self.engine)
    cls = r2_host.session_type(ParentSession, protocol)
    s = self.session = cls.__new__(cls)
    s.host = NS(lock=threading.Lock(), loaded=loaded, frame_stats=Mock())
    s.request = NS(sha256=loaded.sha256)
    s.frames = 0
    s._policy = self.policy
    s._ccnc = object()
    s._usb2 = lambda: True
    s._nx4_policy = True
    s._parallax_negotiated = True
    s.telemetry = NS(read=lambda: {})
    s._send = Mock()

  def _make_req(self, frame=7, flags=replay.RESET_QUEUES, eof=1_000_000_000):
    scalars = np.zeros(replay.PIXELS, '<f4')
    scalars[8:12] = 1, 0, 0.48, 0.375
    scalars[12:23] = 2, 6, 0, 0, 0, frame, 0, 0, eof >> 16, eof & 65535, 1
    return replay.HEADER.pack(frame, flags) + bytes(replay.CAMERA_BYTES) + scalars.tobytes()

  def _call(self, body, seq=9454):
    self.session._send.reset_mock()
    self.session.on_infer(NS(seq=seq, payload=memoryview(body)))
    self.session._send.assert_called_once()
    kind, sent_seq, parts = self.session._send.call_args.args
    self.assertEqual(kind, protocol.Msg.INFER_RESP)
    self.assertEqual(sent_seq, seq)
    self.assertEqual(len(parts), 1)
    return protocol.unpack_infer_resp(parts[0])

  def test_deadline_timeout_preserves_measured_timings_and_reuses_monotonic_calls(self):
    req = self._make_req(frame=7249)
    self.engine.last_gpu_us = 34_516
    with (patch.object(r2_host.time, 'monotonic_ns', side_effect=[1_000_000, 13_651_000, 51_500_000]),
          patch.object(r2_host.log, 'warning') as warn):
      frame, status, gpu, queue, total = self._call(req, seq=9454)
    self.assertEqual((frame, status, gpu, queue, total), (7249, protocol.Status.INFER_FAILED, 34_516, 12_651, 50_500))
    self.assertIsNone(self.session._policy)
    self.assertGreaterEqual(self.engine.device_state.reset.call_count, 1)
    warn.assert_called_once()
    formatted = warn.call_args.args[0] % warn.call_args.args[1:]
    self.assertIn('r2 infer timeout', formatted)
    self.assertIn('exc=TimeoutError', formatted)
    self.assertIn('gpu_us=34516', formatted)
    self.assertIn('queue_us=12651', formatted)
    self.assertIn('total_us=50500', formatted)

  def test_test_host_deadline_side_effect_three_calls_no_stop_iteration(self):
    req = self._make_req(frame=1)
    self.engine.last_gpu_us = 100
    with (patch.object(r2_host.time, 'monotonic_ns', side_effect=[1, 2, 50_000_001]),
          patch.object(r2_host.log, 'warning')):
      frame, status, gpu, queue, total = self._call(req, seq=11)
    self.assertEqual((frame, status, gpu, queue, total), (1, protocol.Status.INFER_FAILED, 100, 0, 50_000))

  def test_mid_step_exception_preserves_best_effort_timings(self):
    req = self._make_req(frame=10)
    self.engine.last_gpu_us = 27_900
    self.engine.raw = np.full((1, 22240), np.nan, '<f4')
    with (patch.object(r2_host.time, 'monotonic_ns', side_effect=[1_000_000, 4_000_000, 35_000_000]),
          patch.object(r2_host.log, 'warning') as warn):
      frame, status, gpu, queue, total = self._call(req, seq=12)
    self.assertEqual((frame, status, gpu, queue, total), (10, protocol.Status.INFER_FAILED, 27_900, 3_000, 34_000))
    formatted = warn.call_args.args[0] % warn.call_args.args[1:]
    self.assertIn('r2 infer failed', formatted)
    self.assertIn('exc=ValueError', formatted)
    self.assertIn('Invalid r2 output', formatted)

  def test_pre_run_exception_reports_zero_gpu_and_queue_and_rate_limits_logs(self):
    req = self._make_req(frame=11)
    self.session._nx4_policy = False
    with (patch.object(r2_host.time, 'monotonic_ns', side_effect=[
        1_000_000_000, 1_000_500_000,
        1_100_000_000, 1_100_400_000,
        1_200_000_000, 1_200_300_000,
        2_000_300_000, 2_000_500_000,
    ]), patch.object(r2_host.log, 'warning') as warn):
      r1 = self._call(req, seq=20)
      r2 = self._call(req, seq=21)
      r3 = self._call(req, seq=22)
      r4 = self._call(req, seq=23)
    self.assertEqual(r1, (11, protocol.Status.INFER_FAILED, 0, 0, 500))
    self.assertEqual(r2, (11, protocol.Status.INFER_FAILED, 0, 0, 400))
    self.assertEqual(r3, (11, protocol.Status.INFER_FAILED, 0, 0, 300))
    self.assertEqual(r4, (11, protocol.Status.INFER_FAILED, 0, 0, 200))
    self.assertEqual(warn.call_count, 2)
    second = warn.call_args_list[1].args[0] % warn.call_args_list[1].args[1:]
    self.assertIn('suppressed=2', second)

  def test_u32_clamps_negative_and_overflow_timings(self):
    req = self._make_req(frame=12)
    self.engine.last_gpu_us = 1 << 40
    with (patch.object(r2_host.time, 'monotonic_ns', side_effect=[10_000_000, 5_000_000, 9_000_000_000_000]),
          patch.object(r2_host.log, 'warning')):
      frame, status, gpu, queue, total = self._call(req, seq=30)
    self.assertEqual(frame, 12)
    self.assertEqual(status, protocol.Status.INFER_FAILED)
    self.assertEqual(gpu, 0xFFFF_FFFF)
    self.assertEqual(queue, 0)
    self.assertEqual(total, 0xFFFF_FFFF)


if __name__ == '__main__':
  unittest.main()
