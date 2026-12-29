"""PC: create the unsigned PX4214 release from the pinned r2 plan. Never updates an active manifest or uses release keys."""
import argparse
import hashlib
import json
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(ROOT / 'apk_noo'))
from graphs import R2
import px4214
import split

PLAN_SIZE = 790006828
PLAN_SHA = '59ff64e15c9d6271268b50298b9a29e82d80146a9282e3153bd5efea2df6aafa'


def source(path):
  data = path.read_bytes().replace(b'\r\n', b'\n')
  if path.suffix == '.py':
    compile(data, str(path), 'exec')
  return data


def selector(dest, parts):
  # Keep the exact legacy package recipe. Patch a private copy of the pinned
  # selector, never a previously installed module or the PX421 build inputs.
  base = ROOT / 'px_link'
  old = source(base / 'nx4_px_link.py')
  if hashlib.sha256(old).hexdigest() != '85b8406933e90c3ea9612aa038f12ead5bc78529978221989b4b3ae56454e4d9':
    raise ValueError('Unexpected PX421 selector')
  with tempfile.TemporaryDirectory() as work:
    path = Path(work) / 'nx4_px_link.py'
    path.write_bytes(old)
    subprocess.run(['patch', '--quiet', '--batch', '--fuzz=0', str(path)], check=True, input=source(HERE / 'selector.patch'))
    body = path.read_bytes()
  modules = {name: source(ROOT / 'apk_noo' / name) for name in ('r2_reply.py', 'graphs.py', 'apk98-spec.json', 'replay.py')}
  modules.update((name, source(HERE / name)) for name in ('r2_host.py', 'r2_diag.py'))
  digests = {name: hashlib.sha256(data).hexdigest() for name, data in modules.items()}
  marker = b"if __name__ == '__main__':"
  if body.count(marker) != 1:
    raise ValueError('Invalid selector entry point')
  added = {px4214.PARALLAX + name: source(ROOT / 'px4214' / name) for name in px4214.ADDED}
  constants = (f'MODULE_HASHES = {digests!r}\nOVERLAY = {px4214.HASHES!r}\n'
               f'ADDED = {sorted(added)!r}\nPX_WEIGHTS = {px4214.WEIGHTS[1]!r}\n')
  profile = constants.encode() + source(HERE / 'profile.py.in') + b'\n' + source(HERE / 'fastboot.py.in')
  body = body.replace(marker, profile + b'\n\n' + marker)
  records = {px4214.HEADS + name: source(ROOT / 'px4214' / name) for name in px4214.RECORDS}
  if any(hashlib.sha256(data).hexdigest() != px4214.HASHES[name] for name, data in {**records, **added}.items()):
    raise ValueError('Unexpected PX4214 records')
  release = (f'PARTS = {parts!r}\nSPEC = {R2.spec!r}\nMODULES = {modules!r}\n'
             f'WEIGHTS_FILE = {px4214.WEIGHTS_FILE!r}\nWEIGHTS = {px4214.WEIGHTS!r}\nEDITS = {px4214.EDITS!r}\nRECORDS = {records!r}\n'
             f'ADDED = {added!r}\n').encode()
  installer = source(HERE / 'install.py.in').replace(b'# INSERT_RELEASE', release + source(HERE / 'split.py'))
  overrides = {'nx4_px_link.py': body, 'install.py': installer, 'prepare_engine.py': source(base / 'install.py'),
               'README.md': source(HERE / 'README.md')}
  runpy.run_path(str(ROOT / 'package_selector.py'))['build'](dest, overrides=overrides)


def build(plan, weights, out, serial):
  if serial != 10 or out.exists():
    raise ValueError('Use a new output folder and serial 10')
  tail = weights.read_bytes()
  if (len(tail), hashlib.sha256(tail).hexdigest()) != px4214.WEIGHTS:
    raise ValueError('Unexpected PX4214 weights')
  with tempfile.TemporaryDirectory(dir=out.parent, prefix='.r2-release-') as tmp:
    folder = Path(tmp)
    parts = split.split(plan, folder, PLAN_SIZE, PLAN_SHA, tail)
    selector(folder / 'grid8-timing.tar', parts)
    manifest = runpy.run_path(str(ROOT / 'comma_pull/sign_release.py'))['manifest'](folder, serial, split.VERSION)
    if json.loads(manifest)['files'][1:] != parts:
      raise ValueError('Parts changed during packaging')
    (folder / 'jetson-release.unsigned.json').write_bytes(manifest)
    folder.rename(out)


if __name__ == '__main__':
  parser = argparse.ArgumentParser(description=__doc__)
  parser.add_argument('plan', type=Path)
  parser.add_argument('weights', type=Path, help='parallax_v4.npz of V4.2.14')
  parser.add_argument('out', type=Path)
  parser.add_argument('--serial', type=int, required=True)
  args = parser.parse_args()
  build(args.plan, args.weights, args.out, args.serial)
