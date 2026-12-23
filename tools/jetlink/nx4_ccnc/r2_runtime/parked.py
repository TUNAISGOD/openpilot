"""Prepare private P-gear test inputs and check a locally retrieved r2 plan. No networking or device writes."""
import argparse
import hashlib
import io
import json
import os
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import zipfile

HERE = Path(__file__).resolve().parent
sys.path[:0] = [str(HERE), str(HERE.parent / 'apk_noo')]
os.environ.update(OPENBLAS_NUM_THREADS='1', OMP_NUM_THREADS='1')
import build
import split


def fixture(bundle, evidence, out):
  from test_r2_reply import R2Replies, R2, CORRECTED, PX420, digest, pinned, saved
  archive = pinned(evidence / 'r2-usb-offline-gpt-1222/requests-v2-172.zip',
                   '9ef1ea66c94eaeafba31f8af04ab434ec694b0011eae0d47e0f36fa076cae79d')
  session = R2Replies(bundle, R2.spec)
  rows = next(rows for side, rows, _ in saved(evidence) if side == 'orin')
  prefix, tail, full = hashlib.sha256(), hashlib.sha256(), hashlib.sha256()
  with tempfile.TemporaryDirectory(dir=out.parent) as tmp:
    staged = Path(tmp) / 'parked.bin'
    with zipfile.ZipFile(io.BytesIO(archive)) as data, data.open('requests.bin') as src, staged.open('xb') as dest:
      records = json.loads(data.read('manifest.json'))['frames']
      if len(records) != 172:
        raise ValueError('Frame count')
      for rec, raw in zip(records, rows, strict=True):
        packet = src.read(rec['packet_bytes'])
        if digest(packet) != rec['packet_sha256']:
          raise ValueError('Changed wire fixture')
        body = packet[32:32+struct.unpack_from('<I', packet, 16)[0]]
        reply = session.step(body, raw, body_sha256=rec['body_sha256'], raw_sha256=rec['saved_orin_f32_sha256'])
        prefix.update(reply.values[:2066 * 4])
        tail.update(reply.values[2066 * 4:])
        for part in (struct.pack('<I', len(body)), body, reply.values):
          full.update(part)
          dest.write(part)
      if src.read(1) or prefix.hexdigest() != CORRECTED['orin'] or tail.hexdigest() != PX420['orin']:
        raise ValueError('Orin/PX420 reference mismatch')
    if out.exists():
      raise FileExistsError(out)
    staged.rename(out)
    print('172 reference requests and 2214-float Orin replies', full.hexdigest())


def retrieve(weights, out, serial, ssh):
  # Deliberately separate from offline preparation. Only read the previously
  # identified regular file, always using the staged P/standstill monitor.
  comma = [ssh, '-oBatchMode=yes', '-oConnectTimeout=5', 'comma4-ts', '/data/tmp/nx4-r2/r2_parked', '--check-park']
  path = '/run/carrot-data/apk100-r2-bench.GWbRFlB5/r2.orin.plan'
  remote = [ssh, '-oBatchMode=yes', '-oConnectTimeout=5', 'jetson-ts',
            f'test -f {path} && test ! -L {path} && test "$(stat -c %s {path})" = {build.PLAN_SIZE} && cat {path}']
  if out.exists():
    raise FileExistsError(out)
  with tempfile.TemporaryDirectory(dir=out.parent) as stage:
    plan = Path(stage) / 'r2.plan'
    subprocess.run(comma, check=True, timeout=15, stdin=subprocess.DEVNULL)
    with plan.open('xb') as dest:
      subprocess.run(remote, check=True, timeout=600, stdin=subprocess.DEVNULL, stdout=dest)
    subprocess.run(comma, check=True, timeout=15, stdin=subprocess.DEVNULL)
    package(plan, weights, out, serial)


def package(plan, weights, out, serial):
  if out.exists():
    raise FileExistsError(out)
  with tempfile.TemporaryDirectory(dir=out.parent) as work:
    staged = Path(work) / 'release'
    build.build(plan, weights, staged, serial)
    manifest = json.loads((staged / 'jetson-release.unsigned.json').read_bytes())
    restored = Path(work) / 'verified.plan'
    split.assemble(staged, manifest['files'][1:], restored, build.PLAN_SIZE, build.PLAN_SHA, build.px4211.WEIGHTS)
    with restored.open('rb') as file:
      if hashlib.file_digest(file, 'sha256').hexdigest() != build.PLAN_SHA:
        raise ValueError('Reassembled file readback failed')
    staged.rename(out)
    print('Verified unsigned package only', build.PLAN_SHA)


if __name__ == '__main__':
  parser = argparse.ArgumentParser(description=__doc__)
  subs = parser.add_subparsers(dest='action', required=True)
  for name, paths in [('fixture', ('bundle', 'evidence', 'out')), ('package', ('plan', 'weights', 'out'))]:
    sub = subs.add_parser(name)
    for field in paths:
      sub.add_argument(field, type=Path)
    if name == 'package':
      sub.add_argument('--serial', type=int, required=True)
  remote = subs.add_parser('retrieve-parked', help='Only after explicit device approval and staging r2_parked')
  remote.add_argument('weights', type=Path)
  remote.add_argument('out', type=Path)
  remote.add_argument('--serial', type=int, required=True)
  remote.add_argument('--ssh', choices=('ssh', 'ssh.exe'), default='ssh')
  args = parser.parse_args()
  if args.action == 'fixture':
    fixture(args.bundle, args.evidence, args.out)
  elif args.action == 'retrieve-parked':
    retrieve(args.weights, args.out, args.serial, args.ssh)
  else:
    package(args.plan, args.weights, args.out, args.serial)
