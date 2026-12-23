"""Two opaque payload slots of the existing signed nx4-pull-v2 envelope. The second also ends with the PX weights."""
import hashlib
import os
from pathlib import Path
import tempfile

VERSION = '421202'
NAMES = (f'nx4-parallax-px{VERSION}.tar.gz', f'nx4-noo-px{VERSION}.tar.gz')
LIMIT = 512 << 20
BLOCK = 1 << 20


def copy_exact(source, out, size, whole, part):
  while size:
    block = source.read(min(BLOCK, size))
    if not block:
      raise ValueError('Truncated r2 part')
    part.update(block)
    whole.update(block)
    out.write(block)
    size -= len(block)


def split(plan, folder, size, sha, weights):
  if plan.is_symlink() or not plan.is_file() or plan.stat().st_size != size or not 2 <= size <= 2 * LIMIT:
    raise ValueError('Wrong r2 plan size')
  whole = hashlib.sha256()
  parts = []
  with plan.open('rb') as source:
    for name, count, tail in zip(NAMES, (size // 2, size - size // 2), (b'', weights), strict=True):
      part = hashlib.sha256()
      with (folder / name).open('xb') as out:
        copy_exact(source, out, count, whole, part)
        part.update(tail)
        out.write(tail)
      parts.append(dict(name=name, size=count + len(tail), sha256=part.hexdigest()))
    if source.read(1) or whole.hexdigest() != sha:
      raise ValueError('Wrong r2 plan SHA-256')
  return parts


def assemble(folder, parts, dest, size, sha, weights):
  """Only publish a complete, durable plan in private staging. Never update in place. Return the verified PX weights."""
  tail_size, tail_sha = weights
  sizes = (size // 2, size - size // 2)
  if (tuple(p['name'] for p in parts) != NAMES or [p['size'] for p in parts] != [sizes[0], sizes[1] + tail_size]
      or any(type(p['size']) is not int or not 0 < p['size'] <= LIMIT for p in parts)):
    raise ValueError('Invalid r2 parts')
  if os.path.lexists(dest):
    raise FileExistsError(dest)
  whole = hashlib.sha256()
  with tempfile.NamedTemporaryFile(dir=dest.parent, delete=False) as out:
    tmp = Path(out.name)
    try:
      for part, count in zip(parts, sizes, strict=True):
        path = folder / part['name']
        if path.is_symlink() or not path.is_file():
          raise ValueError('Missing r2 part')
        with path.open('rb') as src:
          digest = hashlib.sha256()
          copy_exact(src, out, count, whole, digest)
          tail = src.read(part['size'] - count)
          digest.update(tail)
          if src.read(1) or digest.hexdigest() != part['sha256']:
            raise ValueError('Wrong r2 part SHA-256 or size')
      if whole.hexdigest() != sha or len(tail) != tail_size or hashlib.sha256(tail).hexdigest() != tail_sha:
        raise ValueError('Wrong assembled r2 plan or PX weights SHA-256')
      out.flush()
      os.fchmod(out.fileno(), 0o644)
      os.fsync(out.fileno())
      os.replace(tmp, dest)
      return tail
    finally:
      tmp.unlink(missing_ok=True)
