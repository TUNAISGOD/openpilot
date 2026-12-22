"""Two opaque payload slots of the existing signed nx4-pull-v2 envelope."""
import hashlib
import os
from pathlib import Path
import tempfile

VERSION = '42102'
NAMES = (f'nx4-parallax-px{VERSION}.tar.gz', f'nx4-noo-px{VERSION}.tar.gz')
LIMIT = 512 << 20
BLOCK = 1 << 20


def copy_exact(source, out, size, whole):
  part = hashlib.sha256()
  while size:
    block = source.read(min(BLOCK, size))
    if not block:
      raise ValueError('Truncated r2 part')
    part.update(block)
    whole.update(block)
    out.write(block)
    size -= len(block)
  return part.hexdigest()


def split(plan, folder, size, sha):
  if plan.is_symlink() or not plan.is_file() or plan.stat().st_size != size or not 2 <= size <= 2 * LIMIT:
    raise ValueError('Wrong r2 plan size')
  whole = hashlib.sha256()
  parts = []
  with plan.open('rb') as source:
    for name, count in zip(NAMES, (size // 2, size - size // 2), strict=True):
      with (folder / name).open('xb') as out:
        digest = copy_exact(source, out, count, whole)
      parts.append(dict(name=name, size=count, sha256=digest))
    if source.read(1) or whole.hexdigest() != sha:
      raise ValueError('Wrong r2 plan SHA-256')
  return parts


def assemble(folder, parts, dest, size, sha):
  """Only publish a complete, durable file in private staging. Never update in place."""
  if (tuple(p['name'] for p in parts) != NAMES or sum(p['size'] for p in parts) != size
      or any(type(p['size']) is not int or not 0 < p['size'] <= LIMIT for p in parts)):
    raise ValueError('Invalid r2 parts')
  if os.path.lexists(dest):
    raise FileExistsError(dest)
  whole = hashlib.sha256()
  with tempfile.NamedTemporaryFile(dir=dest.parent, delete=False) as out:
    tmp = Path(out.name)
    try:
      for part in parts:
        path = folder / part['name']
        if path.is_symlink() or not path.is_file():
          raise ValueError('Missing r2 part')
        with path.open('rb') as src:
          digest = copy_exact(src, out, part['size'], whole)
          if src.read(1) or digest != part['sha256']:
            raise ValueError('Wrong r2 part SHA-256 or size')
      if whole.hexdigest() != sha:
        raise ValueError('Wrong assembled r2 plan SHA-256')
      out.flush()
      os.fchmod(out.fileno(), 0o644)
      os.fsync(out.fileno())
      os.replace(tmp, dest)
    finally:
      tmp.unlink(missing_ok=True)
