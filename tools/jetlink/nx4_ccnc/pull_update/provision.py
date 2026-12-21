"""One-time, locally authorized setup. No remote installation or sudo policy changes."""
import argparse
import base64
import fcntl
import os
from pathlib import Path
import pwd
import stat
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parent))
import packages as pkg
import receiver
from packages import require

SOURCE = Path(__file__).resolve().parent
KEYFILE = 'comma-authorized-key'
PROGRAMS = ('receiver.py', 'packages.py', 'provision.py')


def restricted_key(data):
  require(len(data) < 4096 and len(data.splitlines()) == 1, 'expected one dedicated comma Ed25519 public key')
  fields = data.split()
  require(len(fields) >= 2 and fields[0] == b'ssh-ed25519', 'expected ssh-ed25519')
  key = base64.b64decode(fields[1], validate=True)
  require(len(key) == 51 and key[:19] == b'\0\0\0\x0bssh-ed25519\0\0\0\x20' and
          base64.b64encode(key) == fields[1], 'bad ssh-ed25519 key')
  options = f'restrict,from="{receiver.COMMA}/32",command="/usr/bin/python3 -I -S -B {receiver.PROGRAM}"'
  return options.encode('ascii') + b' ssh-ed25519 ' + fields[1] + b' nx4-git-pull\n', key[19:]


def install(args):
  require(os.geteuid() == 0 and args.parked, 'requires local administrator and parking confirmation')
  require(pkg.DATA.is_mount() and pkg.DATA.resolve(strict=True) == pkg.DATA and pkg.DATA.stat().st_uid == 0
          and not pkg.DATA.stat().st_mode & 0o022, 'untrusted CARROT_DATA')
  require(not os.path.lexists(pkg.HOME), 'already provisioned; never overwrite an existing installation or serial')
  line, key = restricted_key(args.comma_pub.read_bytes())
  pem = args.release_key.read_bytes() if args.release_key else None
  if pem is not None:
    require(key != pkg.public_key(pem), 'the release signer must differ from the SSH key')
  archive = args.selector.read_bytes()
  pkg.check_selector(archive, pkg.INITIAL)
  os.umask(0o022)
  with tempfile.TemporaryDirectory(dir=pkg.DATA, prefix='.nx4-provision-') as temp:
    root = Path(temp)
    api = pkg.installer(archive, pkg.INITIAL, root / 'check')
    with api.maintenance():
      api.link.check_gate()
      api.entrypoint()
      receiver.running()
      stage = root / 'receiver'
      stage.mkdir(mode=0o755)
      (stage / 'private').mkdir(mode=0o700)
      api.write(stage / 'private' / pkg.SELECTOR, archive, 0o600)
      for name in PROGRAMS:
        source = (SOURCE / name).read_bytes()
        compile(source, name, 'exec')
        api.write(stage / name, source, 0o644)
      api.write(stage / KEYFILE, line, 0o644)
      if pem is not None:
        api.write(stage / pkg.RELEASE_KEY.name, pem, 0o644)
      require(not os.path.lexists(pkg.HOME), 'concurrent provisioning')
      stage.rename(pkg.HOME)
      api.sync(pkg.DATA)
  print('Receiver installed. Run provision.py authorize as jetlink to enable the restricted key.')


def check_access():
  # Run as the service user. Ancestor permissions and ACLs must allow traversal,
  # but neither a program file nor its parent may be replaceable by this user.
  for directory in (pkg.DATA, pkg.HOME):
    info = directory.lstat()
    require(stat.S_ISDIR(info.st_mode) and info.st_uid == 0 and os.access(directory, os.X_OK)
            and not os.access(directory, os.W_OK), 'unsafe or inaccessible DATA path')
  for name in (*PROGRAMS, KEYFILE):
    path = pkg.HOME / name
    info = path.lstat()
    require(stat.S_ISREG(info.st_mode) and info.st_uid == 0 and info.st_nlink == 1 and
            os.access(path, os.R_OK) and not os.access(path, os.W_OK), 'unsafe or unreadable receiver')
  info = pkg.PRIVATE.lstat()
  require(stat.S_ISDIR(info.st_mode) and info.st_uid == 0 and not os.access(pkg.PRIVATE, os.X_OK)
          and not os.access(pkg.PRIVATE, os.R_OK), 'exposed installer storage')


def authorize():
  user = pwd.getpwnam('jetlink')
  require(os.geteuid() == user.pw_uid != 0, 'run as jetlink, without sudo')
  check_access()
  home = Path(user.pw_dir)
  line = (pkg.HOME / KEYFILE).read_bytes()
  expect, _ = restricted_key(b'ssh-ed25519 ' + line.split()[-2])
  require(line == expect, 'unexpected forced command')
  folder = home / '.ssh'
  folder.mkdir(mode=0o700, exist_ok=True)
  info = folder.lstat()
  require(stat.S_ISDIR(info.st_mode) and info.st_uid == user.pw_uid and not info.st_mode & 0o022, 'unsafe .ssh')
  fd = os.open(folder / 'authorized_keys', os.O_RDWR | os.O_APPEND | os.O_CREAT | os.O_NOFOLLOW | os.O_NONBLOCK, 0o600)
  with os.fdopen(fd, 'r+b', buffering=0) as stream:
    info = os.fstat(fd)
    require(stat.S_ISREG(info.st_mode) and info.st_nlink == 1 and info.st_uid == user.pw_uid
            and not info.st_mode & 0o022, 'unsafe authorized_keys')
    fcntl.flock(fd, fcntl.LOCK_EX)
    previous = stream.read()
    matches = [row for row in previous.splitlines() if line.split()[-2] in row.split()]
    require(not matches or matches == [line.rstrip()], 'use a dedicated key, never an existing login key')
    if not matches:
      append = (b'\n' if previous and not previous.endswith(b'\n') else b'') + line
      require(stream.write(append) == len(append), 'incomplete key write')
      os.fsync(fd)
  print('Restricted USB update key registered. Verify SSH host and key persistence after reboot.')


if __name__ == '__main__':
  parser = argparse.ArgumentParser(description=__doc__)
  sub = parser.add_subparsers(dest='command', required=True)
  setup = sub.add_parser('install')
  setup.add_argument('--parked', action='store_true', required=True)
  setup.add_argument('selector', type=Path)
  setup.add_argument('comma_pub', type=Path)
  setup.add_argument('--release-key', type=Path)
  sub.add_parser('authorize')
  opts = parser.parse_args()
  if opts.command == 'install':
    install(opts)
  else:
    authorize()
