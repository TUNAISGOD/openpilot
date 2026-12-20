"""Prepare an offline USB sensor overlay without replacing the NX4 CCNC server."""
import argparse
import hashlib
import json
from pathlib import Path
from tempfile import TemporaryDirectory

RUNTIME = 'n16-wip-abbe9fa5/jetlink/server'
MAIN = f'{RUNTIME}/main.py'
MODULE = f'{RUNTIME}/host_sensors.py'
PINNED = {
  'tools/jetlink/server.py': '66b592164ad898588e3ac69c653eda2af19523748750a129249ed723e1e4cda5',
  'tools/jetlink/ccnc_lane_aux.py': 'acbe9f5c8be75e498c12afae793e59455f0f76dad92e58d962de65b88beb08b0',
  MAIN: 'db09427220eae1eb5346ea4ebb9b5dc286dea491dd34e3baac7ac3e2f31f5813',
}


def stage(root, output):
  root = root.resolve(strict=True)
  if output.is_symlink() or output.exists() or root in output.resolve().parents:
    raise ValueError('choose a new output directory outside the input tree')
  output = output.resolve()
  originals = {}
  for name, expected in PINNED.items():
    path = root / name
    if path.resolve(strict=True) != path or not path.is_file():
      raise ValueError(f'expected regular NX4 source: {name}')
    data = path.read_bytes()
    if hashlib.sha256(data).hexdigest() != expected:
      raise ValueError(f'NX4 source mismatch: {name}')
    originals[name] = data
  if (root / MODULE).exists() or (root / MODULE).is_symlink():
    raise ValueError('sensor module already present')

  # Hook the constructed CarrotSession inside its cleanup scope. Keeping the
  # entrypoint and session.py intact preserves the CCNC, T6w5 and timing pins.
  anchor = b'        session.serve_forever()\n'
  if originals[MAIN].count(anchor) != 1:
    raise ValueError('unexpected NX4 session loop')
  hook = b'        from jetlink.server.host_sensors import attach_sensors\n        attach_sensors(session.telemetry, transport)\n'
  files = {
    MAIN: originals[MAIN].replace(anchor, hook + anchor),
    MODULE: (Path(__file__).resolve().parents[1] / 'host_sensors.py').read_bytes().replace(b'\r\n', b'\n'),
  }
  manifest = {'originals': PINNED, 'files': {name: hashlib.sha256(data).hexdigest() for name, data in files.items()}}
  output.parent.mkdir(parents=True, exist_ok=True)
  with TemporaryDirectory(dir=output.parent) as tmp:
    overlay = Path(tmp) / 'overlay'
    for name, data in files.items():
      compile(data, name, 'exec')
      dest = overlay / name
      dest.parent.mkdir(parents=True, exist_ok=True)
      dest.write_bytes(data)
    (overlay / 'sensors-manifest.json').write_bytes((json.dumps(manifest, indent=2) + '\n').encode())
    overlay.rename(output)
  return manifest


if __name__ == '__main__':
  parser = argparse.ArgumentParser(description=__doc__)
  parser.add_argument('root', type=Path)
  parser.add_argument('output', type=Path)
  args = parser.parse_args()
  print(json.dumps(stage(args.root, args.output), indent=2))
