"""Run the signed Jetson side-history and packet boundary cases offline (Python -I, NumPy)."""
import argparse
import hashlib
import io
from pathlib import Path
import sys
import tarfile
import tempfile

import numpy as np

# The a44c8c6b manifest's exact bytes are verified separately with verify.py.
SHA = '39fb52da1e47b441919cce00e995f1651d284da26d77e36f270f816e2277bd65'
POLICY = 'openpilot/selfdrive/modeld/parallax/'
MODULES = ['__init__.py', 'audio.py', 'context/__init__.py', 'context/bank.py', 'context/runtime.py', 'context/stats.npz',
           'heads/__init__.py', 'heads/edge.py', 'heads/head.py', 'heads/geometry.py']
WIRE = 'third_party/jetlink/jetlink/'


def check(bundle, root):
  if not sys.flags.isolated or not __debug__:
    raise RuntimeError('Run this check with python -I and without -O')
  if bundle.stat().st_size != 70073435:
    raise ValueError('Wrong runtime size')
  data = bundle.read_bytes()
  if hashlib.sha256(data).hexdigest() != SHA:
    raise ValueError('Wrong runtime SHA-256')
  with tarfile.open(fileobj=io.BytesIO(data), mode='r:gz') as archive:
    # Only copy this closed list of regular files. Never install or start host services.
    for name in [POLICY + item for item in MODULES] + [WIRE + item for item in ('__init__.py', 'parallax_wire.py', 'output_projection.py')]:
      member = archive.getmember(name)
      if not member.isfile():
        raise ValueError(name)
      path = root / name
      path.parent.mkdir(parents=True, exist_ok=True)
      path.write_bytes(archive.extractfile(member).read())
  sys.path[:0] = [str(root), str(root / 'third_party/jetlink')]
  from openpilot.selfdrive.modeld.parallax.context.runtime import Context, SIDE_PAST, SIDE_REUSE
  from jetlink import parallax_wire as wire

  assert SIDE_REUSE == 4 and SIDE_PAST == 10
  ctx = Context()
  early, recent, future = object(), object(), object()
  ctx.side_tokens.update({10: early, 12: recent, 19: future})
  assert ctx.slot_tokens(9) is None
  assert ctx.slot_tokens(11) is early
  assert all(ctx.slot_tokens(frame) is recent for frame in range(12, 17))
  assert ctx.slot_tokens(17) is None
  ctx.reset()
  assert ctx.slot_tokens(12) is None
  print('Side tokens: current and 1..4 prior frames accepted, 5 prior and future rejected, reset clears history')

  assert (wire.CAPABILITY, wire.MOTION, wire.REPLY) == ('carrot_parallax_v3104', 8475, 2070)
  strips = np.arange(12800, dtype=np.uint8).reshape(2, 80, 80)
  sample = wire.motion(2, 10., .0, True, False, 0x11223344, 0x5566778899aabbcc)
  wire.add_sensors(sample, strips, None)
  assert sample[:11].tolist() == [2, 10, 0, 1, 0x1122, 0x3344, 0x5566, 0x7788, 0x99aa, 0xbbcc, 1]
  np.testing.assert_array_equal(sample[11:6411], strips.reshape(-1, 2) @ np.array([1, 256], dtype=np.uint16))
  assert not sample[6411:].any()
  decoded, audio = wire.sensors(sample)
  sample.fill(0)
  np.testing.assert_array_equal(decoded, strips)
  assert audio is None
  print('Jetlink v2: two 80x80 strips round-tripped, no audio, 8,475 motion values, 2,070 reply values')


if __name__ == '__main__':
  parser = argparse.ArgumentParser(description=__doc__)
  parser.add_argument('bundle', type=Path)
  with tempfile.TemporaryDirectory() as directory:
    check(parser.parse_args().bundle, Path(directory))
