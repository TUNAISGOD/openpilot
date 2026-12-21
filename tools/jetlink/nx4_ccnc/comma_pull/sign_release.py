"""Sign the next NX4 install set offline. Never distribute the private key."""
import argparse
import hashlib
import json
import re
import subprocess
from pathlib import Path


def manifest(folder, serial, version):
  if not (2 <= serial <= 2147483647 and re.fullmatch('[0-9]{3,6}', version)):
    raise ValueError('invalid serial or PX version')
  files = []
  for name, limit in [('grid8-timing.tar', 2), (f'nx4-parallax-px{version}.tar.gz', 512), (f'nx4-noo-px{version}.tar.gz', 512)]:
    p = folder / name
    size = p.stat().st_size
    if not p.is_file() or p.is_symlink() or not 0 < size <= limit << 20:
      raise ValueError(name)
    with p.open('rb') as f:
      digest = hashlib.file_digest(f, 'sha256').hexdigest()
    files.append(dict(name=name, size=size, sha256=digest))
  return json.dumps(dict(target='nx4-jetson-grid8-v2', serial=serial, files=files), separators=(',', ':')).encode('ascii')


def main():
  parser = argparse.ArgumentParser()
  parser.add_argument('folder', type=Path)
  parser.add_argument('serial', type=int)
  parser.add_argument('version', help='e.g. 420')
  parser.add_argument('key', type=Path)
  parser.add_argument('output', type=Path)
  args = parser.parse_args()
  data = manifest(args.folder, args.serial, args.version)
  args.output.mkdir(mode=0o700)
  path = args.output / 'jetson-release.json'
  path.write_bytes(data)
  sig = subprocess.check_output(['openssl', 'pkeyutl', '-sign', '-rawin', '-inkey', args.key, '-in', path])
  if len(sig) != 64:
    raise ValueError('Ed25519 key required')
  path.with_suffix('.json.sig').write_text(sig.hex() + '\n', encoding='ascii')
  print('Release asset tag:', f'nx4-jetson-{args.serial}')


if __name__ == '__main__':
  main()
