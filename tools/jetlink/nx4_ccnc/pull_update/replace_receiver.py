"""One-time, locally authorized replacement of receiver.py. Atomic, reversible, no service or remount."""
import argparse
import fcntl
import hashlib
import os
from pathlib import Path
import re
import stat
import tempfile

DATA = Path('/run/carrot-data')
HOME = DATA / 'nx4-pull-update'
PRIVATE = HOME / 'private'
TARGET = HOME / 'receiver.py'
LIMIT = 256 << 10


def require(ok, message):
  if not ok:
    raise SystemExit('refused: ' + message)


def digest(data):
  return hashlib.sha256(data).hexdigest()


def read(path):
  fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
  with os.fdopen(fd, 'rb') as src:
    info = os.fstat(fd)
    require(stat.S_ISREG(info.st_mode) and 0 < info.st_size <= LIMIT, f'{path} is not a small regular file')
    return src.read(LIMIT + 1), info


def installed(info, mode):
  # The same access that provision.check_access() requires for the service user.
  return (info.st_uid, info.st_gid, info.st_nlink, stat.S_IMODE(info.st_mode)) == (0, 0, 1, mode)


def write(path, data, mode):
  # Same directory and a fresh inode: neither a link nor a running receiver is modified.
  fd, name = tempfile.mkstemp(dir=path.parent, prefix='.receiver-')
  try:
    with os.fdopen(fd, 'wb') as dst:
      dst.write(data)
      os.fchown(fd, 0, 0)
      os.fchmod(fd, mode)
      dst.flush()
      os.fsync(fd)
    os.replace(name, path)
  except BaseException:
    Path(name).unlink(missing_ok=True)
    raise
  folder = os.open(path.parent, os.O_RDONLY | os.O_DIRECTORY)
  try:
    os.fsync(folder)
  finally:
    os.close(folder)


def replace(source, current, new):
  require(all(re.fullmatch('[0-9a-f]{64}', sha) for sha in (current, new)) and current != new, 'expected two different SHA-256 values')
  require(DATA.is_mount(), 'CARROT_DATA is not mounted')
  for folder in (DATA, HOME, PRIVATE):
    info = folder.lstat()
    require(stat.S_ISDIR(info.st_mode) and folder.resolve(strict=True) == folder and info.st_uid == 0
            and not info.st_mode & 0o022, f'untrusted {folder}')
  # The receiver holds this lock for a whole update. Never replace it under one.
  lock = os.open(PRIVATE, os.O_DIRECTORY | os.O_NOFOLLOW)
  try:
    try:
      fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
      require(False, 'a Git Pull is in progress')
    data, _ = read(source)
    require(digest(data) == new, 'the new file does not match its SHA-256')
    compile(data, 'receiver.py', 'exec')
    previous, info = read(TARGET)
    require(installed(info, 0o644), 'unexpected owner, mode or links on the installed receiver')
    if digest(previous) == new:
      return False
    require(digest(previous) == current, 'the installed receiver is not the expected version')
    backup = PRIVATE / f'receiver-{current}.py'
    if not os.path.lexists(backup):
      write(backup, previous, 0o600)
    saved, info = read(backup)
    require(saved == previous and installed(info, 0o600), 'the backup is not usable')
    try:
      write(TARGET, data, 0o644)
      result, info = read(TARGET)
      require(result == data and installed(info, 0o644), 'the replacement was not confirmed')
    except BaseException:
      write(TARGET, previous, 0o644)
      raise
    return True
  finally:
    os.close(lock)


if __name__ == '__main__':
  parser = argparse.ArgumentParser(description=__doc__)
  parser.add_argument('--parked', action='store_true', required=True)
  parser.add_argument('source', type=Path)
  parser.add_argument('current', help='SHA-256 of the installed receiver.py')
  parser.add_argument('new', help='SHA-256 of the new receiver.py')
  args = parser.parse_args()
  require(os.geteuid() == 0, 'run as root')
  print('Receiver replaced.' if replace(args.source, args.current, args.new) else 'Already installed.', args.new)
  print(f'Previous version: {PRIVATE}/receiver-{args.current}.py')
