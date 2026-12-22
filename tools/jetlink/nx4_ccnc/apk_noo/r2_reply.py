"""Shared APK 100 r2 projection and digest-checked offline replay.

Use one R2Replies per verified recording and pass each request/output hash pair
from its trusted index. The graph runner owns the five recurrent queues. A new
recording or rejected pair requires RESET_QUEUES in both the runner and replay.
"""
import hashlib
import json
import sys
from functools import cache
from pathlib import Path
from typing import NamedTuple

import numpy as np
import replay
from graphs import R2, sha256

# Prepared NOO host 8259e3e08d88c8cd92d128e48feec5351acb3869, PX 4.2.0.
# Its independent camera policy consumes only the original 22,040 values.
HOST_MANIFEST = 'e5dfad6da4e1fba022519d6355a945ddb5b50b6f241807a18c67f6ad921be0be'
PREFIX, ACTION_END, REPLY = 2066, 2070, 2214


def _host(bundle):
  manifest = (bundle / 'nx4-manifest.json').read_bytes()
  if hashlib.sha256(manifest).hexdigest() != HOST_MANIFEST:
    raise ValueError('Unknown NOO host manifest')
  root = bundle / 'runtime'
  files = {str(p.relative_to(root)): 'link:' + str(p.readlink()) if p.is_symlink() else sha256(p)
           for p in root.rglob('*') if p.is_symlink() or not p.is_dir()}
  if files != json.loads(manifest)['files']:
    raise ValueError('Modified NOO host runtime')
  return _helpers(root)


@cache
def _helpers(root):
  if not sys.flags.isolated or not sys.dont_write_bytecode or any(
      k.partition('.')[0] in ('openpilot', 'jetlink') for k in sys.modules):
    raise RuntimeError('Use a fresh python -IB process for the pinned host')
  sys.path[:0] = [str(root / 'third_party/jetlink'), str(root)]
  from jetlink import noo_math
  from jetlink import parallax_wire as px
  from jetlink.spec import ModelSpec

  spec = ModelSpec.from_dict(json.loads((root / 'openpilot/selfdrive/modeld/jetlink/jetson_model.json').read_bytes()))
  return noo_math, strict_policy(px), spec


def strict_policy(px, *, split=True):
  # HostPolicy normally logs an exception and returns an empty tail. A discarded
  # frame must instead invalidate this entire replay, including during warmup.
  class StrictPolicy(px.HostPolicy):
    def _discard(self):
      raise ValueError('PX420 discarded frame')

  if px.V8 != split or (px.PREFIX, px.ACTION_END, px.REPLY) != (PREFIX, ACTION_END, REPLY):
    raise ValueError('Unexpected PX420 policy')
  return StrictPolicy


class _Curb:
  """Supply the already evaluated r2 head to noo_math.curb_adjust, never run a second network."""
  def __init__(self, delta):
    self.delta = delta

  def run(self, _, feed):
    return (self.delta[None, :],)


class Reply(NamedTuple):
  frame: int
  mode: int  # 0 means the host explicitly returned no forecast or display.
  values: bytes


def _validate(row, mode):
  if mode not in (0, 1, 2) or row.shape != (REPLY,) or row.dtype != '<f4' or not np.isfinite(row).all():
    raise ValueError('Invalid PX420 output')
  if mode == 0:
    if row[PREFIX:].any():
      raise ValueError('Stale PX420 prediction')
    return
  actual, accel, curve, stop = row[PREFIX:ACTION_END]
  if (actual != mode or not -3.5 <= accel <= 2 or not -.2 <= curve <= .2 or
      (mode == 1 and curve != 0) or stop not in (0, 1)):
    raise ValueError('Invalid PX420 forecast')
  scene = row[ACTION_END:]
  if (not np.all(scene[:4] < scene[1:5]) or (scene[25:45] < 0).any() or (scene[59:69] < 0).any() or
      any((p < 0).any() or (p > 1).any() for p in (scene[45:49], scene[69:72]))):
    raise ValueError('Invalid PX420 scene')


class Projection:
  """Exactly one PX420 history and one pair of correction accumulators per engine."""
  def __init__(self, math, policy):
    self._math, self._px = math, policy
    self._amplitude = np.zeros(1, np.float64)
    self.reset()

  def reset(self):
    self._last = self._turn = None
    self._ticks = 0
    self._amplitude.fill(0)
    self._steer = 0.
    self._px.reset()

  def _correct(self, q, raw):
    # ajouatom/openpilot 7bc5a4a2d NooV8::apply -> Corrections::apply_addons.
    # The graph already gates the lateral channels. Only the curb is right-only.
    delta = raw[22207:]
    minimum = delta.min()
    if minimum < -.24001 or delta.max() > 1e-6:
      raise ValueError('Invalid r2 curb head')
    nav = q.inputs['navigation'][0]
    right = nav[10] == 1
    active = (q.route, right) if q.route and (right or nav[15] == 1) and nav[46] <= 1 else None
    if self._turn != active:
      self._amplitude.fill(0)
      self._steer = 0.
    self._turn = active
    prefix = self._math.merge(raw[:PREFIX], raw[22040:22206])
    curb = _Curb(delta) if active and right and minimum < 0 else None
    prefix = self._math.curb_adjust(prefix, nav, curb, self._amplitude)
    self._steer = self._math.direct_adjust(prefix, q.speed, self._amplitude[0], float(raw[22206]), self._steer)
    return prefix

  def prepare(self, q):
    if q.reset:
      self.reset()
    elif self._last is None or q.frame != self._last[0] + 1 or not 35_000_000 <= q.eof - self._last[1] <= 65_000_000:
      raise ValueError('Discontinuous r2 history, RESET_QUEUES required')

    self._ticks += 1
    mode = int(q.motion[0]) if self._ticks >= 31 else 0
    prepared = self._px.prepare(q.motion, q.inputs['traffic_convention'])
    return mode, prepared

  def finish(self, q, raw, pending):
    mode, prepared = pending
    if prepared is None or prepared[0] != q.motion[0] or (prepared[1] is not None) != bool(mode):
      raise ValueError('Missing or unexpected PX420 prediction')
    pred = prepared[1]
    if mode and (pred.scene is None or (pred.source_frame, pred.source_timestamp_ns) != self._last):
      raise ValueError('Missing scene or stale PX420 source')
    # Parallax must see the unmodified camera outputs, even on a turn.
    row = self._px.reply_prepared(raw[:22040], prepared)
    if not np.array_equal(row[:PREFIX], raw[:PREFIX]):
      raise ValueError('PX420 modified camera prefix')
    row[:PREFIX] = self._correct(q, raw)
    _validate(row, mode)
    self._last = q.frame, q.eof
    return row


class R2Replies(Projection):
  def __init__(self, bundle: Path, source_spec: dict):
    R2.check(source_spec)
    math, policy, camera_spec = _host(bundle.resolve())
    super().__init__(math, policy(camera_spec))

  def step(self, body: bytes, raw: np.ndarray, *, body_sha256: str, raw_sha256: str) -> Reply:
    """Consume a single indexed pair. Mode 0 is a history sample, never a forecast."""
    try:
      if (not isinstance(body, bytes) or not isinstance(raw, np.ndarray) or raw.shape != (22240,) or
          raw.dtype != '<f4' or not raw.flags.c_contiguous or not np.isfinite(raw).all()):
        raise ValueError('Invalid r2 input or raw row')
      if hashlib.sha256(body).hexdigest() != body_sha256 or hashlib.sha256(raw).hexdigest() != raw_sha256:
        raise ValueError('Mismatched request or output digest')
      q = replay.decode(body)
      if not q.eof or replay.HEADER.unpack_from(body)[1] & replay.WANT_STATE:
        raise ValueError('Expected a camera frame without telemetry')
      pending = self.prepare(q)
      row = self.finish(q, raw, pending)
      return Reply(q.frame, pending[0], row.tobytes())
    except Exception:
      self.reset()
      raise
