"""python -IB test_r2_reply.py /path/to/split/out/noo /path/to/2026-12-21_jetlink-apk100"""
import argparse
import hashlib
import io
import json
import os
import struct
import subprocess
import sys
import tempfile
import zipfile
from pathlib import Path
from unittest.mock import patch  # noqa: TID251 - standalone replay without a test runner

# The reference PX420 tails were recorded with single-threaded OpenBLAS.
# Parallel reductions can change individual float32 bits. Set this before
# loading NumPy, and only for the isolated replay process.
if __name__ == '__main__':
  os.environ['OPENBLAS_NUM_THREADS'] = '1'

import numpy as np

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import replay
from graphs import APK98, R2
from r2_reply import ACTION_END, PREFIX, REPLY, R2Replies, _validate

# SHA-256 over 172 consecutive corrected LE prefixes from unmodified
# 7bc5a4a2d8d39c47981d90eb43e251217b123594 NooV8::apply (upstream-7bc/independent.rs).
CORRECTED = {
  'cpu': '5c8f971eaca50f41f44fcbd2328e3b523a74e4882d0a11cb7b3d9a67a08016e8',
  'orin': 'fb3de6c03b8e509745774faf58be3e02c41fd7d951c16c1a156dbe6b4320a88d',
}
# Same inputs, separate unmodified PX420 HostPolicy.reply calls on raw[:22040].
# All 148 output fields, including the host's explicit history-only responses.
PX420 = {
  'cpu': '1312f8c5f53c39428718a435663a8b07ad55986f691b146953564df57b8034d7',
  'orin': '47197bd4dce8af544c8e6be8f4ff5ba3e16ab988a83370e5c56edc0d23e603fc',
}
# The same calls on the unmodified upstream PX V4.2.12 tree e24ba687d481a77d5290d337ea13a858da650c23.
PX4212 = {
  'cpu': '1c9c5b6095373ab025b3e9ba36b37ced9e8a7a366d8789f9a2b6405bdd77648f',
  'orin': '70553276d0510ab4edac4fb6eaf716efda42d544858b95001565a2e46bb4cb24',
}


def digest(data):
  return hashlib.sha256(data).hexdigest()


def pinned(path, expected):
  data = path.read_bytes()
  if digest(data) != expected:
    raise ValueError(f'Changed fixture: {path.name}')
  return data


def saved(root):
  cpu = root / 'r2-cpu-parity-local'
  parked = root / 'r2-orin-parked'
  short = pinned(cpu / 'r2-grid8.npz', 'c08bb705ce0aaaeaaa9c14e90df5458e32be0c83ce77c3312d5c26705e92a9f2')
  long = pinned(cpu / 'continuity.npz', '87df3d43534e8811f3921d3012ff64736ac515b0b24afc0f36b2627b46e0e394')
  with np.load(io.BytesIO(short), allow_pickle=False) as a, np.load(io.BytesIO(long), allow_pickle=False) as b:
    rows = np.concatenate((a['rows'], b['rows']))
  yield 'cpu', rows, pinned(cpu / 'px-cpu.json', 'b69afda484d015e500e5d6cadbb5384e3dbdf57094bf1e9b66454a9a2a68d834')
  meta = json.loads(pinned(parked / 'r2-steering.json', '51951db5f8f5c2efcc5925526f9556e4e7b51cd884d0adb60ebe67d115374fa3'))
  assert meta['source_sha256'] == R2.spec['sha256'] and meta['spec_sha256'] == R2.spec_sha
  with np.load(io.BytesIO(pinned(parked / 'r2-steering.npz', meta['raw_sha256'])), allow_pickle=False) as z:
    rows = z['device']
    np.testing.assert_array_equal(rows, z['host'])
  yield 'orin', rows, pinned(cpu / 'px-trt.json', 'ffb1300d7179afec55f200d43f38dbcf89e512c1244c485a728adaf267889722')


def check_stream(session, archive, side, rows, reference, native, expected=PX420):
  assert rows.shape == (172, 22240) and not rows[:, 22207:].any()
  prefixes, tails = hashlib.sha256(), hashlib.sha256()
  samples = []
  records = json.loads(archive.read('manifest.json'))['frames']
  predicted = 0
  with archive.open('requests.bin') as src, tempfile.TemporaryFile() as stream:
    for rec, raw, px in zip(records, rows, json.loads(reference)['frames'], strict=True):
      packet = src.read(rec['packet_bytes'])
      assert digest(packet) == rec['packet_sha256']
      length, = struct.unpack_from('<I', packet, 16)
      body = packet[32:32+length]
      reply = session.step(body, raw, body_sha256=rec['body_sha256'], raw_sha256=rec[f'saved_{side}_f32_sha256'])
      assert digest(raw) == rec[f'saved_{side}_f32_sha256']
      assert reply.frame == rec['frame'] == px['frame'] and reply.mode == px['px_mode']
      row = np.frombuffer(reply.values, '<f4')
      assert row.shape == (REPLY,) and np.isfinite(row).all()
      prefixes.update(row[:PREFIX])
      tails.update(row[PREFIX:])
      assert row[2062] == raw[22205]
      np.testing.assert_array_equal(row[2063:PREFIX], raw[2063:PREFIX])
      if reply.mode:
        predicted += 1
        assert expected is not PX420 or row[PREFIX+2] == px['px_forecast_per_m']
        if predicted == 1:
          check_invalid_predictions(row)
      else:
        assert not row[PREFIX:].any()
      if rec['index'] < 6 or 20 <= rec['index'] <= 53:
        samples.append((body, raw))
      stream.write(body[:8])
      stream.write(body[8 + replay.CAMERA_BYTES:])
      stream.write(reply.values)
    assert not src.read(1) and predicted == 114
    assert prefixes.hexdigest() == CORRECTED[side] and tails.hexdigest() == expected[side]
    stream.seek(0)
    subprocess.run([native, R2.profile, R2.spec['sha256'], R2.spec_sha], stdin=stream, check=True)
  print(f'{side}: 172 exact upstream prefixes, 114 native forecasts + scenes, 58 history-only, 0 nonzero curb rows')
  return samples


def check_invalid_predictions(row):
  for offset, value in [(0, 1), (1, -3.6), (2, .3), (3, .5), (5, row[ACTION_END]), (29, -1), (49, 1.1),
                        (63, -1), (73, -.01), (147, np.inf)]:
    bad = row.copy()
    bad[PREFIX+offset] = value
    with np.testing.assert_raises(ValueError):
      _validate(bad, 2)
  with np.testing.assert_raises(ValueError):
    _validate(row, 0)


def synthetic(session, body, raw):
  # Only synthetic probes supply new digest pairs. The two reference streams
  # above require the hashes from the independently pinned per-frame index.
  return session.step(body, raw, body_sha256=digest(body), raw_sha256=digest(raw))


def check_rejections(session, samples):
  (start, raw), (second, r2), (third, _) = samples[:3]
  session.reset()
  with np.testing.assert_raises(ValueError):
    synthetic(session, second, r2)
  late = bytearray(second)
  struct.pack_into('<4f', late, 8 + replay.CAMERA_BYTES + 4 * (replay.BASE + 6), 0, 0, 1, 1)
  for invalid in [third, bytes(late), second[:-1], second[:4] + struct.pack('<I', replay.WANT_STATE) + second[8:]]:
    synthetic(session, start, raw)
    with np.testing.assert_raises(ValueError):
      synthetic(session, invalid, r2)
    with np.testing.assert_raises(ValueError):
      synthetic(session, second, r2)
  for bad in (raw[:-1], raw[None], raw.astype('>f4'), raw.astype('<f8')):
    with np.testing.assert_raises(ValueError):
      synthetic(session, start, bad)
  for i, value in [(18451, np.nan), (22206, np.inf), (-1, -.25), (-1, .01)]:
    bad = raw.copy()
    bad[i] = value
    with np.testing.assert_raises(ValueError):
      synthetic(session, start, bad)
  for a, b in [(second, raw), (start, r2)]:
    with np.testing.assert_raises(ValueError):
      session.step(start, raw, body_sha256=digest(a), raw_sha256=digest(b))
  with (patch.object(session._px.runner, 'finish', side_effect=ValueError('invalid history')),
        np.testing.assert_raises(ValueError)):
    synthetic(session, start, raw)
  with np.testing.assert_raises(ValueError):
    synthetic(session, second, r2)


def check_mode_changes(session, continuous):
  for body, raw in continuous[:31]:
    reply = synthetic(session, body, raw)
  assert reply.mode == 2
  for mode, (body, raw) in enumerate(continuous[31:33]):
    altered = bytearray(body)
    struct.pack_into('<f', altered, 8 + replay.CAMERA_BYTES + 4 * replay.BASE, mode)
    reply = synthetic(session, bytes(altered), raw)
    row = np.frombuffer(reply.values, '<f4')
    assert reply.mode == mode and row[PREFIX+2] == 0
    assert bool(row[ACTION_END:].any()) == bool(mode)
  with (patch.object(session._px, 'prepare', return_value=(2, None)),
        np.testing.assert_raises_regex(ValueError, 'Missing or unexpected')):
    synthetic(session, *continuous[33])
  with np.testing.assert_raises_regex(ValueError, 'RESET_QUEUES'):
    synthetic(session, *continuous[33])


def check_synthetic_curb(session, samples):
  def perturb(original):
    raw = original.copy()
    raw[22205:22207] = 1., .25
    raw[22207:] = np.linspace(0, -.2, 33, dtype=np.float32)
    return raw

  # Perturb the saved Orin heads only. 7bc5a4a2d apply_addons with this ramp
  # gives widths 0.025, 0.05, 0, 0 and lateral actions 0.98, 0.96, 1, 1.
  synthetic(session, *samples[0])
  for (body, original), width, action in zip(samples[1:5], (.025, .05, 0, 0), (.98, .96, 1., 1.), strict=True):
    raw = perturb(original)
    row = np.frombuffer(synthetic(session, body, raw).values, '<f4')
    assert row[2062] == np.float32(action)
    np.testing.assert_allclose(row[1398], raw[22072] - width, atol=1e-7, rtol=0)
    np.testing.assert_array_equal(row[2063:PREFIX], raw[2063:PREFIX])
    assert (row[1408] != raw[22171]) == bool(width)
    assert (row[1411] != raw[22204]) == bool(width)

  # A right-to-right reroute must clear both accumulators even if the
  # route IDs differ only below the precision of a float64.
  synthetic(session, *samples[0])
  first, following = samples[1][0], bytearray(samples[2][0])
  struct.pack_into('<f', following, 8 + replay.CAMERA_BYTES + 4 * (replay.ROUTE + 3), 0xdef1)
  for body, original in ((first, samples[1][1]), (bytes(following), samples[2][1])):
    row = np.frombuffer(synthetic(session, body, perturb(original)).values, '<f4')
    assert row[2062] == np.float32(.98)
  print('Synthetic only: curb ramp, 64-bit reroute, mode changes and rejected predictions/history')


def main():
  if not __debug__:
    raise RuntimeError('Run the tests without -O')
  parser = argparse.ArgumentParser(description=__doc__)
  parser.add_argument('bundle', type=Path)
  parser.add_argument('evidence', type=Path)
  args = parser.parse_args()
  with np.testing.assert_raises(ValueError):
    R2Replies(args.bundle, APK98.spec)
  path = args.evidence / 'r2-usb-offline-gpt-1222/requests-v2-172.zip'
  data = pinned(path, '9ef1ea66c94eaeafba31f8af04ab434ec694b0011eae0d47e0f36fa076cae79d')
  with zipfile.ZipFile(io.BytesIO(data)) as archive, tempfile.TemporaryDirectory() as tmp:
    (Path(tmp) / 'nx4-manifest.json').write_bytes(b'{}')
    with np.testing.assert_raises_regex(ValueError, 'host manifest'):
      R2Replies(Path(tmp), R2.spec)
    native = Path(tmp) / 'check_reply'
    subprocess.run(['rustc', '--edition=2021', HERE / 'r2_reply_fixture.rs', '-o', native], check=True)
    for side, rows, reference in saved(args.evidence):
      session = R2Replies(args.bundle, R2.spec)
      samples = check_stream(session, archive, side, rows, reference, native)
    check_rejections(session, samples)
    check_mode_changes(session, samples[6:])
    check_synthetic_curb(session, samples)


if __name__ == '__main__':
  main()
