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
  # The fixed-size v2 envelope uses these suffixes for two opaque, ordered
  # halves of the pinned r2 plan. The second also ends with the PX weights
  # listed here. Other suffixes still hold archives.
  previous, tail_size, weights = {
    '42102': (2, 0, None),
    '42902': (3, 3276662, 'c32f37ca468e6000f88f5de090e825fc431071407c3c1decb00b705806f7b9b8'),
    '421102': (4, 3276662, '131ceca47292fd5089f25c9152b16e0a2f48c8cbd3cde3bba034a31b74c2bde5'),
    '421202': (5, 3276662, '87cc950f9617258caadd604877825bb8a884b82c183e5b4cdcc4d4ec0a6cfca5'),
    '421402': (6, 4656038, '9d7d0728e778b81c0b0a1ace2e61c86081c672a3d770d14cda9a0bacfca98fe6'),
  }.get(version, (1, 0, None))
  whole = hashlib.sha256() if previous > 1 else None
  files = []
  for name, limit in [('grid8-timing.tar', 2), (f'nx4-parallax-px{version}.tar.gz', 512), (f'nx4-noo-px{version}.tar.gz', 512)]:
    p = folder / name
    size = p.stat().st_size
    if not p.is_file() or p.is_symlink() or not 0 < size <= limit << 20:
      raise ValueError(name)
    with p.open('rb') as f:
      if whole is not None and files:
        extra = tail_size if len(files) == 2 else 0
        if serial <= previous or size != 395003414 + extra:
          raise ValueError('Wrong r2 part size or release serial')
        part = hashlib.sha256()
        todo = 395003414
        while todo and (block := f.read(min(1 << 20, todo))):
          part.update(block)
          whole.update(block)
          todo -= len(block)
        tail = f.read()
        part.update(tail)
        if extra and hashlib.sha256(tail).hexdigest() != weights:
          raise ValueError('Unexpected PX weights')
        digest = part.hexdigest()
      else:
        digest = hashlib.file_digest(f, 'sha256').hexdigest()
    files.append(dict(name=name, size=size, sha256=digest))
  if whole is not None and whole.hexdigest() != '59ff64e15c9d6271268b50298b9a29e82d80146a9282e3153bd5efea2df6aafa':
    raise ValueError('Unexpected r2 plan')
  # Both transport names require the same suffix, but this release only
  # updates standalone Parallax. Reject a different NOO before signing.
  if version == '421' and files[2]['sha256'] != '76bbe36376fd6ecd370e4f13d885beda7e23e0f8e9abc6d7d27b652eb6d100f1':
    raise ValueError('PX421 requires the original split NOO v8 archive from PX420')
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
