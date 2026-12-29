"""python -IB test_host.py /path/to/px421/out/parallax421 /path/to/v4.2.14/parallax_v4.npz /path/to/2026-12-21_jetlink-apk100"""
import argparse
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
from types import SimpleNamespace as NS
from unittest.mock import Mock, patch
import zipfile

os.environ.update(OPENBLAS_NUM_THREADS='1', OMP_NUM_THREADS='1')
HERE = Path(__file__).resolve().parent
APK = HERE.parent / 'apk_noo'
sys.path[:0] = [str(HERE), str(APK)]
import numpy as np
from test_r2_reply import PX4214, R2, check_stream, digest, pinned, saved
from r2_reply import Reply
import build
import replay
import r2_host
import split
sys.path.insert(0, str(HERE.parent / 'pull_update'))
import packages


class Engine:
  stream = 1
  last_gpu_us = 100
  graph_exec = None

  def __init__(self):
    def bindings(shapes):
      return {k: NS(name=k, shape=shape, dtype=replay._dtype(k, np.float16), device_ptr=i, nbytes=4)
              for i, (k, shape) in enumerate(shapes.items())}
    self.inputs, self.outputs = bindings(replay.INPUTS), bindings(replay.OUTPUTS)
    self.arrays = {k: np.zeros(b.shape, b.dtype) for k, b in self.inputs.items()}

  def configure_state_feedback(self, pairs):
    self.device_state = NS(stream=self.stream, reset=Mock(), validate=Mock(),
                           pairs=[(self.inputs[k], self.outputs[v]) for k, v in pairs.items()])

  def warm(self):
    self.graph_exec = object()

  def run(self):
    return {'outputs': self.raw[None]}

  def host_input(self, key):
    return self.arrays[key]


class Host:
  def __init__(self, camera):
    from jetlink import protocol
    from jetlink.server.session import Session
    from jetlink.spec import ModelSpec
    self.p = protocol
    self.clear = Mock()
    self.engine = Engine()
    spec = ModelSpec.from_dict(R2.spec)
    with patch.dict(sys.modules, {'jetlink.server.backends.trt': NS(cudart=NS(memset_async=self.clear))}):
      self.loaded = r2_host.warm(self.engine, spec, camera)
    cls = r2_host.session_type(Session, protocol)
    s = self.session = cls.__new__(cls)
    s.host = NS(lock=threading.Lock(), loaded=self.loaded, frame_stats=Mock())
    s.request = spec
    s.frames = 0
    s._policy = None
    s._ccnc = object()
    s._usb2 = lambda: True
    s._nx4_policy = s._parallax_negotiated = True
    s.telemetry = NS(read=lambda: {'test': True})
    s._send = Mock()

  def request(self, body, raw):
    self.engine.raw = raw
    self.session._send.reset_mock()
    self.session.on_infer(NS(seq=11, payload=memoryview(body)))
    self.session._send.assert_called_once()
    kind, seq, parts = self.session._send.call_args.args
    assert kind == self.p.Msg.INFER_RESP and seq == 11
    return self.p.unpack_infer_resp(parts[0]), parts[1:]

  def step(self, body, raw, *, body_sha256, raw_sha256):
    assert digest(body) == body_sha256 and digest(raw) == raw_sha256
    (frame, status, gpu, _, total), tail = self.request(body, raw)
    assert status == self.p.Status.OK and gpu == 100 and total < 50000 and len(tail) == 1, (frame, status, gpu, total)
    row, = tail
    return Reply(frame, int(row[2066]), row.tobytes())

  def negative(self, samples):
    (first, raw), (second, next_raw), (third, _) = samples[:3]
    ok, failed = self.p.Status.OK, self.p.Status.INFER_FAILED
    assert self.request(first, raw)[0][1] == ok
    assert self.request(third, raw)[0][1] == failed
    assert self.request(second, next_raw)[0][1] == failed
    self.session._nx4_policy = False
    assert self.request(first, raw)[0][1] == failed
    self.session._nx4_policy = True
    corrupt = raw.copy()
    corrupt[0] = np.nan
    assert self.request(first, corrupt)[0][1] == failed
    with patch.object(r2_host.time, 'monotonic_ns', side_effect=[1, 2, 50_000_001]):
      assert self.request(first, raw)[0][1] == failed
    assert self.request(second, next_raw)[0][1] == failed
    reset = replay.HEADER.pack(36, 1) + bytes(replay.MIN_SIZE - 8)
    reply, tail = self.request(reset, raw)
    assert reply[1] == ok and not tail[0].any()
    assert self.request(second, next_raw)[0][1] == failed
    body = first[:4] + (3).to_bytes(4, 'little') + first[8:]
    reply, tail = self.request(body, raw)
    assert reply[1] == ok and len(tail) == 2 and b'test' in tail[-1]

  def observation(self, samples):
    # The USB protocol carries mode and motion, not the gear. Replay
    # contiguous camera exposures with no route or PX request through the
    # actual r2 session, then authorize one D tick and withdraw it immediately.
    before = self.engine.device_state.reset.call_count
    for i, (body, raw) in enumerate(samples[6:]):  # recording frames 20..53
      request = bytearray(body[:replay.MIN_SIZE])
      head = np.frombuffer(request, '<f4', replay.PIXELS, replay.HEADER.size + replay.CAMERA_BYTES)
      head[replay.BASE] = 2 if i == 32 else 0
      head[replay.BASE + 1] = head[replay.SPEED] = 0
      head[replay.ROUTE:] = 0
      (_, status, gpu, _, _), tail = self.request(request, raw)
      assert status == self.p.Status.OK and gpu == 100 and len(tail) == 1
      row, = tail
      if i == 32:
        assert row[2066] == 2
      else:
        assert not row[2066:].any()
    assert self.engine.device_state.reset.call_count == before + 1


def check_unload(host):
  # Exercise the actual patched EngineHost used by the prebuilt runtime.
  # Simulate only the GPU close and allocator, with a Session still alive.
  from jetlink.server import session
  owner, policy = host.session.host, host.loaded.policy
  owner.emit, owner.snapshot = Mock(), Mock()
  order = []

  def closed():
    assert owner.loaded is None and policy.worker is None
    assert policy.engine is None and policy.projection is None and policy.gpu is None
    order.append('engine')

  host.engine.close = closed
  with patch.object(session, '_release_memory', side_effect=lambda: order.append('heap')):
    session.EngineHost._unload(owner)
    session.EngineHost._unload(owner)
  assert order == ['engine', 'heap']
  owner.emit.assert_called_once()


def check_install_probe(bundle, root, raw):
  # Load the exact PX421 server entry point used on the Jetson. Exercise the
  # installer probe independently of the archive's already encoded requests.
  engine = Engine()
  engine.raw = raw
  engine.close = Mock()
  backend = NS(TrtBackend=lambda: NS(tag=lambda: 'mock'), cudart=NS(memset_async=Mock()))
  modules = {'jetlink.server.backends.trt': backend, 'jetlink.server.backends.trt.engine': NS(TrtEngine=lambda _: engine)}
  plan = root / 'synthetic.plan'
  plan.with_suffix('.json').write_text(json.dumps({'spec': R2.spec}))
  with patch.dict(sys.modules, modules), patch('os.getuid', return_value=1000):
    r2_host.probe(bundle / 'runtime', plan, 'mock')
  assert engine.device_state.validate.call_count == 36
  engine.close.assert_called_once()


def stage_host(bundle, weights, root):
  # Use the installer's actual allowlist and PX4214 changes. parallax_wire
  # detects the split turn/curb engines at import time.
  parts = [dict(name=name, size=1, sha256='0' * 64) for name in split.NAMES]
  path = root / packages.SELECTOR
  build.selector(path, parts)
  archive = path.read_bytes()
  first = dict(name=packages.SELECTOR, size=len(archive), sha256=digest(archive))
  api = packages.installer(archive, {'files': [first, *parts]}, root / 'installer')
  runtime = api.copy_runtime(bundle, root, weights)
  marks = api.link.host_marks(root, True)
  print('PX4214 runtime:', len(marks), 'files,', sum(mark[1] for mark in marks.values()), 'bytes')
  sys.path[:0] = [str(runtime / 'third_party/jetlink'), str(runtime)]
  from jetlink import parallax_wire as px
  from jetlink.spec import ModelSpec
  assert not px.V8 and px.CAPABILITY == api.link.WIRE[api.link.PX] == 'carrot_parallax_v4214_bsd'
  assert px.WEIGHTS_SHA == api.link.PX_WEIGHTS
  return ModelSpec.from_dict(json.loads((runtime / api.link.GRAPH).read_bytes()))


def main():
  parser = argparse.ArgumentParser(description=__doc__)
  parser.add_argument('bundle', type=Path)
  parser.add_argument('weights', type=Path)
  parser.add_argument('evidence', type=Path)
  args = parser.parse_args()
  if not __debug__:
    raise ValueError('Assertions required')
  data = pinned(args.evidence / 'r2-usb-offline-gpt-1222/requests-v2-172.zip',
                '9ef1ea66c94eaeafba31f8af04ab434ec694b0011eae0d47e0f36fa076cae79d')
  with zipfile.ZipFile(io.BytesIO(data)) as archive, tempfile.TemporaryDirectory() as tmp:
    camera = stage_host(args.bundle.resolve(), args.weights.read_bytes(), Path(tmp))
    native = Path(tmp) / 'check_reply'
    subprocess.run(['rustc', '--edition=2021', APK / 'r2_reply_fixture.rs', '-o', native], check=True)
    for side, rows, reference in saved(args.evidence):
      if side == 'orin':
        check_install_probe(Path(tmp), Path(tmp), rows[0])
      host = Host(camera)
      try:
        samples = check_stream(host, archive, side, rows, reference, native, PX4214)
        assert host.engine.device_state.reset.call_count == 7  # initial + six recording boundaries
        assert host.engine.device_state.validate.call_count == 172
        # Ten changes of route ID without a full reset. Each must clear only
        # the two navigation bindings, ordered after the previous feedback.
        assert host.clear.call_count == 20
        assert [call.args for call in host.clear.call_args_list] == [
          (host.engine.inputs[name].device_ptr, 4, host.engine.stream) for name in replay.NAV_STATE] * 10
        host.observation(samples)
        host.negative(samples)
        check_unload(host)
      finally:
        host.loaded.policy.close()


if __name__ == '__main__':
  main()
