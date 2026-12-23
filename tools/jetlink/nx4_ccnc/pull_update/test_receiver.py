"""Linux host only. No SSH session, device, system services or mounted CARROT_DATA are used."""
from contextlib import contextmanager, nullcontext, redirect_stdout
from copy import deepcopy
import hashlib
import io
import json
import os
from pathlib import Path
import pwd
import runpy
import shutil
import socket
import stat
import subprocess
import sys
import tempfile
import threading
import time
from types import SimpleNamespace as NS
import unittest
from unittest.mock import Mock, patch

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import packages as pkg
import provision
import receiver as rx
import replace_receiver as swap

CANDIDATE = HERE.parent / 'px421/jetson-release.unsigned.json'
# Standard V8 engines and the two Grid8 graphs, as recorded by the running host.
MODELS = {
  'ls2': '27760d1f4b506c4003d8e9a3b802b5c7eb755762c723b09056dbf0f9ad4cc9f7',
  'springbok': '833d8f965c5db6dcfdf4ef6a5ac29e1470283b3e10bb6c0fd9094c3cca5b6432',
  't6w5': '2cfe2d7873b56a2b7b53b594a9d14fe51afffccdedf6a63dc566c6a25c7f219a',
  'n16': '01effc679eb46d6036ce0302673a87fe2dcfcc95a679daeeb929679e53c3647a',
  'px_noo_v8': '74830595ed4276e9b897b3a38bb214f93fa58e684e1d1ccd3ee47241813e8be9',
  'r2': '0e42a00ec008efcce119cbafecf3f4924102316671b2625ca919a4bf8f5ba030',
}


def release_bytes(release):
  return json.dumps(release, separators=(',', ':')).encode()


class Temporary(unittest.TestCase):
  def setUp(self):
    tmp = tempfile.TemporaryDirectory()
    self.addCleanup(tmp.cleanup)
    self.root = Path(tmp.name)

  def replace(self, module, name, *args, **kwargs):
    change = patch.object(module, name, *args, **kwargs)
    self.addCleanup(change.stop)
    return change.start()

  def signer(self):
    keyfile = self.root / 'offline'
    public = self.root / 'public'
    self.replace(pkg, 'RELEASE_KEY', public)
    subprocess.run(['openssl', 'genpkey', '-algorithm', 'ED25519', '-out', keyfile], check=True)
    subprocess.run(['openssl', 'pkey', '-in', keyfile, '-pubout', '-out', public], check=True)

    def sign(raw):
      source = self.root / 'unsigned'
      source.write_bytes(raw)
      return subprocess.check_output(['openssl', 'pkeyutl', '-sign', '-rawin', '-inkey', keyfile, '-in', source]).hex().encode()

    return sign


class Packages(Temporary):
  def test_421_refuses_replacing_split_noo_before_signing(self):
    manifest = runpy.run_path(str(HERE.parent / 'comma_pull/sign_release.py'))['manifest']
    for asset in json.loads(CANDIDATE.read_bytes())['files']:
      (self.root / asset['name']).write_bytes(b'unapproved runtime')
    with self.assertRaisesRegex(ValueError, 'original split NOO'):
      manifest(self.root, 2, '421')

  def test_initial_pin_is_immutable_and_421_needs_a_signature(self):
    self.assertEqual(json.loads((HERE / 'initial-release.json').read_bytes()), pkg.INITIAL)
    path = self.root / pkg.SELECTOR
    with redirect_stdout(io.StringIO()):
      runpy.run_path(str(HERE.parent / 'package_selector.py'))['build'](path)
    archive = path.read_bytes()
    with self.assertRaisesRegex(pkg.Refused, 'selector'):
      pkg.installer(archive, pkg.INITIAL, self.root / 'wrong-version')
    raw = CANDIDATE.read_bytes()
    release = pkg.signed(raw, self.signer()(raw), self.root)
    api = pkg.installer(archive, release, self.root / 'installer')
    self.assertEqual(api.link.PX, 'parallax421')
    # The deployed receiver insists on paired release filenames. The NOO
    # contents and USB contract must stay identical to the first release.
    noo = release['files'][2]
    self.assertEqual(noo, {**pkg.INITIAL['files'][2], 'name': 'nx4-noo-px421.tar.gz'})
    self.assertEqual(api.link.WIRE[api.link.NOO], 'carrot_springbock_noo_v8_px420_bsd')
    self.assertEqual((api.link.SOURCES[api.link.NOO], api.link.MANIFESTS[api.link.NOO]), api.PX420_PROFILES[api.link.NOO])
    self.assertEqual(api.link.STORE, pkg.DATA / 'nx4-grid8-px421')
    self.assertEqual(api.PX420_STORE, pkg.DATA / 'nx4-grid8-px420')
    self.assertNotEqual(api.link.ADDON, api.PX420_ADDON)
    self.assertEqual(api.px420_hook(api.HOOK), api.HOOK.replace(b'v421_bsd', b'v420_bsd'))
    self.assertEqual(api.link.TIMING_SHA, hashlib.sha256((self.root / 'installer/frame_timing.py').read_bytes()).hexdigest())
    with self.assertRaisesRegex(pkg.Refused, 'selector'):
      pkg.installer(archive[:-1] + b'x', release, self.root / 'tampered')
    self.assertFalse((self.root / 'tampered').exists())

  def test_signature_round_trip_and_wrong_key(self):
    release = {**pkg.INITIAL, 'serial': 2}
    raw = release_bytes(release)
    sign = self.signer()
    sig = sign(raw)
    self.assertEqual(pkg.signed(raw, sig, self.root), release)
    for data, signature in ((raw + b' ', sig), (raw, b'0' * 128), (raw, sig[:-1]), (raw, sig.upper())):
      with self.assertRaisesRegex(pkg.Refused, 'signature'):
        pkg.signed(data, signature, self.root)
    self.signer()
    with self.assertRaisesRegex(pkg.Refused, 'signature'):
      pkg.signed(raw, sig, self.root)
    pkg.RELEASE_KEY.unlink()
    with self.assertRaisesRegex(pkg.Refused, 'release-key'):
      pkg.signed(raw, sig, self.root)

  def test_malformed_but_signed(self):
    raw = release_bytes({**pkg.INITIAL, 'serial': 2})
    sign = self.signer()
    for a, b in [(b'"serial":2', b'"serial":2,"serial":3'), (b'"serial":2', b'"serial":true'),
                 (b'"serial":2', b'"serial":1'), (b'81920', b'2097153'), (b'74583574', b'0'),
                 (b'nx4-jetson-grid8-v2', b'other'), (b'px420', b'px4/0'), (b'grid8-timing', b'../grid8-timing'),
                 (b'noo-px420', b'noo-px421'), (b'"size":81920', b'"size":81920,"cmd":"run"')]:
      bad = raw.replace(a, b)
      with self.subTest(b=b), self.assertRaisesRegex(pkg.Refused, 'manifest'):
        pkg.signed(bad, sign(bad), self.root)

  def test_no_downgrade_or_same_serial_replacement(self):
    newer = {**pkg.INITIAL, 'serial': 5}
    pkg.check_version(pkg.INITIAL, newer, b'', b'new')
    pkg.check_version(newer, newer, b'new', b'new')
    for request, raw in [(newer, b'other'), (pkg.INITIAL, b'')]:
      with self.assertRaisesRegex(pkg.Refused, 'serial'):
        pkg.check_version(newer, request, b'new', raw)


class Admission(Temporary):
  @unittest.skipUnless(os.geteuid() == 0, 'a root WSL test process is needed to drop privileges')
  def test_provision_modes_then_authorize_as_nonroot(self):
    data = self.root / 'data'
    data.mkdir(mode=0o755)
    self.root.chmod(0o755)
    unprivileged = pwd.getpwnam('nobody')
    home = self.root / 'login'
    home.mkdir(mode=0o700)
    os.chown(home, unprivileged.pw_uid, unprivileged.pw_gid)
    ssh = self.root / 'ssh'
    subprocess.run(['ssh-keygen', '-q', '-t', 'ed25519', '-N', '', '-f', ssh], check=True)
    self.signer()
    path = self.root / pkg.SELECTOR
    with redirect_stdout(io.StringIO()):
      runpy.run_path(str(HERE.parent / 'package_selector.py'))['build'](path)
    # This test exercises access modes with a local fixture. Production
    # provisioning remains restricted to the original 4.2.0 installer.
    self.replace(pkg, 'INITIAL', json.loads(CANDIDATE.read_bytes()))
    api = pkg.installer(path.read_bytes(), pkg.INITIAL, self.root / 'api')
    api.maintenance, api.entrypoint, api.link.check_gate = nullcontext, Mock(), Mock()
    self.replace(pkg, 'installer', return_value=api)
    self.replace(rx, 'running')
    self.replace(pkg, 'DATA', data)
    self.replace(pkg, 'HOME', data / 'receiver')
    self.replace(pkg, 'PRIVATE', pkg.HOME / 'private')
    self.replace(Path, 'is_mount', return_value=True)
    pub = self.root / 'ssh.pub'
    args = NS(parked=True, comma_pub=pub, release_key=pkg.RELEASE_KEY, selector=path)
    mask = os.umask(0o077)
    try:
      with redirect_stdout(io.StringIO()):
        provision.install(args)
      with self.assertRaisesRegex(pkg.Refused, 'already provisioned'):
        provision.install(args)
    finally:
      os.umask(mask)
    for item, expected in [(pkg.HOME, 0o755), (pkg.PRIVATE, 0o700), (pkg.PRIVATE / pkg.SELECTOR, 0o600),
                           *((pkg.HOME / name, 0o644) for name in (*provision.PROGRAMS, provision.KEYFILE, pkg.RELEASE_KEY.name))]:
      self.assertEqual((item.stat().st_uid, stat.S_IMODE(item.stat().st_mode)), (0, expected))
    user = NS(pw_uid=unprivileged.pw_uid, pw_dir=str(home))
    pid = os.fork()
    if not pid:
      try:
        os.setgroups([])
        os.setgid(unprivileged.pw_gid)
        os.setuid(user.pw_uid)
        with patch.object(pwd, 'getpwnam', return_value=user), redirect_stdout(io.StringIO()):
          provision.authorize()
          provision.authorize()
          authorized = home / '.ssh/authorized_keys'
          self.assertEqual(authorized.read_bytes(), (pkg.HOME / provision.KEYFILE).read_bytes())
          authorized.write_bytes(pub.read_bytes())
          with self.assertRaisesRegex(pkg.Refused, 'dedicated key'):
            provision.authorize()
          with self.assertRaises(PermissionError):
            (pkg.PRIVATE / pkg.SELECTOR).read_bytes()
          with self.assertRaises(PermissionError):
            (pkg.HOME / 'receiver.py').open('ab')
        os._exit(0)
      except BaseException as error:
        print(repr(error), file=sys.stderr, flush=True)
        os._exit(1)
    self.assertEqual(os.waitpid(pid, 0)[1], 0)
    self.assertEqual((home / '.ssh/authorized_keys').read_bytes(), pub.read_bytes())

  def test_only_dedicated_key(self):
    subprocess.run(['ssh-keygen', '-q', '-t', 'ed25519', '-N', '', '-f', self.root / 'ssh'], check=True)
    key = (self.root / 'ssh.pub').read_bytes()
    line, raw = provision.restricted_key(key)
    self.assertEqual(len(raw), 32)
    self.assertTrue(line.startswith(b'restrict,from="192.168.60.1/32",command="/usr/bin/python3 -I -S -B /run/carrot-data/'))
    self.assertNotIn(str(self.root).encode(), line)
    self.assertEqual(provision.restricted_key(b'ssh-ed25519 ' + line.split()[-2])[0], line)
    for bad in [key + key, b'command="bad" ' + key, key.replace(b'ssh-ed25519', b'ssh-rsa'), b'ssh-ed25519 YQ==']:
      with self.assertRaises(pkg.Refused):
        provision.restricted_key(bad)

  def test_forced_command_exact_and_no_forwarded_environment(self):
    self.replace(os, 'isatty', return_value=False)
    route = self.replace(rx, 'usb_route')
    switch = self.replace(os, 'execve')
    conn = '192.168.60.1 49222 192.168.60.163 22'
    with patch.dict(os.environ, {'SSH_CONNECTION': conn, 'SSH_ORIGINAL_COMMAND': rx.COMMANDS[0], 'PYTHONPATH': '/bad'}):
      rx.forced_command()
      route.assert_called_once_with('192.168.60.163')
      self.assertEqual(switch.call_args.args[1][-3:], ['--receive', 'nx4-pull-v1', '192.168.60.163'])
      self.assertNotIn('PYTHONPATH', switch.call_args.args[2])
      for command, source in [('nx4-pull-v1 arg', conn), ('nx4-pull-v1\n', conn), ('sftp', conn),
                              ('nx4-pull-v2', conn.replace('60.1 ', '60.2 ')), ('nx4-pull-v1', '')]:
        os.environ.update(SSH_CONNECTION=source, SSH_ORIGINAL_COMMAND=command)
        with self.assertRaisesRegex(pkg.Refused, 'ssh'):
          rx.forced_command()
    self.assertEqual(switch.call_count, 1)

  def test_dhcp_and_usb_only(self):
    local = '192.168.60.163'
    route = {'dev': 'enxae4591cb28e2', 'dst': rx.COMMA, 'prefsrc': local}
    ip = self.replace(subprocess, 'check_output', return_value=json.dumps([route]))
    driver = self.replace(Path, 'resolve', return_value=Path('/sys/bus/usb/drivers/cdc_ncm'))
    self.replace(Path, 'read_text', return_value='1\n')
    rx.usb_route(local)
    for invalid in ['192.168.60.0', '192.168.60.1', '192.168.60.255', '10.0.0.1', '192.168.60.98']:
      with self.assertRaisesRegex(pkg.Refused, 'usb'):
        rx.usb_route(invalid)
    ip.return_value = json.dumps([{**route, 'gateway': '10.0.0.1'}])
    with self.assertRaisesRegex(pkg.Refused, 'usb'):
      rx.usb_route(local)
    ip.return_value = json.dumps([route])
    driver.return_value = Path('/sys/bus/pci/drivers/iwlwifi')
    with self.assertRaisesRegex(pkg.Refused, 'usb'):
      rx.usb_route(local)


@unittest.skipUnless(os.geteuid() == 0, 'installed files belong to root')
class Replacement(Temporary):
  def setUp(self):
    super().setUp()
    self.root.chmod(0o755)
    self.data = self.root / 'data'
    self.home = self.data / 'nx4-pull-update'
    self.private = self.home / 'private'
    self.target = self.home / 'receiver.py'
    for folder, mode in ((self.data, 0o755), (self.home, 0o755), (self.private, 0o700)):
      folder.mkdir()
      folder.chmod(mode)
    self.old = b"LS2 = 'required'\n"
    for name in (*provision.PROGRAMS, provision.KEYFILE):
      (self.home / name).write_bytes(self.old if name == 'receiver.py' else b'# kept\n')
      (self.home / name).chmod(0o644)
    self.receipt = self.private / 'installed'
    self.receipt.write_bytes(b'serial 6')
    for module in (swap, pkg):
      for name, path in (('DATA', self.data), ('HOME', self.home), ('PRIVATE', self.private)):
        self.replace(module, name, path)
    self.replace(swap, 'TARGET', self.target)
    self.replace(Path, 'is_mount', return_value=True)
    self.source = HERE / 'receiver.py'
    self.current, self.new = swap.digest(self.old), swap.digest(self.source.read_bytes())

  def intact(self, data):
    info = self.target.lstat()
    self.assertEqual(self.target.read_bytes(), data)
    self.assertEqual((info.st_uid, info.st_gid, info.st_nlink, stat.S_IMODE(info.st_mode)), (0, 0, 1, 0o644))
    self.assertEqual(self.receipt.read_bytes(), b'serial 6')
    self.assertFalse(list(self.home.glob('.receiver-*')) + list(self.private.glob('.receiver-*')))
    # The service user can still read the programs but not replace them.
    pid = os.fork()
    if not pid:
      try:
        os.setgroups([])
        os.setgid(65534)
        os.setuid(65534)
        provision.check_access()
        os._exit(0)
      except BaseException as error:
        print(repr(error), file=sys.stderr, flush=True)
        os._exit(1)
    self.assertEqual(os.waitpid(pid, 0)[1], 0)

  def test_replace_repeat_and_roll_back(self):
    self.assertTrue(swap.replace(self.source, self.current, self.new))
    self.intact(self.source.read_bytes())
    backup = self.private / f'receiver-{self.current}.py'
    self.assertEqual((backup.read_bytes(), stat.S_IMODE(backup.stat().st_mode)), (self.old, 0o600))
    self.assertFalse(swap.replace(self.source, self.current, self.new))
    self.assertTrue(swap.replace(backup, self.new, self.current))
    self.intact(self.old)
    self.assertTrue(swap.replace(self.source, self.current, self.new))
    self.intact(self.source.read_bytes())

  def test_wrong_versions_or_a_running_update_change_nothing(self):
    broken = self.root / 'broken.py'
    broken.write_bytes(b'def broken(:\n')
    link = self.root / 'link.py'
    link.symlink_to(self.source)
    zero = '0' * 64
    for source, current, new in [(self.source, zero, self.new), (self.source, self.current, zero), (self.source, self.current, 'x'),
                                 (self.source, self.new, self.new), (broken, self.current, swap.digest(broken.read_bytes())),
                                 (link, self.current, self.new)]:
      with self.subTest(source=source, current=current, new=new), self.assertRaises((SystemExit, SyntaxError, OSError)):
        swap.replace(source, current, new)
    lock = os.open(self.private, os.O_DIRECTORY)
    try:
      rx.fcntl.flock(lock, rx.fcntl.LOCK_EX)
      with self.assertRaisesRegex(SystemExit, 'in progress'):
        swap.replace(self.source, self.current, self.new)
    finally:
      os.close(lock)
    self.intact(self.old)
    self.assertEqual(list(self.private.iterdir()), [self.receipt])

  def test_unexpected_modes_links_or_backup_are_refused(self):
    self.target.chmod(0o664)
    with self.assertRaisesRegex(SystemExit, 'mode'):
      swap.replace(self.source, self.current, self.new)
    self.target.chmod(0o644)
    extra = self.home / 'second-link'
    os.link(self.target, extra)
    with self.assertRaisesRegex(SystemExit, 'links'):
      swap.replace(self.source, self.current, self.new)
    extra.unlink()
    self.private.chmod(0o722)
    with self.assertRaisesRegex(SystemExit, 'untrusted'):
      swap.replace(self.source, self.current, self.new)
    self.private.chmod(0o700)
    (self.private / f'receiver-{self.current}.py').write_bytes(b'other')
    with self.assertRaisesRegex(SystemExit, 'backup'):
      swap.replace(self.source, self.current, self.new)
    self.intact(self.old)

  def test_failed_confirmation_restores_the_previous_receiver(self):
    original, reads = swap.read, []

    def corrupted(path):
      reads.append(path)
      data, info = original(path)
      return (b'other', info) if reads.count(self.target) == 2 else (data, info)

    with patch.object(swap, 'read', corrupted), self.assertRaisesRegex(SystemExit, 'not confirmed'):
      swap.replace(self.source, self.current, self.new)
    self.intact(self.old)


@contextmanager
def channel(replies=(), prefix=b'', close_after_send=False):
  endpoint, client = socket.socketpair()
  answers, seen = iter(replies), []
  errors = []

  def respond():
    try:
      with client.makefile('rb') as stream:
        for message in stream:
          seen.append(message)
          reply = next(answers, None)
          if reply is None:
            client.shutdown(socket.SHUT_WR)
            break
          client.sendall(reply)
          if close_after_send:
            client.shutdown(socket.SHUT_WR)
            break
    except Exception as error:
      errors.append(error)

  client.settimeout(10)
  with client, endpoint:
    client.sendall(prefix)
    peer = threading.Thread(target=respond)
    peer.start()
    try:
      yield rx.Wire(endpoint.fileno(), endpoint.fileno()), seen
    finally:
      endpoint.shutdown(socket.SHUT_WR)
      peer.join(timeout=2)
      if errors:
        raise errors[0]


class Protocol(Temporary):
  def test_probe_and_transfer(self):
    body = b'abcdefg'
    files = [{'name': 'sample', 'size': len(body), 'sha256': hashlib.sha256(body).hexdigest()}]
    for index, payload in enumerate((None, body, body[:-1], b'garbage')):
      dest = self.root / str(index)
      dest.mkdir()
      with self.subTest(payload=payload), channel([payload], close_after_send=True) as (wire, seen):
        if index >= 2:
          with self.assertRaisesRegex(pkg.Refused, 'disconnect|checksum'):
            wire.transfer(dest, files)
        else:
          self.assertEqual(wire.transfer(dest, files), payload is not None)
        self.assertEqual(seen, [b'READY\n'])

  def test_transfer_budget_is_shared_across_files_and_still_times_out(self):
    wire = rx.Wire(0, 1)
    files = [{'name': name, 'size': 1, 'sha256': hashlib.sha256(b'a').hexdigest()} for name in ('a', 'b')]
    with patch.object(wire, 'send'), patch.object(time, 'monotonic', side_effect=[0, 224, 601]), \
            patch.object(rx.select, 'select', return_value=([0], [], [])), patch.object(os, 'read', return_value=b'a'):
      with self.assertRaisesRegex(pkg.Refused, 'timeout'):
        wire.transfer(self.root, files)
    self.assertEqual((self.root / 'a').read_bytes(), b'a')

  def test_silent_peer_timeout(self):
    with channel() as (wire, _), self.assertRaisesRegex(pkg.Refused, 'timeout'):
      wire.read(1, time.monotonic() + .02)

  def test_trailing_data_cannot_confirm(self):
    with channel([b'PARKED\nPARKED\n']) as (wire, _):
      with self.assertRaisesRegex(pkg.Refused, 'disconnect'):
        wire.confirm()

  def test_heartbeat_while_busy(self):
    with channel([b'PARKED\n', b'PARKED\n']) as (wire, seen):
      wire.confirm()
      with wire.monitor():
        time.sleep(2.4)
      self.assertEqual(seen, [b'PARKED?\n'] * 2)


class Update(Temporary):
  def setUp(self):
    super().setUp()
    server = self.root / 'server.py'
    server.write_bytes(b'previous')
    (self.root / 'cache').mkdir()
    (self.root / 'cache/last-loaded.json').write_text(json.dumps({'sha256': MODELS['ls2']}))
    self.api = api = Mock()
    api.link.HOST = self.root
    api.link.STORE = self.root / 'pending'
    api.link.WIRE = ('px', 'noo')
    api.SERVER = server
    api.entrypoint.side_effect = lambda: (server.read_bytes(), b'original', b'candidate')
    api.previous_hook.return_value = b'previous'
    api.maintenance.side_effect = nullcontext
    api.write.side_effect = lambda path, data, mode: path.write_bytes(data)
    api.install.side_effect = self.install
    self.service = self.replace(rx, 'service')
    self.replace(rx, 'usb_route')
    self.replace(rx, 'running')
    self.replace(rx, 'save_timing')
    self.commit = Mock()

  def install(self, action, stamp):
    if action == 'install':
      self.api.SERVER.write_bytes(b'candidate')

  def apply(self, replies=(b'PARKED\n', b'PARKED\n')):
    with channel(replies) as (wire, seen):
      rx.apply(self.api, self.root, '192.168.60.34', wire, self.commit)
    self.assertEqual(seen, [b'PARKED?\n'] * 2)

  def operations(self):
    return [c.args[0] for c in self.service.call_args_list]

  def test_migrate_and_reuse(self):
    self.apply()
    self.api.prepare.assert_called_once_with(self.root, None, self.api.stopped.return_value)
    self.api.verify_previous_addon.assert_called_once_with(b'original')
    self.assertEqual(self.operations(), ['stop', 'start'])
    self.assertEqual(self.api.SERVER.read_bytes(), b'candidate')
    self.commit.assert_called_once()
    self.api.SERVER.write_bytes(b'previous')
    self.api.link.STORE.mkdir()
    self.apply()
    self.api.prepare.assert_called_once()
    self.api.verify_profiles.assert_called_once()

  def test_fail_closed_parking_for_every_model(self):
    last = self.root / 'cache/last-loaded.json'
    for name, sha in MODELS.items():
      last.write_text(json.dumps({'sha256': sha, 'frame_skip': 4, 'backend': 'trt'}))
      for answers in [(), (b'PARKED\nextra',), (b'NO\n',), (b'PARKED \n',)]:
        with self.subTest(name=name, answers=answers), self.assertRaises(pkg.Refused):
          self.apply(answers)
    self.service.assert_not_called()
    self.commit.assert_not_called()
    self.assertEqual(self.api.SERVER.read_bytes(), b'previous')

  def test_any_recorded_engine_updates_without_a_switch(self):
    last = self.root / 'cache/last-loaded.json'
    for name, sha in MODELS.items():
      with self.subTest(name=name):
        record = json.dumps({'sha256': sha, 'frame_skip': 4, 'backend': 'trt'})
        last.write_text(record)
        self.api.SERVER.write_bytes(b'previous')
        self.service.reset_mock()
        self.commit.reset_mock()
        self.apply()
        self.assertEqual(self.operations(), ['stop', 'start'])
        self.commit.assert_called_once()
        # The model record is only read, never rewritten to another engine.
        self.assertEqual(last.read_text(), record)

  def test_any_recorded_engine_is_restored_after_a_failure(self):
    last = self.root / 'cache/last-loaded.json'
    for name, sha in MODELS.items():
      with self.subTest(name=name):
        last.write_text(json.dumps({'sha256': sha}))
        self.service.reset_mock()
        self.api.link.validate.side_effect = OSError('failed')
        with self.assertRaises(OSError):
          self.apply()
        self.assertEqual(self.operations(), ['stop', 'start', 'stop', 'start'])
        self.assertEqual(self.api.SERVER.read_bytes(), b'previous')
        self.assertEqual(json.loads(last.read_text())['sha256'], sha)
    self.commit.assert_not_called()

  def test_missing_corrupt_or_linked_engine_record_is_refused_before_parking(self):
    last = self.root / 'cache/last-loaded.json'
    good = json.dumps({'sha256': MODELS['r2']}).encode()
    bad = [b'', b'{', b'{}', b'[]', b'null', b'"' + MODELS['r2'].encode() + b'"', b'\xff\xfe', b'[' * 4000,
           b'{"sha256":null}', b'{"sha256":["' + MODELS['r2'].encode() + b'"]}', good[:-3] + b'"}',
           good.replace(b'0e42', b'0E42'), good.replace(b'"}', b'\\n"}'), good + b' ' * 4096]
    for data in bad:
      last.write_bytes(data)
      with self.subTest(data=data[:80]):
        self.check_refused()
    real = self.root / 'real.json'
    real.write_bytes(good)
    last.unlink()
    self.check_refused()
    last.symlink_to(real)
    self.check_refused()
    last.unlink()
    last.mkdir()
    self.check_refused()
    last.rmdir()
    os.mkfifo(last)
    self.check_refused()
    self.service.assert_not_called()
    self.commit.assert_not_called()

  def check_refused(self):
    # Nothing may be asked of the comma, so it never enters HOLD.
    with channel() as (wire, seen), self.assertRaisesRegex(pkg.Refused, '^engine$'):
      rx.apply(self.api, self.root, '192.168.60.34', wire, self.commit)
    self.assertEqual(seen, [])

  def test_abort_after_preparation(self):
    with self.assertRaisesRegex(pkg.Refused, 'disconnect'):
      self.apply((b'PARKED\n',))
    self.assertEqual(self.operations(), ['stop', 'start'])
    self.assertEqual(self.api.SERVER.read_bytes(), b'previous')
    self.commit.assert_not_called()

  def test_loss_while_waiting_for_worker(self):
    def stalled(*_):
      time.sleep(6)
    self.api.prepare.side_effect = stalled
    begin = time.monotonic()
    with self.assertRaisesRegex(pkg.Refused, 'disconnect'):
      self.apply((b'PARKED\n',))
    self.assertLess(time.monotonic() - begin, 4)
    self.assertEqual(self.operations(), ['stop', 'start'])
    self.assertEqual(self.api.SERVER.read_bytes(), b'previous')

  def test_prepare_error_restarts_previous(self):
    self.api.prepare.side_effect = ValueError('GPU probe failed')
    with self.assertRaises(ValueError):
      self.apply()
    self.assertEqual(self.operations(), ['stop', 'start'])
    self.assertEqual(self.api.SERVER.read_bytes(), b'previous')

  def test_failed_start_rolls_back_entrypoint(self):
    self.service.side_effect = [None, RuntimeError('failed'), None, None]
    with self.assertRaisesRegex(RuntimeError, 'failed'):
      self.apply()
    self.assertEqual(self.operations(), ['stop', 'start', 'stop', 'start'])
    self.assertEqual(self.api.SERVER.read_bytes(), b'previous')
    self.commit.assert_not_called()

  def test_live_check_and_receipt_failure_roll_back(self):
    for event in [self.api.link.validate, self.commit]:
      event.side_effect = OSError('failed')
      with self.assertRaises(OSError):
        self.apply()
      self.assertEqual(self.api.SERVER.read_bytes(), b'previous')
      event.side_effect = None
    self.assertEqual(self.operations(), ['stop', 'start', 'stop', 'start'] * 2)

  def test_rollback_failure_is_not_reported_as_install_failure(self):
    self.service.side_effect = [None, RuntimeError('start failed'), None, RuntimeError('restart failed')]
    with self.assertRaisesRegex(pkg.Refused, 'recovery'):
      self.apply()
    self.assertEqual(self.api.SERVER.read_bytes(), b'previous')

  def test_unknown_edit_preserved(self):
    def changed(action, stamp):
      if action == 'install':
        self.api.SERVER.write_bytes(b'unrelated')
    self.api.install.side_effect = changed
    with self.assertRaisesRegex(pkg.Refused, 'recovery'):
      self.apply()
    self.assertEqual(self.api.SERVER.read_bytes(), b'unrelated')

  def test_already_requires_healthy_files(self):
    self.replace(pkg, 'PRIVATE', self.root)
    self.replace(pkg, 'RECEIPT', self.root / 'receipt')
    self.replace(pkg, 'installer', return_value=self.api)
    self.api.SERVER.write_bytes(b'candidate')
    (self.root / pkg.SELECTOR).write_bytes(b'archive')
    with channel() as (wire, seen):
      self.assertEqual(rx.receive('nx4-pull-v1', '', wire, self.root), 'ALREADY')
    self.assertFalse(seen)
    self.api.verify_addon.side_effect = ValueError('timing changed')
    with self.assertRaises(ValueError):
      rx.receive('nx4-pull-v1', '', wire, self.root)
    self.service.assert_not_called()

  def test_signed_transaction_persists_serial_and_rechecks_signature(self):
    sign = self.signer()
    self.replace(pkg, 'PRIVATE', self.root)
    self.replace(pkg, 'RECEIPT', self.root / 'receipt')
    self.replace(pkg, 'installer', return_value=self.api)
    self.replace(shutil, 'disk_usage', return_value=NS(free=4 << 30))
    (self.root / pkg.SELECTOR).write_bytes(b'archive')
    release = deepcopy(pkg.INITIAL)
    release['serial'] = 2
    data = [b'installer', b'px', b'noo']
    for item, part in zip(release['files'], data, strict=True):
      item.update(size=len(part), sha256=hashlib.sha256(part).hexdigest())
    raw = release_bytes(release)
    sig = sign(raw)
    request = raw + b'\n' + sig + b'\n'
    folder = self.root / 'request'
    folder.mkdir()
    with channel([b''.join(data), b'PARKED\n', b'PARKED\n'], request) as (wire, seen):
      self.assertEqual(rx.receive('nx4-pull-v2', '', wire, folder), 'UPDATED')
      self.assertEqual(seen, [b'READY\n', b'PARKED?\n', b'PARKED?\n'])
    self.assertEqual(pkg.RECEIPT.read_bytes(), request + data[0])
    with self.assertRaisesRegex(pkg.Refused, 'serial'):
      rx.receive('nx4-pull-v1', '', wire, folder)
    pkg.RECEIPT.write_bytes(pkg.RECEIPT.read_bytes().replace(sig, b'0' * 128))
    with self.assertRaisesRegex(pkg.Refused, 'signature'):
      rx.receive('nx4-pull-v2', '', wire, folder)


if __name__ == '__main__':
  unittest.main()
