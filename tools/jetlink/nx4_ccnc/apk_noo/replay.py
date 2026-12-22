"""Offline Jetlink v2 INFER_REQ decoder for the APK 98 and APK 100 r2 Springbock graphs.

Use one Replay per recording/connection. It never registers a live profile or
encodes an INFER_RESP. The three NOO heads are returned separately for analysis.
"""
from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
import struct
import sys
from typing import NamedTuple

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parent))
from graphs import APK98, identify


# The existing TensorRT fixture is *only* an APK 98 engine. Matching shapes
# alone cannot authorize its use for an r2 comparison.
PROFILE_ID, SPEC_SHA, SPEC = APK98.profile, APK98.spec_sha, APK98.spec
INPUTS = SPEC['input_shapes']
OUTPUTS = SPEC['output_shapes']
STATE_PAIRS = {name: 'next_' + name for name in INPUTS if name.startswith('state_')}
NAV_STATE = ('state_map_features_q', 'state_navigation_features_q')
# px420_wire.rs packs these fields into the request body, after <frame, flags> and camera.
HEADER = struct.Struct('<II')
RESET_QUEUES, WANT_STATE = 1, 2
CAMERA_BYTES = 2 * 6 * 128 * 256
MAP_BYTES = 256 * 256
BASE = 12
SPEED = BASE + 10 + 1 + 6400 + 16 * 128 + 16
ROUTE = SPEED + 1
COMMAND = ROUTE + 4
PIXELS = COMMAND + 47
MIN_SIZE = HEADER.size + CAMERA_BYTES + 4 * PIXELS


def _counter(limbs):
  if np.any((limbs < 0) | (limbs > 65535) | (limbs != np.floor(limbs))):
    raise ValueError('Invalid Grid8 counter')
  value = 0
  for word in limbs:
    value = (value << 16) | int(word)
  return value


class Request(NamedTuple):
  frame: int
  reset: bool
  eof: int
  route: int
  speed: float
  motion: np.ndarray
  inputs: dict[str, np.ndarray]


def decode(body: bytes, *, map_buffer=None) -> Request:
  """Read exactly one v2 Grid8 payload, excluding the outer JLNK header and padding."""
  if len(body) not in (MIN_SIZE, MIN_SIZE + MAP_BYTES):
    raise ValueError('Wrong Grid8 frame length')
  frame, flags = HEADER.unpack_from(body)
  if flags & ~(RESET_QUEUES | WANT_STATE):
    raise ValueError('Unexpected Grid8 flags')
  image = np.frombuffer(body, np.uint8, CAMERA_BYTES, HEADER.size)
  head = np.frombuffer(body, '<f4', PIXELS, HEADER.size + CAMERA_BYTES)
  if not np.isfinite(head).all() or head[SPEED] < 0:
    raise ValueError('Invalid Grid8 scalars')
  motion = head[BASE:SPEED]
  eof = 0
  if motion.any():
    eof = _counter(motion[6:10])
    if (motion[0] not in (0, 1, 2) or motion[1] < 0 or motion[3] not in range(16)
        or _counter(motion[4:6]) != frame or not eof or tuple(head[8:10]) not in ((1, 0), (0, 1))):
      raise ValueError('Invalid Grid8 motion')
    side, mel, mask = motion[11:6411], motion[6411:8459].reshape(16, 128), motion[8459:]
    if (motion[10] not in (0, 1) or (not motion[10] and side.any())
        or np.any((side < 0) | (side > 65535) | (side != np.floor(side)))
        or np.any((mask != 0) & (mask != 1)) or mel[mask == 0].any()):
      raise ValueError('Invalid Grid8 sensor data')

  route = _counter(head[ROUTE:COMMAND])
  nav = head[COMMAND:PIXELS]
  if bool(route) != (len(body) > MIN_SIZE) or (not route and nav.any()):
    raise ValueError('Grid8 route, command and map disagree')
  nav_map = np.empty(INPUTS['nav_map'], np.float32) if map_buffer is None else map_buffer
  if route:
    # The 100 m turn gate is internal to the model. Other valid maneuvers
    # and longer distances (up to 3000 m in modeld) still feed navigation.
    if nav.any() and (np.count_nonzero(nav[:46]) != 1 or np.max(nav[7:46]) != 1 or not 0 <= nav[46] <= 30):
      raise ValueError('Invalid Grid8 maneuver')
    # Pixel pairs arrive as little-endian uint16, already in image byte order.
    pixels = np.frombuffer(body, np.uint8, MAP_BYTES, MIN_SIZE)
    if not pixels.any():
      raise ValueError('Empty route map')
    np.copyto(nav_map.reshape(-1), pixels, casting='safe')
  else:
    nav_map.fill(0)
  # The graph takes exactly these six inputs plus the five state queues.
  # Keep the speed, counters, motion, BSD, side images and audio out of the graph.
  inputs = {
    'new_img': image.reshape(INPUTS['new_img']),
    'desire': head[:8],
    'traffic_convention': head[8:10].reshape(1, 2),
    'action_t': head[10:12].reshape(1, 2),
    'nav_map': nav_map,
    'navigation': nav.reshape(1, 47),
  }
  return Request(frame, bool(flags & RESET_QUEUES), eof, route, float(head[SPEED]), motion, inputs)


def _dtype(name, image_type=np.uint8):
  return image_type if name in ('new_img', 'state_img_q', 'next_state_img_q') else np.float32


def _check_outputs(result, shapes, image_type):
  if set(result) != set(shapes):
    raise ValueError('Wrong Springbock output set')
  for name, shape in shapes.items():
    value = result[name]
    if list(value.shape) != shape or value.dtype != _dtype(name, image_type) or not np.isfinite(value).all():
      raise ValueError(f'Invalid Springbock output {name}')


class Replay:
  """State for one offline stream. A bad frame invalidates all five histories."""
  def __init__(self, infer, *, image_type=np.uint8, graph=APK98):
    self.graph = graph
    self._infer = infer
    self._image_type = image_type
    self._state = {name: np.zeros(INPUTS[name], _dtype(name, image_type)) for name in STATE_PAIRS}
    self.reset()

  @classmethod
  def for_jetlink_engine(cls, engine, source_spec, *, device_feedback=False):
    """Use a dedicated, caller-verified offline plan. The caller owns its lifetime.

    For device feedback, configure_state_feedback(STATE_PAIRS) before warm()
    and opt in here. A missing device graph or different state contract fails.
    """
    APK98.check(source_spec)
    if not device_feedback and engine.device_state is not None:
      raise ValueError('Replay requires host feedback for all five states')
    for bindings, shapes in ((engine.inputs, INPUTS), (engine.outputs, OUTPUTS)):
      if set(bindings) != set(shapes) or any(
        list(bindings[k].shape) != shape or bindings[k].dtype != _dtype(k, np.float16) for k, shape in shapes.items()
      ):
        raise ValueError('Wrong APK 98 TensorRT bindings')
    if device_feedback:
      return _DeviceReplay(engine)
    return cls(engine.infer, image_type=np.float16)

  def reset(self):
    self._last = None
    self._reset_history(nav_only=False)

  def _reset_history(self, *, nav_only):
    for name in NAV_STATE if nav_only else STATE_PAIRS:
      self._state[name].fill(0)

  def _run(self, inputs):
    image = inputs['new_img'].astype(self._image_type, copy=False)
    result = self._infer({**inputs, **self._state, 'new_img': image})
    _check_outputs(result, OUTPUTS, self._image_type)
    # Only commit a complete, valid inference. The backend may reuse its buffers.
    for name, array in self._state.items():
      np.copyto(array, result[STATE_PAIRS[name]], casting='no')
    return result['outputs']

  def step(self, body: bytes) -> dict[str, np.ndarray]:
    try:
      req = decode(body)
      if not req.eof and (req.frame or not req.reset or req.route):
        raise ValueError('Missing camera timestamp outside warmup')
      if req.reset:
        self.reset()
      elif self._last is None:
        raise ValueError('First request requires RESET_QUEUES')
      else:
        frame, eof, route = self._last
        if req.frame != frame + 1 or (eof and req.eof and not 35_000_000 <= req.eof - eof <= 65_000_000):
          raise ValueError('Discontinuous replay, reset required')
        if route != req.route:
          # On withdrawal or rerouting the old map can reappear four frames later.
          # Do not discard the independent camera, desire or feature histories.
          self._reset_history(nav_only=True)

      row = self._run(req.inputs)[0].copy()
      self._last = req.frame, req.eof, req.route
      return {key: row[start:stop] for key, (start, stop) in self.graph.spec['output_slices'].items()}
    except Exception:
      self.reset()
      raise


class _DeviceReplay(Replay):
  """One warmed TrtEngine owns all five queues, including their finite scans."""
  def __init__(self, engine):
    state = engine.device_state
    if (state is None or state.stream != engine.stream or state.input_names != STATE_PAIRS.keys()
        or state.output_names != frozenset(STATE_PAIRS.values())
        or {a.name: b.name for a, b in state.pairs} != STATE_PAIRS):
      raise ValueError('Wrong APK 98 device feedback contract')
    if engine.graph_exec is None:
      raise ValueError('Device feedback requires a captured CUDA graph')
    from jetlink.server.backends.trt import cudart
    self.graph = APK98
    self._cuda = cudart
    self._engine = engine
    self.reset()

  def _reset_history(self, *, nav_only):
    if not nav_only:
      self._engine.device_state.reset()
      return
    # The previous reply can precede its D2D feedback. Queue both clears
    # after those copies and before the next graph on the very same stream.
    for name in NAV_STATE:
      target = self._engine.inputs[name]
      self._cuda.memset_async(target.device_ptr, target.nbytes, self._engine.stream)

  def _run(self, inputs):
    # Convert uint8 directly into the pinned FP16 input, without a staging image.
    for name, array in inputs.items():
      np.copyto(self._engine.host_input(name), array, casting='safe')
    result = self._engine.run()
    self._engine.device_state.validate()
    _check_outputs(result, {'outputs': OUTPUTS['outputs']}, np.float16)
    return result['outputs']


def open_onnx(source: Path) -> Replay:
  graph = identify(source)

  import onnxruntime as ort
  options = ort.SessionOptions()
  options.intra_op_num_threads = 4
  options.inter_op_num_threads = 1
  options.graph_optimization_level = ort.GraphOptimizationLevel.ORT_DISABLE_ALL
  session = ort.InferenceSession(str(source), sess_options=options, providers=['CPUExecutionProvider'])
  for bindings, shapes in ((session.get_inputs(), INPUTS), (session.get_outputs(), OUTPUTS)):
    expected = {name: (shape, 'tensor(uint8)' if _dtype(name) == np.uint8 else 'tensor(float)') for name, shape in shapes.items()}
    if {item.name: (item.shape, item.type) for item in bindings} != expected:
      raise ValueError('Wrong Springbock ONNX bindings')
  return Replay(lambda feed: dict(zip(OUTPUTS, session.run(list(OUTPUTS), feed), strict=True)), graph=graph)


if __name__ == '__main__':
  parser = argparse.ArgumentParser(description=__doc__)
  parser.add_argument('source', type=Path, help='Original APK Get ONNX')
  parser.add_argument('frames', type=Path, nargs='+', help='One unpadded Grid8 INFER_REQ body per file, oldest first')
  args = parser.parse_args()
  replay = open_onnx(args.source)
  for path in args.frames:
    body = path.read_bytes()
    heads = replay.step(body)
    print(json.dumps({'profile': replay.graph.profile, 'frame': HEADER.unpack_from(body)[0],
                      'head_sha256': {k: hashlib.sha256(v).hexdigest() for k, v in heads.items()}}))
