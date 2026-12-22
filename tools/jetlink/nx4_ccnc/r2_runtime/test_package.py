"""WSL/Linux. Real v2 package loader, disposable key, no SSH, devices or installed paths."""
from hashlib import sha256
import json
from pathlib import Path
from types import SimpleNamespace as NS
import runpy
import sys
import unittest
from unittest.mock import Mock, patch

HERE = Path(__file__).resolve().parent
sys.path[:0] = [str(HERE), str(HERE.parent / 'pull_update'), str(HERE.parent / 'px_link')]
import build
import split
import test_receiver as receiver
import test_px_link as fixture
import packages as pkg
import parked

MANIFEST = runpy.run_path(str(HERE.parent / 'comma_pull/sign_release.py'))['manifest']
BODY = bytes(range(255)) * 521


class Package(receiver.Temporary):
  def setUp(self):
    super().setUp()
    self.plan = self.root / 'source'
    self.plan.write_bytes(BODY)
    self.digest = sha256(BODY).hexdigest()
    self.parts = split.split(self.plan, self.root, len(BODY), self.digest)
    self.dest = self.root / 'verified.plan'

  def assemble(self, digest=None):
    split.assemble(self.root, self.parts, self.dest, len(BODY), digest or self.digest)

  def test_split_and_reassemble(self):
    self.assertLessEqual((build.PLAN_SIZE + 1) // 2, split.LIMIT)
    self.assertGreater(build.PLAN_SIZE, split.LIMIT)
    self.assemble()
    self.assertEqual(self.dest.read_bytes(), BODY)
    with self.assertRaises(FileExistsError):
      self.assemble()

  def test_bad_part_or_final_hash_leaves_no_artifacts(self):
    before = set(self.root.iterdir())
    for part in self.parts:
      path = self.root / part['name']
      original = path.read_bytes()
      for bad in (original[:-1], original + b'x', b'x' + original[1:]):
        path.write_bytes(bad)
        with self.assertRaises(ValueError):
          self.assemble()
        self.assertEqual(before, set(self.root.iterdir()))
      path.write_bytes(original)
    with self.assertRaises(ValueError):
      self.assemble('0' * 64)
    self.assertEqual(before, set(self.root.iterdir()))

  def test_reordered_or_oversized(self):
    self.parts.reverse()
    with self.assertRaises(ValueError):
      self.assemble()
    with patch.object(split, 'LIMIT', 100), self.assertRaises(ValueError):
      split.split(self.plan, self.root, len(BODY), self.digest)

  def test_interrupt_during_write(self):
    with patch.object(split, 'copy_exact', side_effect=KeyboardInterrupt), self.assertRaises(KeyboardInterrupt):
      self.assemble()
    self.assertFalse(self.dest.exists())
    self.assertEqual(len(list(self.root.iterdir())), 3)

  def test_retrieval_requires_fresh_park_and_does_not_publish_partial_data(self):
    dest = self.root / 'unsigned'
    with (patch.object(parked.subprocess, 'run', side_effect=RuntimeError('not parked')) as run,
          self.assertRaises(RuntimeError)):
      parked.retrieve(dest, 3, 'ssh')
    self.assertEqual(run.call_count, 1)
    self.assertNotIn('jetson-ts', run.call_args.args[0])
    with patch.object(parked.subprocess, 'run') as run, self.assertRaises(ValueError):
      parked.retrieve(dest, 3, 'ssh')
    self.assertEqual(run.call_count, 3)
    self.assertFalse(dest.exists())

  def test_refuse_fake_plan_before_release(self):
    with self.assertRaises(ValueError):
      build.build(self.plan, self.root / 'output', 3)
    self.assertFalse((self.root / 'output').exists())
    (self.root / pkg.SELECTOR).write_bytes(b'test')
    with self.assertRaises(ValueError):
      MANIFEST(self.root, 3, split.VERSION)

  def installer(self):
    path = self.root / pkg.SELECTOR
    build.selector(path, self.parts)
    archive = path.read_bytes()
    first = dict(name=pkg.SELECTOR, size=len(archive), sha256=sha256(archive).hexdigest())
    raw = receiver.release_bytes(dict(target=pkg.TARGET, serial=3, files=[first, *self.parts]))
    sig = self.signer()(raw)
    release = pkg.signed(raw, sig, self.root)
    api = pkg.installer(archive, release, self.root / 'install')
    self.assertEqual(api.link.R2_PLAN, build.PLAN_SHA)
    self.assertEqual(api.link.R2_BYTES, build.PLAN_SIZE)
    self.assertEqual(api.link.R2_SPEC, build.R2.spec_sha)
    self.assertEqual(api.link.R2_MODEL, build.R2.spec['sha256'])
    self.assertEqual(api.link.R2_SIZE, build.R2.spec['nbytes'])
    self.assertNotEqual(api.link.R2, build.R2.profile)
    self.assertEqual(api.PARTS, self.parts)
    self.assertEqual(api.SPEC, build.R2.spec)
    self.assertNotEqual(api.link.PX421_STORE, api.link.STORE)
    return api

  def test_signed_installer_and_legacy_selector(self):
    api = self.installer()
    api.assemble(self.root, api.PARTS, self.dest, len(BODY), self.digest)
    self.assertEqual(self.dest.read_bytes(), BODY)
    old = self.root / 'old.tar'
    runpy.run_path(str(HERE.parent / 'package_selector.py'))['build'](old)
    self.assertEqual(sha256(old.read_bytes()).hexdigest(), json.loads(receiver.CANDIDATE.read_bytes())['files'][0]['sha256'])

  def test_signed_selector_qualified_hello(self):
    link = self.installer().link
    with patch.object(fixture, 'link', link), patch.dict(link.session_type.__globals__, validate=Mock()):
      cap = link.WIRE[link.R2]
      client = {'name': 'jetlinkd-rs', 'nonce': 'abc', link.READY: True, link.R2_KEY: link.R2_PLAN, cap: link.R2_SPEC}
      base = fixture.session()
      offer = base.handle(fixture.packet(client=client))
      self.assertEqual(offer[link.R2_KEY], link.R2_PLAN)
      self.assertEqual(offer[link.READY], [link.PX])
      self.assertEqual(link.available(), [link.PX, link.R2])
      with self.assertRaises(link.Switch) as switch:
        base.handle(fixture.choose(link.R2, client=client))
      self.assertEqual(switch.exception.args, (link.R2,))
      active = fixture.session(link.R2)
      reply = active.handle(fixture.packet(client=client))
      self.assertEqual(reply[cap], link.R2_SPEC)
      old_key = 'carrot_springbock_noo_v8_px420_bsd'
      self.assertNotIn(old_key, reply)
      engine = fixture.packet(fixture.Msg.ENGINE_REQ, sha256=link.R2_MODEL, nbytes=link.R2_SIZE)
      self.assertEqual(active.handle(engine), 'handled')
      wrong = fixture.packet(fixture.Msg.ENGINE_REQ, sha256=link.MODEL, nbytes=link.SIZE)
      self.assertEqual(active.handle(wrong), 'nx4_px_contract')
      for bad in ({cap: link.SPEC}, {old_key: link.SPEC}, {link.R2_KEY: '0' * 64}, {link.READY: False}):
        base = fixture.session()
        base.handle(fixture.packet(client=client | bad))
        self.assertEqual(base.handle(fixture.choose(link.R2, client=client | bad)), 'nx4_invalid_switch')
      old = fixture.session()
      legacy = {'name': 'jetlinkd-rs', 'nonce': 'abc', link.READY: True, old_key: link.SPEC}
      reply = old.handle(fixture.packet(client=legacy))
      self.assertNotIn(link.NOO, reply[link.READY])
      self.assertNotIn(link.R2_KEY, reply)
      self.assertEqual(old.handle(fixture.choose(link.NOO, client=legacy)), 'nx4_invalid_switch')
      with patch.dict(link.session_type.__globals__, validate=lambda m: link.require(m != link.R2, 'bad')):
        self.assertNotIn(link.R2_KEY, fixture.session().handle(fixture.packet(client=client)))

  def test_diagnostic_guard_cannot_be_selected_by_mixed_greetings(self):
    link = self.installer().link
    client = {'name': 'jetlinkd-rs', 'nonce': 'abc', link.READY: True, link.R2_KEY: link.R2_PLAN,
              link.WIRE[link.R2]: link.R2_SPEC}
    probe = client | {link.PROBE_KEY: True}
    with patch.object(fixture, 'link', link), patch.dict(link.session_type.__globals__, validate=Mock()):
      base = fixture.session()
      base.handle(fixture.packet(client=client))
      self.assertEqual(base.handle(fixture.choose(link.R2, client=probe)), 'nx4_invalid_switch')
      base.handle(fixture.packet(client=probe))
      with self.assertRaises(link.Switch) as switch:
        base.handle(fixture.choose(link.R2, client=probe))
      self.assertTrue(switch.exception.probe)
      with patch.dict(link.session_type.__globals__, R2_BENCH=True):
        with self.assertRaises(link.Switch) as stop:
          fixture.session(link.R2).handle(fixture.packet(client=client))
        self.assertEqual(stop.exception.args, ('base',))
        self.assertTrue(fixture.session(link.R2).handle(fixture.packet(client=probe))[link.PROBE_KEY])
      with patch('threading.Timer') as timer:
        link.arm_probe()
        self.assertEqual(timer.call_args.args[0], 120)
        timer.return_value.start.assert_called_once()

  def local_installer(self):
    api = self.installer()
    link = api.link
    store = self.root / 'nx4-grid8-r2'
    previous = self.root / 'nx4-grid8-px421'
    old = previous / link.NOO
    runtime = old / 'runtime'
    files = {'tools/jetlink/server.py': b'host', 'openpilot/selfdrive/modeld/parallax/heads/parallax_v4.npz': b'weights',
             link.LIB + '/turn.plan': b'turn', link.LIB + '/curb.plan': b'curb', 'SOURCE_COMMIT': b'source'}
    for name, data in files.items():
      path = runtime / name
      path.parent.mkdir(parents=True, exist_ok=True)
      path.write_bytes(data)
    manifest = old / 'nx4-manifest.json'
    manifest.write_text(json.dumps(dict(files=link.inventory(runtime))))
    link.MANIFESTS[link.NOO] = link.digest(manifest)
    for folder in (previous / link.PX, previous / 'ccnc_models', previous / 'cache', self.root / 'cache'):
      folder.mkdir()
      (folder / 'marker').write_bytes(b'preserved')
    (self.root / 'cache/last-loaded.json').write_text(json.dumps(dict(sha256=link.LS2)))
    server = self.root / 'server.py'
    target = b'/tools/nx4_grid8_r2_v1/server'
    server.write_bytes(api.previous_hook(target))
    addon = self.root / 'addon'

    def trusted(path):
      link.require(path.resolve(strict=True) == path and not path.is_symlink(), path)
      return path.stat()

    def settings(ns, func, **values):
      for key, value in values.items():
        setattr(ns, key, value)
        func.__globals__[key] = value

    settings(link, link.validate, STORE=store, DATA=self.root, HOST=self.root, PX421_STORE=previous,
             ADDON=addon, R2_BYTES=len(BODY), R2_PLAN=self.digest, trusted=trusted,
             check_gate=Mock(), check_runtime=Mock(), check_cache=Mock())
    settings(api.base, api.base.activate, SERVER=server, BACKUP=addon / 'server.py.original',
             MODULE=addon / 'nx4_px_link.py', stopped=Mock(return_value=77))
    settings(api, api.install, SERVER=server, stopped=api.base.stopped, verify_previous_addon=Mock(),
             entrypoint=lambda: (server.read_bytes(), b'original', target))
    self.replace(api.shutil, 'disk_usage', return_value=NS(free=4 << 30))
    self.replace(api.pwd, 'getpwnam', return_value=NS(pw_uid=3000, pw_gid=3000))
    self.replace(api.os, 'getgrouplist', return_value=[3000])
    probe = self.replace(api.subprocess, 'run')
    return api, old, probe

  def test_staged_store_published_only_after_successful_probe(self):
    api, old, probe = self.local_installer()
    link, store = api.link, api.link.STORE
    probe.side_effect = KeyboardInterrupt
    with self.assertRaises(KeyboardInterrupt):
      api.prepare(self.root, None, 77)
    self.assertTrue(old.is_dir())
    self.assertFalse(store.exists())
    self.assertFalse(list(self.root.glob('.nx4-r2-*')))
    probe.side_effect = None
    api.prepare(self.root, None, 77)
    self.assertEqual(probe.call_args.kwargs['user'], 3000)
    self.assertEqual(probe.call_args.args[0][-3].parent.parent, self.root)
    self.assertEqual(probe.call_args.args[0][-3].name, 'runtime')
    api.verify_profiles(store)
    self.assertEqual((store / link.R2_ENGINE).read_bytes(), BODY)
    (store / 'modules/r2_host.py').write_bytes(b'bad')
    with self.assertRaises(ValueError):
      api.verify_profiles(store)

  def test_standalone_runtime_checks_each_copy_and_excludes_split_engines(self):
    api, old, probe = self.local_installer()
    link = api.link
    source = old / 'runtime/tools/jetlink/server.py'
    source.write_bytes(b'bad')
    with self.assertRaisesRegex(ValueError, 'PX420 host changed'):
      api.prepare(self.root, None, 77)
    probe.assert_not_called()
    source.write_bytes(b'host')
    api.prepare(self.root, None, 77)
    self.assertTrue(old.is_dir())
    runtime = link.STORE / 'runtime'
    for name in ('turn.plan', 'curb.plan'):
      self.assertFalse((runtime / link.LIB / name).exists())
      self.assertTrue((old / 'runtime' / link.LIB / name).exists())
    self.assertEqual((runtime / 'openpilot/selfdrive/modeld/parallax/heads/parallax_v4.npz').read_bytes(), b'weights')
    self.assertNotEqual(source.stat().st_ino, (runtime / 'tools/jetlink/server.py').stat().st_ino)
    link.check_cache.reset_mock()
    link.check_runtime.reset_mock()
    link.validate(link.R2, full=True)
    link.check_cache.assert_not_called()
    link.check_runtime.assert_not_called()
    (runtime / 'tools/jetlink/server.py').write_bytes(b'evil')
    for full in (False, True):
      with self.assertRaisesRegex(ValueError, 'r2 runtime changed'):
        link.validate(link.R2, full=full)

  def test_commit_then_retire_live_repeat_and_rollback_without_split(self):
    api, old, _ = self.local_installer()
    link = api.link
    api.prepare(self.root, None, 77)
    api.install('check', 77)
    self.assertTrue(old.is_dir())
    previous, _, target = api.entrypoint()
    activate = api.base.activate

    def commit(*args):
      self.assertTrue(old.is_dir())
      activate(*args)
      self.assertTrue(old.is_dir())
      self.assertEqual(api.SERVER.read_bytes(), target)

    with patch.object(api.base, 'activate', side_effect=commit) as activation:
      api.install('install', 77)
      activation.assert_called_once()
    self.assertFalse(old.exists())
    # Emulate the deployed receiver dropping its private scratch after commit.
    api.shutil.rmtree(api.RETIRED)
    for full in (False, True):
      with patch.object(receiver.rx, 'running'):
        receiver.rx.live(api, full)
    api.install('check', 77)
    api.install('install', 77)
    self.assertEqual(link.available(), [link.PX, link.R2])
    api.install('rollback-421', 77)
    api.install('rollback-421', 77)
    self.assertEqual(api.SERVER.read_bytes(), previous)
    api.install('install', 77)
    self.assertEqual(api.SERVER.read_bytes(), target)
    self.assertFalse(old.exists())
    for root in (old.parent / link.PX, old.parent / 'ccnc_models', old.parent / 'cache', self.root / 'cache'):
      self.assertEqual((root / 'marker').read_bytes(), b'preserved')

  def test_interrupted_activation_and_late_receipt_failure_preserve_split_for_retry(self):
    api, old, _ = self.local_installer()
    api.prepare(self.root, None, 77)
    previous = api.SERVER.read_bytes()
    marker = old / 'runtime/tools/jetlink/server.py'
    identity = api.link.mark(marker)
    with patch.dict(api.install.__globals__, verify_addon=Mock(side_effect=[None, KeyboardInterrupt])):
      with self.assertRaises(KeyboardInterrupt):
        api.install('install', 77)
    self.assertEqual(api.SERVER.read_bytes(), previous)
    self.assertEqual(api.link.mark(marker), identity)
    rx = receiver.rx
    for name in ('save_timing', 'running', 'service', 'usb_route'):
      self.replace(rx, name)
    for start_fails in (True, False):
      rx.service.side_effect = [None, RuntimeError('start'), None, None] if start_fails else None
      with receiver.channel([b'PARKED\n', b'PARKED\n']) as (wire, _), self.assertRaises(RuntimeError):
        rx.apply(api, self.root, '192.168.60.34', wire, Mock(side_effect=RuntimeError('receipt')))
      self.assertEqual(api.SERVER.read_bytes(), previous)
      self.assertEqual(api.link.mark(marker), identity)
      self.assertFalse(api.RETIRED.exists())

  def test_retirement_refuses_symlink_or_noncanonical_store(self):
    api, old, _ = self.local_installer()
    api.prepare(self.root, None, 77)
    old.rename(old.with_name('unrelated'))
    old.symlink_to(old.parent / api.link.PX)
    with self.assertRaises(ValueError):
      api.install('install', 77)
    self.assertTrue(old.is_symlink())
    self.assertEqual((old / 'marker').read_bytes(), b'preserved')
    with patch.object(api.link, 'NOO', api.link.PX), self.assertRaisesRegex(ValueError, 'retirement path'):
      api.install('install', 77)

  def test_interrupted_activation_restores_real_previous_file(self):
    api = self.installer()
    server = self.root / 'server.py'
    server.write_bytes(b'previous')
    with (patch.dict(api.base.activate.__globals__, SERVER=server, stopped=Mock()),
          patch.object(api.link, 'check_gate'), self.assertRaises(KeyboardInterrupt)):
      api.base.activate(1, b'previous', b'r2', Mock(side_effect=KeyboardInterrupt))
    self.assertEqual(server.read_bytes(), b'previous')

  def test_receiver_restarts_old_service_on_transmission_and_commit_failure(self):
    scenario = receiver.Update()
    scenario.setUp()
    self.addCleanup(scenario.doCleanups)
    path = self.root / self.parts[1]['name']
    path.write_bytes(path.read_bytes()[:-1])
    scenario.api.prepare.side_effect = lambda *_: self.assemble()
    with self.assertRaises(ValueError):
      scenario.apply()
    self.assertEqual(scenario.api.SERVER.read_bytes(), b'previous')
    self.assertEqual(scenario.operations(), ['stop', 'start'])
    scenario.api.prepare.side_effect = None
    scenario.commit.side_effect = KeyboardInterrupt
    with self.assertRaises(KeyboardInterrupt):
      scenario.apply()
    self.assertEqual(scenario.api.SERVER.read_bytes(), b'previous')
    self.assertEqual(scenario.operations()[-4:], ['stop', 'start', 'stop', 'start'])


if __name__ == '__main__':
  unittest.main()
