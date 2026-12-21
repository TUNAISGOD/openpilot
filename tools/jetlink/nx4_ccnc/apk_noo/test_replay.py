"""Run with python3 -I -B test_replay.py. Set APK_NOO_ONNX to test the exact model as well."""
from functools import cache
import io
import os
from pathlib import Path
import runpy
import struct
import subprocess
import sys
import tempfile
from types import SimpleNamespace
from unittest.mock import patch

import numpy as np

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import replay as apk
from graphs import APK98, R2, identify


@cache
def rust_frames():
  with tempfile.TemporaryDirectory() as tmp:
    exe = Path(tmp) / ('grid8.exe' if os.name == 'nt' else 'grid8')
    subprocess.run(['rustc', '--edition=2021', HERE / 'grid8_fixture.rs', '-o', exe], check=True)
    data = io.BytesIO(subprocess.check_output([exe, APK98.profile, APK98.spec['sha256'], APK98.spec_sha]))
    assert subprocess.check_output([exe, R2.profile, R2.spec['sha256'], R2.spec_sha]) == data.getvalue()
  frames = []
  while length := data.read(4):
    frames.append(data.read(struct.unpack('<I', length)[0]))
  return tuple(frames)


def replace_word(body, index, value):
  copy = bytearray(body)
  struct.pack_into('<f', copy, apk.HEADER.size + apk.CAMERA_BYTES + index * 4, value)
  return bytes(copy)


def tensors(shapes, image_type=np.uint8):
  return {name: np.zeros(shape, image_type if 'img' in name else np.float32) for name, shape in shapes.items()}


def test_rust_grid8_payload_and_sideband():
  first, right, _, left, cancel, reset = map(apk.decode, rust_frames())
  assert [len(body) for body in rust_frames()] == [427380, 492916, 492916, 492916, 427380, 427380]
  assert first.reset and reset.reset
  assert not right.reset
  assert (right.frame, right.eof, right.route, right.speed) == (2, 1_100_000_000, 0x123456789abcdef0, 10.)
  assert left.route == right.route + 1
  np.testing.assert_array_equal(right.motion[[0, 3, 10, 11, 6411, 8459]], [2, 13, 1, 0xabcd, 0.75, 1])
  for frame in (first, cancel, reset):
    assert frame.route == 0
    assert not (frame.inputs['nav_map'].any() or frame.inputs['navigation'].any())
  for frame, command in ((right, 10), (left, 15)):
    assert frame.inputs['navigation'][0, command] == 1
    np.testing.assert_allclose(frame.inputs['navigation'][0, 46], .2)
    np.testing.assert_array_equal(frame.inputs['nav_map'].ravel()[[0, 1, -2, -1]], [1, 239, 171, 127])
  np.testing.assert_array_equal(right.inputs['new_img'][1, 5, 127], np.arange(256))
  np.testing.assert_array_equal(right.inputs['desire'], [0, 0, 0, 1, 0, 0, 0, 0])
  np.testing.assert_allclose(right.inputs['action_t'], [[.48, .375]])
  np.testing.assert_array_equal(right.inputs['traffic_convention'], [[1, 0]])
  warmup = apk.decode(struct.pack('<II', 0, apk.RESET_QUEUES | apk.WANT_STATE) + bytes(apk.MIN_SIZE - 8))
  assert warmup.reset and not warmup.motion.any() and not warmup.route


def test_bad_packets():
  first, right = rust_frames()[:2]
  for bad in (
    first[:-1], first + bytes(apk.MAP_BYTES), right[:-apk.MAP_BYTES], right[:apk.MIN_SIZE] + bytes(apk.MAP_BYTES),
    struct.pack('<II', 1, 1 << 4) + first[8:], replace_word(right, apk.ROUTE, 1.5), replace_word(right, apk.SPEED, -1),
    replace_word(first, apk.COMMAND + 10, 1), replace_word(right, apk.COMMAND + 15, 1),
    replace_word(right, apk.COMMAND + 46, 31), replace_word(right, apk.BASE + 5, 12),
    replace_word(right, apk.BASE + 3, 16), replace_word(right, apk.BASE + 10, 0), replace_word(right, apk.BASE + 8459, 0),
    replace_word(right, 3, float('nan')),
  ):
    with np.testing.assert_raises(ValueError):
      apk.decode(bad)
  assert apk.decode(replace_word(right, apk.COMMAND + 46, 30)).inputs['navigation'][0, 46] == 30


def test_state_feedback_and_raw_heads():
  observed = []
  outputs = tensors(apk.OUTPUTS)

  def infer(feed):
    assert set(feed) == set(apk.INPUTS)
    for name, value in feed.items():
      assert list(value.shape) == apk.INPUTS[name]
    observed.append({k: int(v.flat[0]) for k, v in feed.items() if k.startswith('state_')})
    for name, value in outputs.items():
      if name.startswith('next_'):
        value.flat[0] = len(observed)
    outputs['outputs'][0] = np.arange(22240) + len(observed)
    return outputs

  session = apk.Replay(infer)
  # A separate connection cannot resume another client's state without a reset.
  with np.testing.assert_raises_regex(ValueError, 'RESET_QUEUES'):
    session.step(rust_frames()[1])
  rows = [session.step(body) for body in rust_frames()]
  assert len(observed) == 6
  for key in observed[0]:
    expected = [0, 0, 2, 0, 0, 0] if key in apk.NAV_STATE else [0, 1, 2, 3, 4, 0]
    assert [sample[key] for sample in observed] == expected
  # Pinned outputs get reused by the next inference. The base must never be overwritten by the tail.
  np.testing.assert_array_equal(rows[0]['action'], np.arange(2063, 2067))
  np.testing.assert_array_equal(rows[0]['noo_lateral'], np.arange(22041, 22207))
  np.testing.assert_array_equal(rows[0]['noo_steer'], [22207])
  np.testing.assert_array_equal(rows[0]['noo_curb'], np.arange(22208, 22241))
  assert rows[0]['parallax_vision'].shape == (3588,)
  session.reset()
  with np.testing.assert_raises_regex(ValueError, 'RESET_QUEUES'):
    session.step(rust_frames()[2])


def test_rejected_frame_requires_fresh_reset():
  outputs = tensors(apk.OUTPUTS)
  session = apk.Replay(lambda _: outputs)
  first, second, third = rust_frames()[:3]
  late = replace_word(second, apk.BASE + 8, (1_100_000_000 >> 16) + 300)
  motion_start = apk.HEADER.size + apk.CAMERA_BYTES + 4 * apk.BASE
  motion_stop = apk.HEADER.size + apk.CAMERA_BYTES + 4 * apk.SPEED
  missing_timestamp = second[:motion_start] + bytes(motion_stop - motion_start) + second[motion_stop:]
  for invalid in (first[:100], third, first[:4] + bytes(4) + first[8:], late, missing_timestamp):
    session.step(first)
    with np.testing.assert_raises(ValueError):
      session.step(invalid)
    with np.testing.assert_raises_regex(ValueError, 'RESET_QUEUES'):
      session.step(second)
  warmup = struct.pack('<II', 0, apk.RESET_QUEUES | apk.WANT_STATE) + bytes(apk.MIN_SIZE - apk.HEADER.size)
  session.step(warmup)
  for name, bad in (
    ('outputs', np.zeros((1, 22040), np.float32)),
    ('outputs', np.full((1, 22240), np.nan, np.float32)),
    ('next_state_img_q', np.zeros((2, 5, 6, 128, 256), np.float16)),
    ('next_state_feat_q', np.full((128, 1, 16384), np.nan, np.float32)),
    ('next_state_map_features_q', np.full((128, 1, 64), np.inf, np.float32)),
    ('next_state_navigation_features_q', None),
  ):
    session.step(first)
    old = outputs.pop(name)
    if bad is not None:
      outputs[name] = bad
    with np.testing.assert_raises(ValueError):
      session.step(second)
    outputs[name] = old
    with np.testing.assert_raises_regex(ValueError, 'RESET_QUEUES'):
      session.step(third)


def test_host_tensor_bindings():
  def infer(feed):
    for key, value in feed.items():
      assert value.dtype == engine.inputs[key].dtype
    assert feed['new_img'][0, 0, 0, -1] == 255.
    return engine.outputs

  engine = SimpleNamespace(inputs=tensors(apk.INPUTS, np.float16), outputs=tensors(apk.OUTPUTS, np.float16), device_state=None, infer=infer)
  apk.Replay.for_jetlink_engine(engine, apk.SPEC).step(rust_frames()[0])
  for changed in ({'sha256': '0' * 64}, {'frame_skip': 8}, {'output_slices': {}}, R2.spec):
    with np.testing.assert_raises_regex(ValueError, 'contract mismatch'):
      apk.Replay.for_jetlink_engine(engine, {**apk.SPEC, **changed})
  engine.device_state = object()
  with np.testing.assert_raises_regex(ValueError, 'host feedback'):
    apk.Replay.for_jetlink_engine(engine, apk.SPEC)
  engine.device_state = None
  engine.inputs.pop('state_map_features_q')
  with np.testing.assert_raises_regex(ValueError, 'bindings'):
    apk.Replay.for_jetlink_engine(engine, apk.SPEC)


def test_device_feedback():
  # Run the real DeviceState reset, feedback and validation code with deferred
  # CUDA operations. The reply must leave all five copies outstanding.
  stream = []

  def zero(name, size, target_stream):
    assert target_stream is stream and size == memory[name].nbytes
    stream.append(lambda: memory[name].fill(0))

  def copy(dst, src, size, target_stream):
    assert target_stream is stream and size == memory[dst].nbytes == memory[src].nbytes
    stream.append(lambda: np.copyto(memory[dst], memory[src]))

  memory = tensors({**apk.INPUTS, **apk.OUTPUTS}, np.float16)
  bindings = {name: SimpleNamespace(name=name, shape=value.shape, dtype=value.dtype, nbytes=value.nbytes, device_ptr=name)
              for name, value in memory.items()}
  pinned = {name: memory[name] for name in apk.INPUTS if name not in apk.STATE_PAIRS}
  fake = SimpleNamespace(cudart=SimpleNamespace(memset_async=zero, memcpy_d2d_async=copy))
  module = HERE.parents[3] / 'third_party/jetlink/jetlink/server/backends/trt/device_state.py'
  with patch.dict(sys.modules, {'jetlink.server.backends.trt': fake}):
    device = runpy.run_path(str(module))['DeviceState']
    state = device.__new__(device)  # No driver, NVRTC or pinned allocations in this test.
    state.stream, state.bad = stream, [0]
    state.input_names = frozenset(apk.STATE_PAIRS)
    state.output_names = frozenset(apk.STATE_PAIRS.values())
    state.pairs = [(bindings[name], bindings[output]) for name, output in apk.STATE_PAIRS.items()]
    observed = []
    corrupt = None

    def run():
      state.before_run()
      for operation in stream:
        operation()
      stream.clear()
      assert all(np.isfinite(memory[key]).all() for key in apk.STATE_PAIRS)
      observed.append({key: int(memory[key].flat[0]) for key in apk.STATE_PAIRS})
      for name in apk.OUTPUTS:
        memory[name].fill(len(observed))
      if corrupt:
        memory[corrupt].flat[-1] = np.inf
      state.bad[0] = any(not np.isfinite(memory[name]).all() for name in state.output_names)
      state.enqueue_feedback()
      return {'outputs': memory['outputs']}

    engine = SimpleNamespace(stream=stream, device_state=state, graph_exec=object(), run=run, host_input=pinned.__getitem__,
                             inputs={k: bindings[k] for k in apk.INPUTS}, outputs={k: bindings[k] for k in apk.OUTPUTS})

    def session():
      return apk.Replay.for_jetlink_engine(engine, apk.SPEC, device_feedback=True)

    with patch.object(engine, 'device_state', None), np.testing.assert_raises_regex(ValueError, 'contract'):
      session()
    with patch.object(engine, 'graph_exec', None), np.testing.assert_raises_regex(ValueError, 'captured'):
      session()
    # Both navigation states have the same shape. Swapping them must still fail.
    swapped_outputs = dict(zip(apk.NAV_STATE, reversed(apk.NAV_STATE), strict=True))
    swapped = [(bindings[name], bindings[apk.STATE_PAIRS[swapped_outputs.get(name, name)]]) for name in apk.STATE_PAIRS]
    with patch.object(state, 'pairs', swapped), np.testing.assert_raises_regex(ValueError, 'contract'):
      session()
    replay = session()
    rows = []
    for body in rust_frames():
      rows.append(replay.step(body))
      assert len(stream) == 5
      for name, value in apk.decode(body).inputs.items():
        np.testing.assert_array_equal(pinned[name], value)
    for key in apk.STATE_PAIRS:
      expected = [0, 0, 2, 0, 0, 0] if key in apk.NAV_STATE else [0, 1, 2, 3, 4, 0]
      assert [frame[key] for frame in observed] == expected
    np.testing.assert_array_equal(rows[0]['noo_steer'], [1])

    first, right, third = rust_frames()[:3]
    replay = session()
    with np.testing.assert_raises_regex(ValueError, 'RESET_QUEUES'):
      replay.step(right)
    replay.step(first)
    for corrupt in apk.OUTPUTS:
      with np.testing.assert_raises(ValueError if corrupt == 'outputs' else FloatingPointError):
        replay.step(right)
      assert state.needs_reset
      with np.testing.assert_raises_regex(ValueError, 'RESET_QUEUES'):
        replay.step(third)
      corrupt = None
      replay.step(first)
      assert not any(observed[-1].values())
    # A failure after only one of the two clears is queued needs a full reset.
    def fail_second_clear(name, size, target_stream):
      if name == apk.NAV_STATE[1]:
        raise RuntimeError('CUDA failure')
      zero(name, size, target_stream)

    with patch.object(fake.cudart, 'memset_async', fail_second_clear):
      with np.testing.assert_raises_regex(RuntimeError, 'CUDA failure'):
        replay.step(right)
    assert state.needs_reset and len(stream) == 6
    replay.step(first)
    assert not any(observed[-1].values())


def test_graph_identity():
  assert R2.profile != APK98.profile and R2.stem != APK98.stem
  for first, second in ((APK98, R2), (R2, APK98)):
    first.check(first.spec)
    with np.testing.assert_raises_regex(ValueError, 'contract mismatch'):
      first.check(second.spec)
    with patch.object(Path, 'stat', return_value=SimpleNamespace(st_size=first.spec['nbytes'])):
      with patch('graphs.sha256', return_value=second.spec['sha256']):
        with np.testing.assert_raises_regex(ValueError, 'exact APK'):
          identify(Path(first.stem))
      with patch('graphs.sha256', return_value=first.spec['sha256']):
        assert identify(Path(second.stem)) is first


def test_exact_onnx():
  if not os.environ.get('APK_NOO_ONNX'):
    import pytest
    pytest.skip('set APK_NOO_ONNX for CPU replay')
  source = Path(os.environ['APK_NOO_ONNX'])
  session = apk.open_onnx(source)
  assert session.graph.spec['nbytes'] == source.stat().st_size
  results = [session.step(body) for body in rust_frames()]
  for name, values in results[0].items():
    np.testing.assert_array_equal(values, results[-1][name])
  # Same camera and desire, different navigation. Compare multiple blank frames after withdrawal.
  def run(left):
    session.step(rust_frames()[0])
    right = rust_frames()[1]
    command = replace_word(replace_word(right, apk.COMMAND + 10, 0), apk.COMMAND + 15, 1) if left else right
    active = session.step(command)
    blank = []
    for frame in range(3, 8):
      body = bytearray(rust_frames()[0])
      apk.HEADER.pack_into(body, 0, frame, 0)
      eof = 1_000_000_000 + frame * 50_000_000
      for i, value in [(5, frame), (8, eof >> 16), (9, eof & 65535)]:
        body = replace_word(body, apk.BASE + i, value)
      blank.append(session.step(body))
    return active, blank

  right, after_right = run(False)
  left, after_left = run(True)
  assert not np.array_equal(right['noo_lateral'], left['noo_lateral'])
  for key in ('plan', 'action', 'hidden_state', 'parallax_vision'):
    np.testing.assert_array_equal(right[key], left[key])
  for a, b in zip(after_left, after_right, strict=True):
    for key in a:
      np.testing.assert_array_equal(a[key], b[key])


if __name__ == '__main__':
  if not __debug__:
    raise RuntimeError('Run the tests without -O')
  for test in (test_rust_grid8_payload_and_sideband, test_bad_packets, test_state_feedback_and_raw_heads,
               test_rejected_frame_requires_fresh_reset, test_host_tensor_bindings, test_device_feedback,
               test_graph_identity, test_exact_onnx):
    if test is test_exact_onnx and not os.environ.get('APK_NOO_ONNX'):
      print('Skipped CPU replay. Set APK_NOO_ONNX to the original model path.')
      continue
    test()
    print('OK', test.__name__)
