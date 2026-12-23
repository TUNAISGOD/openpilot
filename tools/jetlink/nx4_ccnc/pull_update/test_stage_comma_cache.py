#!/usr/bin/env python3
"""The real remote script runs in a local shell; no device is contacted."""
import contextlib
import fcntl
import hashlib
import importlib.util
import io
import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest import mock

HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location('stage_comma_cache', HERE / 'stage_comma_cache.py')
tool = importlib.util.module_from_spec(spec)
spec.loader.exec_module(tool)

# The last argument is the remote command, as with sshd. Each line of `drops`
# ends one upload after that many bytes and reports a lost connection.
SSH = '''#!/bin/sh
for command; do :; done
echo "$command" | sed 's/.* stage //' >>@BOX@/calls
case $command in *" stage put "*)
  cut=$(sed -n 1p @BOX@/drops 2>/dev/null)
  if [ -n "$cut" ]; then
    sed -i 1d @BOX@/drops
    head -c "$cut" | sh -c "$command" >/dev/null
    exit 255
  fi;;
esac
exec sh -c "$command"
'''


class Stage(unittest.TestCase):
  def setUp(self):
    box = tempfile.TemporaryDirectory()
    self.addCleanup(box.cleanup)
    self.box = Path(box.name)
    self.root, self.repo, self.out = self.box / 'pull', self.box / 'repo', self.box / 'release'
    self.cache = self.root / 'cache'
    self.cache.mkdir(parents=True)
    self.repo.mkdir()
    self.out.mkdir()
    self.keys = {name: name.encode() * 3 for name in ('enabled', 'known_hosts', 'id_ed25519', 'receiver.py')}
    for name, data in self.keys.items():
      (self.root / name).write_bytes(data)
    names = 'grid8-timing.tar', 'nx4-parallax-px421402.tar.gz', 'nx4-noo-px421402.tar.gz'
    self.data = {name: bytes([i + 1]) * (300000 + i) for i, name in enumerate(names)}
    self.sha = {name: hashlib.sha256(data).hexdigest() for name, data in self.data.items()}
    self.release(self.data)
    ssh = self.box / 'ssh'
    ssh.write_text(SSH.replace('@BOX@', str(self.box)))
    ssh.chmod(0o755)
    self.comma = tool.Comma(str(ssh), 'comma4-test')
    for name, value in {'ROOT': self.root, 'REPO': self.repo, 'LOCK': self.box / 'lock', 'MARGIN': 0,
                        'CHUNK': 100000, 'WAIT': 0}.items():
      patch = mock.patch.object(tool, name, value if isinstance(value, int) else str(value))
      patch.start()
      self.addCleanup(patch.stop)

  def release(self, data):
    for name, value in data.items():
      (self.out / name).write_bytes(value)
    files = [{'name': name, 'size': len(value), 'sha256': hashlib.sha256(value).hexdigest()} for name, value in data.items()]
    raw = json.dumps({'target': 'nx4-jetson-grid8-v2', 'serial': 7, 'files': files}, separators=(',', ':'))
    (self.out / 'jetson-release.json').write_text(raw + '\n')
    (self.out / 'jetson-release.json.sig').write_text('ab' * 64 + '\n')
    (self.out / 'SHA256SUMS').write_text(''.join(f'{f["sha256"]}  {f["name"]}\n' for f in files))

  def stage(self, dry_run=False):
    out = io.StringIO()
    with contextlib.redirect_stdout(out):
      tool.stage(self.out, self.comma, dry_run)
    return out.getvalue()

  def calls(self, action):
    path = self.box / 'calls'
    return [line.split() for line in path.read_text().splitlines() if line.startswith(action)] if path.exists() else []

  def names(self):
    return {path.name for path in self.cache.iterdir()}

  def complete(self):
    self.assertEqual(self.names(), set(self.sha.values()))
    for name, data in self.data.items():
      path = self.cache / self.sha[name]
      self.assertEqual(path.read_bytes(), data)
      self.assertEqual(path.stat().st_mode & 0o7777, 0o600)
    self.assertEqual({p.name: p.read_bytes() for p in self.root.iterdir() if p.is_file()}, self.keys)

  def test_stores_three_private_files_once(self):
    text = self.stage()
    self.complete()
    self.assertIn('젯슨 배포 7번 파일 3개가 콤마4에 모두 있습니다.', text)
    before = len(self.calls('put'))
    inodes = {p.name: p.stat().st_ino for p in self.cache.iterdir()}
    self.assertEqual(self.stage().count('콤마4에 이미 있음(검증됨)'), 3)
    self.assertEqual(len(self.calls('put')), before)
    self.assertEqual({p.name: p.stat().st_ino for p in self.cache.iterdir()}, inodes)

  def test_dry_run_writes_nothing(self):
    self.assertIn('콤마4에 쓴 내용은 없습니다', self.stage(dry_run=True))
    self.assertEqual(self.names(), set())
    self.assertEqual([len(self.calls(a)) for a in ('state', 'put', 'finish')], [1, 0, 0])

  def test_a_wrong_pc_file_is_refused_before_a_connection(self):
    name = 'nx4-noo-px421402.tar.gz'
    for change in (self.data[name][:-1], b'x' + self.data[name][1:]):
      (self.out / name).write_bytes(change)
      with self.assertRaisesRegex(tool.Refused, 'PC 파일의 크기 또는 SHA-256'):
        self.stage()
    self.release(self.data)
    (self.out / 'SHA256SUMS').write_text(f'{"0" * 64}  {name}\n')
    with self.assertRaisesRegex(tool.Refused, 'SHA256SUMS'):
      self.stage()
    self.release(self.data)
    (self.out / 'jetson-release.json.sig').write_text('no')
    with self.assertRaisesRegex(tool.Refused, '서명'):
      self.stage()
    self.assertEqual(self.calls(''), [])

  def test_a_lost_connection_goes_on_from_the_received_bytes(self):
    (self.box / 'drops').write_text('70000\n0\n50000\n')
    self.stage()
    self.complete()
    offsets = [int(call[2]) for call in self.calls('put') if call[1] == self.sha['grid8-timing.tar']]
    self.assertEqual(offsets, [0, 70000, 70000, 120000, 220000])

  def test_a_part_continues_only_behind_the_same_bytes(self):
    names = list(self.data)
    parts = {name: self.cache / f'{self.sha[name]}.part' for name in names}
    parts[names[0]].write_bytes(self.data[names[0]][:123456])
    parts[names[1]].write_bytes(b'?' * 5000)
    parts[names[2]].write_bytes(self.data[names[2]])
    self.stage()
    self.complete()
    first = {name: next((int(c[2]) for c in self.calls('put') if c[1] == self.sha[name]), None) for name in names}
    self.assertEqual(list(first.values()), [123456, 0, None])

  def test_a_corrupt_stored_file_is_replaced(self):
    (self.cache / self.sha['grid8-timing.tar']).write_bytes(b'?' * len(self.data['grid8-timing.tar']))
    self.stage()
    self.complete()

  def test_the_comma_removes_an_upload_with_another_hash(self):
    sha, size = self.sha['grid8-timing.tar'], len(self.data['grid8-timing.tar'])
    part = self.cache / f'{sha}.part'
    part.write_bytes(b'?' * size)
    self.assertEqual(self.comma.one('finish', sha, size), 'BAD')
    self.assertEqual(self.names(), set())

  def test_space_lock_and_folder_are_checked(self):
    with mock.patch.object(tool, 'MARGIN', 1 << 60), self.assertRaisesRegex(tool.Refused, '저장 공간'):
      self.stage()
    with (self.box / 'lock').open('w') as lock:
      fcntl.flock(lock, fcntl.LOCK_EX)
      with self.assertRaisesRegex(tool.Refused, 'Git Pull 또는 빌드'):
        self.stage()
    self.assertEqual(self.names(), set())
    self.cache.rmdir()
    self.cache.symlink_to(self.repo)
    with self.assertRaisesRegex(tool.Refused, '최초 연동'):
      self.stage()
    self.assertEqual(list(self.repo.iterdir()), [])

  def test_says_whether_an_offline_pull_can_use_the_files(self):
    def git(*args):
      return subprocess.run(['git', '-C', self.repo, '-c', 'user.name=t', '-c', 'user.email=t@t', *args],
                            check=True, capture_output=True, text=True).stdout.strip()
    self.assertIn('아직 포함하지 않습니다', self.stage())
    git('init', '-q')
    listed = self.repo / tool.SPEC
    listed.parent.mkdir(parents=True)
    listed.write_bytes((self.out / 'jetson-release.json').read_bytes())
    Path(f'{listed}.sig').write_bytes((self.out / 'jetson-release.json.sig').read_bytes())
    git('add', '.')
    git('commit', '-qm', 'list')
    self.assertIn('Git Pull을 누를 때 인터넷 연결이 필요합니다', self.stage())
    (self.repo / tool.FEATURE).parent.mkdir(parents=True)
    (self.repo / tool.FEATURE).write_text('x')
    git('add', '.')
    git('commit', '-qm', 'feature')
    (self.repo / 'rust/.device-built').write_text(git('rev-parse', 'HEAD') + '\n')
    self.assertIn('인터넷이 없어도', self.stage())
    Path(f'{listed}.sig').write_text('cd' * 64)
    git('commit', '-qam', 'another signature')
    self.assertIn('아직 포함하지 않습니다', self.stage())


if __name__ == '__main__':
  unittest.main()
