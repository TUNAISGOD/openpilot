"""NX4 Git Pull restricted SSH endpoint. No listener, shell, remote paths, reboot or remount."""
from contextlib import contextmanager
import fcntl
import hashlib
import ipaddress
import json
import os
from pathlib import Path
import pwd
import re
import select
import shutil
import signal
import stat
import subprocess
import sys
import tempfile
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
import packages as pkg
from packages import Refused, require

COMMA = '192.168.60.1'
PAIR = 'nx4-boot-pair-v1'
COMMANDS = ('nx4-pull-v1', 'nx4-pull-v2', PAIR)
PROGRAM = pkg.HOME / 'receiver.py'
SERVICE = 'carrot-jetlink.service'
ENV = {'PATH': '/usr/sbin:/usr/bin:/sbin:/bin', 'LC_ALL': 'C'}


def usb_route(local):
  addr = ipaddress.IPv4Address(local)
  require(addr in ipaddress.IPv4Network('192.168.60.0/24') and 2 <= addr.packed[-1] <= 254, 'usb')
  route, = json.loads(subprocess.check_output(['/usr/sbin/ip', '-j', '-4', 'route', 'get', COMMA], timeout=3, env=ENV))
  dev = route.get('dev', '')
  require(route.get('prefsrc') == local and route.get('dst') == COMMA and 'gateway' not in route and
          re.fullmatch('[A-Za-z0-9_-]{1,15}', dev), 'usb')
  nic = Path('/sys/class/net') / dev
  require((nic / 'device/driver').resolve(strict=True) == Path('/sys/bus/usb/drivers/cdc_ncm') and
          (nic / 'carrier').read_text().strip() == '1', 'usb')


def forced_command():
  command = os.environ.get('SSH_ORIGINAL_COMMAND')
  fields = os.environ.get('SSH_CONNECTION', '').split()
  require(command in COMMANDS and len(fields) == 4 and fields[0] == COMMA and fields[3] == '22'
          and fields[1].isdecimal() and 0 < int(fields[1]) <= 65535 and not os.isatty(0), 'ssh')
  usb_route(fields[2])
  # Only literal, validated arguments cross the privilege boundary. Existing jetlink sudo policy only.
  os.execve('/usr/bin/sudo', ['sudo', '-n', '--', '/usr/bin/python3', '-I', '-S', '-B',
                             str(PROGRAM), '--receive', command, fields[2]], ENV)


class Wire:
  def __init__(self, source, sink):
    self.source, self.sink = source, sink

  def send(self, text):
    data = text.encode('ascii') + b'\n'
    require(os.write(self.sink, data) == len(data), 'disconnect')

  def read(self, size, until):
    remain = until - time.monotonic()
    require(remain > 0 and select.select([self.source], [], [], min(remain, 15))[0], 'timeout')
    return os.read(self.source, size)

  def line(self, limit, until):
    data = bytearray()
    while len(data) <= limit:
      c = self.read(1, until)
      require(c, 'disconnect')
      if c == b'\n':
        return bytes(data)
      data.extend(c)
    raise Refused('length')

  def transfer(self, folder, files):
    self.send('READY')
    until = time.monotonic() + 600
    for index, item in enumerate(files):
      todo = item['size']
      digest = hashlib.sha256()
      with (folder / item['name']).open('xb') as dst:
        while todo:
          block = self.read(min(262144, todo), until)
          if not block and not index and todo == item['size']:
            return False  # An availability probe ends immediately after READY.
          require(block, 'disconnect')
          dst.write(block)
          digest.update(block)
          todo -= len(block)
      require(digest.hexdigest() == item['sha256'], 'checksum')
    return True

  def idle(self):
    # EOF or pre-sent authorizations are both unsafe. Only read responses to a live challenge.
    require(not select.select([self.source], [], [], 0)[0], 'disconnect')

  def confirm(self):
    self.idle()
    self.send('PARKED?')
    require(self.line(6, time.monotonic() + 3) == b'PARKED', 'park')
    self.idle()
    self.next_check = time.monotonic() + 2

  @contextmanager
  def monitor(self):
    # Main thread only. A one-shot timer also interrupts a blocked subprocess.run(), which
    # kills and reaps the GPU probe before the installer's temporary directory is removed.
    until = time.monotonic() + 600

    def check(*_):
      require(time.monotonic() < until, 'timeout')
      self.idle()
      if time.monotonic() >= self.next_check:
        self.confirm()
      signal.setitimer(signal.ITIMER_REAL, .2)

    def refresh():
      signal.setitimer(signal.ITIMER_REAL, 0)
      self.confirm()
      check()

    old = signal.signal(signal.SIGALRM, check)
    try:
      check()
      yield refresh
    finally:
      signal.setitimer(signal.ITIMER_REAL, 0)
      signal.signal(signal.SIGALRM, old)


def running():
  output = subprocess.check_output(['systemctl', 'show', SERVICE, '-p', 'ActiveState', '-p', 'SubState',
                                    '-p', 'User', '-p', 'Restart', '-p', 'MainPID', '-p', 'NRestarts'],
                                   timeout=5, text=True)
  state = dict(line.split('=', 1) for line in output.splitlines() if '=' in line)
  require(state.get('ActiveState') == 'active' and state.get('SubState') == 'running' and
          state.get('User') == 'jetlink' and state.get('Restart') == 'always' and int(state['MainPID']) > 1, 'service')
  return state['MainPID'], state['NRestarts']


def loaded_engine(path):
  # V8 records only its own last standard engine. A Grid8 session has a separate cache.
  # Any recorded engine may be active: the service always restarts on V8.
  try:
    fd = os.open(path, os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW)
    with os.fdopen(fd, 'rb') as src:
      info = os.fstat(fd)
      require(stat.S_ISREG(info.st_mode) and 0 < info.st_size <= 4096, 'engine')
      sha = json.loads(src.read(4096))['sha256']
  except (OSError, ValueError, KeyError, TypeError, RecursionError):
    raise Refused('engine') from None
  require(type(sha) is str and re.fullmatch('[0-9a-f]{64}', sha), 'engine')


def service(action):
  subprocess.run(['systemctl', action, SERVICE], check=True, timeout=30)
  if action == 'start':
    pid = running()
    for _ in range(3):
      time.sleep(1)
      require(running() == pid, 'unstable')


def save_timing(api):
  # systemd can remove RuntimeDirectory on stop. Keep a bounded, private, volatile copy.
  uid = pwd.getpwnam('jetlink').pw_uid
  directory = Path('/run/carrot-jetlink')
  archive = Path('/run/nx4-pull-timing')
  archive.mkdir(mode=0o700, exist_ok=True)
  api.link.trusted(archive)
  for marker, limit in (('', 12 << 20), ('slow-', 1 << 20)):
    for suffix in ('', '.1'):
      name = f'jetlink-timing-{marker}{uid}.jsonl{suffix}'
      try:
        fd = os.open(directory / name, os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW)
      except FileNotFoundError:
        continue
      with os.fdopen(fd, 'rb') as src:
        info = os.fstat(fd)
        require(stat.S_ISREG(info.st_mode) and info.st_uid == uid and info.st_nlink == 1 and info.st_size <= limit, 'timing')
        api.write(archive / name, src.read(info.st_size), 0o600)


def live(api, full):
  api.link.check_gate()
  current, _, target = api.entrypoint()
  require(current == target, 'activation')
  api.verify_addon(api.addon_files())
  for mode in api.link.WIRE:
    api.link.validate(mode, full=full)
  running()


def restore(api, before, mode, target):
  # The pinned installer switches one entry point atomically. Never overwrite unrelated edits.
  try:
    current = api.SERVER.read_bytes()
    if current != before:
      require(current == target, 'conflict')
      service('stop')
      api.stopped()
      require(api.SERVER.read_bytes() == target, 'conflict')
      api.write(api.SERVER, before, mode)
    require(api.SERVER.read_bytes() == before, 'restore')
  finally:
    service('start')


def apply(api, folder, local, wire, commit):
  before, original, target = api.entrypoint()
  require(before != target, 'conflict')
  mode = stat.S_IMODE(api.SERVER.stat().st_mode)
  if before == api.previous_hook(target):
    api.verify_previous_addon(original)
  if not os.path.lexists(api.link.STORE):
    api.verify_previous()
  else:
    api.verify_profiles(api.link.STORE)
  # Never perform a fresh ONNX build or delete the previous engine. Migrate a verified cache only.
  save_timing(api)
  api.link.check_gate()
  loaded_engine(api.link.HOST / 'cache/last-loaded.json')
  running()
  usb_route(local)
  wire.confirm()
  try:
    with wire.monitor() as refresh:
      service('stop')
      stamp = api.stopped()
      if not os.path.lexists(api.link.STORE):
        api.prepare(folder, None, stamp)
      api.install('check', stamp)
      api.stopped(stamp)
      usb_route(local)
      refresh()
      api.install('install', stamp)
      require(api.SERVER.read_bytes() == target, 'activation')
      service('start')
      live(api, False)
      wire.idle()
    commit()
  except BaseException:
    try:
      restore(api, before, mode, target)
    except BaseException as error:
      raise Refused('recovery') from error
    raise


def receive(command, local, wire, folder):
  # Keep the last approved selector and its signed manifest together. Never load code
  # from the active service account, a raw SSH upload or an unchecked installed module.
  require(not pkg.RECEIPT.is_symlink(), 'receipt')
  if pkg.RECEIPT.exists():
    raw, signature, archive = pkg.RECEIPT.read_bytes().split(b'\n', 2)
    active = pkg.signed(raw, signature, folder)
  else:
    raw, archive, active = b'', (pkg.PRIVATE / pkg.SELECTOR).read_bytes(), pkg.INITIAL
  current = pkg.installer(archive, active, folder / 'active')
  with current.maintenance():
    current.link.check_gate()
    running()
    if command == PAIR:
      # Read-only, only the currently installed signed serial. No transfer
      # or installer actions. Return a choice-specific subkey only inside
      # the pinned SSH session, never over USB or in the journal.
      require(active['serial'] == 10 and raw and hasattr(current.link, 'boot_key'), 'serial')
      until = time.monotonic() + 10
      require(wire.line(2048, until) == raw and wire.line(128, until) == signature, 'serial')
      mode = wire.line(48, until).decode('ascii')
      plan = wire.line(64, until).decode('ascii')
      choice = wire.line(64, until).decode('ascii')
      require(mode in current.link.WIRE and re.fullmatch('[0-9a-f]{64}', choice), 'profile')
      live(current, True)
      require(plan == current.link.plan_info(mode)[1], 'profile')
      usb_route(local)
      wire.confirm()
      return 'PAIRED ' + current.link.boot_key(mode, choice).hex()
    if command == COMMANDS[1]:
      until = time.monotonic() + 10
      manifest, signature = wire.line(2048, until), wire.line(128, until)
      release = pkg.signed(manifest, signature, folder)
    else:
      manifest, release = b'', pkg.INITIAL
    pkg.check_version(active, release, raw, manifest)
    upgrade = release['serial'] > active['serial']
    if not upgrade:
      before, _, target = current.entrypoint()
      if before == target:
        live(current, True)
        return 'ALREADY'
    required = (2 << 30) + sum(f['size'] for f in release['files'])
    require(shutil.disk_usage(pkg.DATA).free >= required, 'space')
    if not wire.transfer(folder, release['files']):
      return None
    archive = (folder / pkg.SELECTOR).read_bytes()
    api = pkg.installer(archive, release, folder / 'candidate') if upgrade else current
    api.link.check_gate()
    before, _, target = api.entrypoint()

    def commit():
      if upgrade:
        current.write(pkg.RECEIPT, manifest + b'\n' + signature + b'\n' + archive, 0o600)

    if before == target:
      live(api, True)
      commit()
      return 'ALREADY'
    if upgrade:
      old, _, old_target = current.entrypoint()
      require(old == before, 'conflict')
      if old == old_target:
        live(current, True)
        require(api.link.STORE != current.link.STORE and api.link.ADDON != current.link.ADDON, 'rollback-path')
    apply(api, folder, local, wire, commit)
    return 'UPDATED'


def main():
  if os.geteuid() != 0:
    require(len(sys.argv) == 1, 'ssh')
    forced_command()
  require(len(sys.argv) == 4 and sys.argv[1] == '--receive' and sys.argv[2] in COMMANDS and
          os.environ.get('SUDO_USER') == 'jetlink' and Path(__file__).resolve() == PROGRAM, 'ssh')
  os.environ.clear()
  os.environ.update(ENV)
  os.chdir('/')
  os.umask(0o022)
  usb_route(sys.argv[3])
  require(pkg.DATA.is_mount(), 'storage')
  for path in (pkg.DATA, pkg.HOME, pkg.PRIVATE):
    info = path.lstat()
    require(path.resolve(strict=True) == path and stat.S_ISDIR(info.st_mode) and info.st_uid == 0
            and not info.st_mode & 0o022, 'storage')
  # Only the protocol uses these descriptors. Suppress all installer/worker stdout and
  # prevent SSH hangup signals from interrupting recovery. EOF is watched independently.
  wire = Wire(os.dup(0), os.dup(1))
  with open(os.devnull, 'r+b') as null:
    os.dup2(null.fileno(), 0)
    os.dup2(null.fileno(), 1)
  for sig in (signal.SIGHUP, signal.SIGTERM, signal.SIGINT):
    signal.signal(sig, signal.SIG_IGN)
  # Lock before reading the serial, independently of the shared V8 maintenance lock.
  lock = os.open(pkg.PRIVATE, os.O_DIRECTORY | os.O_NOFOLLOW)
  with tempfile.TemporaryDirectory(dir=pkg.PRIVATE) as temp:
    try:
      fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
      result = receive(sys.argv[2], sys.argv[3], wire, Path(temp))
      if result:
        wire.send(result)
    except Exception as error:
      code = str(error) if isinstance(error, Refused) else 'maintenance'
      wire.send('ERROR ' + code)
      raise SystemExit(1) from None
    finally:
      os.close(lock)


if __name__ == '__main__':
  try:
    main()
  except Exception:
    raise SystemExit(1) from None
