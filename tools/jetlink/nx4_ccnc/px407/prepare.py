"""Build a local, unsigned NX4 variant from the pinned, signed Parallax release. No device I/O."""
import argparse
import base64
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PublicKey
import hashlib
import json
import shutil
import subprocess
import sys
import tarfile
from pathlib import Path
from tempfile import TemporaryDirectory

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[3]
sys.path.insert(0, str(ROOT / 'tools/tuna_parallax'))
from verify import DATA, SPEC_SHA, PUBLIC_KEY, canonical, verify_asset

SOURCES = {'parallax': '4118bbfde0cc1e13729d9d25672e9e75acd39d21', 'noo': '70aafcf42002c02c6d75364876b08ebaa63cc92a'}


SERVER = 'third_party/jetlink/jetlink/server'
GRAPH = 'openpilot/selfdrive/modeld/jetlink/jetson_model.json'
AUX = HERE.parent / 'ccnc_lane_aux.py'
LANE = ROOT / 'openpilot/selfdrive/carrot/xiaoge/assets/lane_strip_v4.onnx'
PINS = {AUX: 'acbe9f5c8be75e498c12afae793e59455f0f76dad92e58d962de65b88beb08b0',
        LANE: '4a41cd4dcb8b4778264508c6924661cd449017243a5ee456a0d0232e91d840fb'}


def digest(path):
  return hashlib.sha256(path.read_bytes()).hexdigest()


def inventory(tree):
  files = {}
  for path in tree.rglob('*'):
    name = path.relative_to(tree).as_posix()
    if path.is_symlink():
      files[name] = 'link:' + str(path.readlink())
    elif path.is_file():
      files[name] = digest(path)
    elif not path.is_dir():
      raise ValueError(f'Unexpected entry: {name}')
  return files


def extend(tree):
  # Both additions are pinned to the existing NX4 deployment sources.
  memory = (HERE.parent / 'memory.patch').read_bytes().replace(b'\r\n', b'\n')
  sensors = (HERE.parents[1] / 'host_sensors.py').read_bytes().replace(b'\r\n', b'\n')
  if (hashlib.sha256(memory).hexdigest() != 'f33ce60af55530dce2a453409ca09b7fcd381b4dbd463605b4795cca1777bfe2'
      or hashlib.sha256(sensors).hexdigest() != 'aed7d735e767607a202c9e714295e54fe64db63d660c1f51a2a586adffd9a790'):
    raise ValueError('Unexpected NX4 memory or sensor source')
  memory = memory.replace(b'n16-wip-abbe9fa5/jetlink/', b'third_party/jetlink/jetlink/')
  # v4.0.7 closes the NOO side engines before the shared engine.
  memory = memory.replace(b'@@ -508,6 +524,8 @@\n     if loaded is not None:',
                          b'@@ -515,8 +531,10 @@\n     if loaded is not None:\n       if px.V8 and loaded.policy is not None:\n         loaded.policy.close()')
  subprocess.run(['git', 'apply', '--whitespace=error', '-p1', '-'], input=memory, cwd=tree, check=True)
  with (tree / SERVER / 'host_sensors.py').open('xb') as f:
    f.write(sensors)
  main = tree / SERVER / 'main.py'
  anchor = '        session.serve_forever()'
  hook = '        from jetlink.server.host_sensors import attach_sensors\n        attach_sensors(session.telemetry, transport)\n'
  text = main.read_text()
  if text.count(anchor) != 1:
    raise ValueError('Unexpected session loop')
  main.write_text(text.replace(anchor, hook + anchor))


def build(profile, bundle, model, output):
  source = SOURCES[profile]
  variant = 'nx4-ccnc-' + profile + '-4.0.7-grid8'
  if output.exists() or output.is_symlink():
    raise FileExistsError(output)
  release = json.loads((HERE / (profile + '-release.json')).read_bytes())
  spec = json.loads((DATA / 'parallax.json').read_bytes())
  payload = {k: v for k, v in release.items() if k != 'signature'}
  Ed25519PublicKey.from_public_bytes(PUBLIC_KEY).verify(base64.b64decode(release['signature'], validate=True), canonical(payload))
  if (release['source_commit'] != source or release['format'] != 1 or release['storage_format'] != 1
      or release['runtime'] != {'arch': 'aarch64', 'l4t': '36.4.7', 'tensorrt': '10.3.0'}
      or hashlib.sha256(canonical(spec)).hexdigest() != SPEC_SHA
      or (spec['sha256'], spec['nbytes']) != (release['model']['sha256'], release['model']['size'])):
    raise ValueError('Incompatible release')
  verify_asset(bundle, release['bundle'])
  verify_asset(model, release['model'])
  for src, expected in PINS.items():
    if src.is_symlink() or digest(src) != expected:
      raise ValueError(f'Unexpected NX4 input: {src}')
  output.parent.mkdir(parents=True, exist_ok=True)
  with TemporaryDirectory(dir=output.parent) as work:
    result = Path(work) / 'result'
    tree = result / 'runtime'
    tree.mkdir(parents=True)
    snapshot = Path(work) / 'upstream.tar.gz'
    shutil.copyfile(bundle, snapshot)
    verify_asset(snapshot, release['bundle'])
    with tarfile.open(snapshot, 'r:gz') as archive:
      archive.extractall(tree, filter='data')
    if (tree / 'SOURCE_COMMIT').read_text().strip() != source or json.loads((tree / GRAPH).read_bytes()) != spec:
      raise ValueError('Runtime source or model contract mismatch')
    for name in ('turn.plan', 'curb.plan'):
      if (tree / SERVER).parent.joinpath(name).is_file() != (profile == 'noo'):
        raise ValueError('Unexpected NOO engine set')
    before = inventory(tree)
    patch = HERE / 'session.patch'
    subprocess.run(['git', 'apply', '--whitespace=error', '-p1', str(patch)], check=True, cwd=tree)
    for src in PINS:
      dest = tree / SERVER / src.name
      with dest.open('xb') as f:
        f.write(src.read_bytes())
      if digest(dest) != PINS[src]:
        raise ValueError(f'Changed input: {src}')
    extend(tree)
    identity = {'variant': variant, 'signed_variant': False, 'source': source,
                'patch_sha256': digest(patch), 'ccnc': PINS[AUX], 'model': spec['sha256']}
    with (tree / 'NX4_VARIANT.json').open('x') as marker:
      json.dump(identity, marker, sort_keys=True)
    after = inventory(tree)
    changes = sorted(k for k in before.keys() | after.keys() if before.get(k) != after.get(k))
    allowed = {'tools/jetlink/server.py', SERVER + '/session.py', SERVER + '/main.py', SERVER + '/backends/trt/engine.py'}
    added = {SERVER + '/' + p.name for p in PINS} | {SERVER + '/host_sensors.py', 'NX4_VARIANT.json'}
    if set(changes) != added | allowed or after.keys() - before.keys() != added or before.keys() - after.keys():
      raise ValueError(f'Unexpected patch scope: {changes}')
    for name in changes:
      if name.endswith('.py'):
        compile((tree/name).read_bytes(), name, 'exec')
    manifest = {'variant': variant, 'signed_variant': False,
                'upstream': release, 'patch_sha256': digest(patch), 'files': after,
                'changes': {k: {'before': before.get(k), 'after': after[k]} for k in changes}}
    (result/'nx4-manifest.json').write_text(json.dumps(manifest, sort_keys=True, indent=2) + '\n')
    if output.exists() or output.is_symlink():
      raise FileExistsError(output)
    result.rename(output)
    print('Verified upstream and local changes:', ', '.join(changes))


if __name__ == '__main__':
  parser = argparse.ArgumentParser(description=__doc__)
  parser.add_argument("profile", choices=SOURCES)
  for arg in ('bundle', 'model', 'output'):
    parser.add_argument(arg, type=Path)
  args = parser.parse_args()
  build(args.profile, args.bundle, args.model, args.output)
