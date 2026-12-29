"""WSL/Linux. Real v2 package loader, disposable key, no SSH, devices or installed paths."""
from hashlib import sha256
import json
import os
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
import px4214

MANIFEST = runpy.run_path(str(HERE.parent / 'comma_pull/sign_release.py'))['manifest']
BODY = bytes(range(255)) * 521
WEIGHTS = b'new weights'
PINNED = len(WEIGHTS), sha256(WEIGHTS).hexdigest()
PARALLAX = 'openpilot/selfdrive/modeld/parallax/'
HEADS = PARALLAX + 'heads/'
SERIAL2, SERIAL3 = 'nx4-grid8-px421/springbock_noo_v8', 'nx4-grid8-r2'
SERIAL4, SERIAL5, SERIAL6 = 'nx4-grid8-px429', 'nx4-grid8-px4211', 'nx4-grid8-px4212'
SERIAL7, SERIAL8 = 'nx4-grid8-px4214', 'nx4-grid8-px4214-diag2'
SERIAL9 = 'nx4-grid8-px4214-stall1'


class Package(receiver.Temporary):
  def setUp(self):
    super().setUp()
    self.plan = self.root / 'source'
    self.plan.write_bytes(BODY)
    self.digest = sha256(BODY).hexdigest()
    self.parts = split.split(self.plan, self.root, len(BODY), self.digest, WEIGHTS)
    self.dest = self.root / 'verified.plan'

  def assemble(self, digest=None, weights=PINNED):
    return split.assemble(self.root, self.parts, self.dest, len(BODY), digest or self.digest, weights)

  def test_split_and_reassemble(self):
    self.assertLess((build.PLAN_SIZE + 1) // 2 + px4214.WEIGHTS[0], 400_000_000)
    self.assertGreater(build.PLAN_SIZE, split.LIMIT)
    self.assertEqual(self.assemble(), WEIGHTS)
    self.assertEqual(self.dest.read_bytes(), BODY)
    with self.assertRaises(FileExistsError):
      self.assemble()

  def test_bad_part_or_final_hash_leaves_no_artifacts(self):
    before = set(self.root.iterdir())
    for part in self.parts:
      path = self.root / part['name']
      original = path.read_bytes()
      for bad in (original[:-1], original + b'x', b'x' + original[1:], original[:-1] + b'x'):
        path.write_bytes(bad)
        with self.assertRaises(ValueError):
          self.assemble()
        self.assertEqual(before, set(self.root.iterdir()))
      path.write_bytes(original)
    for wrong in (dict(digest='0' * 64), dict(weights=(PINNED[0], '0' * 64)), dict(weights=(PINNED[0] - 1, PINNED[1]))):
      with self.assertRaises(ValueError):
        self.assemble(**wrong)
      self.assertEqual(before, set(self.root.iterdir()))

  def test_reordered_or_oversized(self):
    self.parts.reverse()
    with self.assertRaises(ValueError):
      self.assemble()
    with patch.object(split, 'LIMIT', 100), self.assertRaises(ValueError):
      split.split(self.plan, self.root, len(BODY), self.digest, WEIGHTS)

  def test_interrupt_during_write(self):
    with patch.object(split, 'copy_exact', side_effect=KeyboardInterrupt), self.assertRaises(KeyboardInterrupt):
      self.assemble()
    self.assertFalse(self.dest.exists())
    self.assertEqual(len(list(self.root.iterdir())), 3)

  def test_retrieval_requires_fresh_park_and_does_not_publish_partial_data(self):
    dest = self.root / 'unsigned'
    with (patch.object(parked.subprocess, 'run', side_effect=RuntimeError('not parked')) as run,
          self.assertRaises(RuntimeError)):
      parked.retrieve(self.plan, dest, 7, 'ssh')
    self.assertEqual(run.call_count, 1)
    self.assertNotIn('jetson-ts', run.call_args.args[0])
    with patch.object(parked.subprocess, 'run') as run, self.assertRaises(ValueError):
      parked.retrieve(self.plan, dest, 7, 'ssh')
    self.assertEqual(run.call_count, 3)
    self.assertFalse(dest.exists())

  def test_refuse_fake_plan_or_weights_before_release(self):
    weights = self.root / 'weights'
    weights.write_bytes(WEIGHTS)
    with self.assertRaisesRegex(ValueError, 'PX4214 weights'):
      build.build(self.plan, weights, self.root / 'output', 10)
    with patch.object(px4214, 'WEIGHTS', PINNED):
      with self.assertRaisesRegex(ValueError, 'serial'):
        build.build(self.plan, weights, self.root / 'output', 9)
      with self.assertRaisesRegex(ValueError, 'plan size'):
        build.build(self.plan, weights, self.root / 'output', 10)
    self.assertFalse((self.root / 'output').exists())
    (self.root / pkg.SELECTOR).write_bytes(b'test')
    for serial in (6, 9):
      with self.assertRaisesRegex(ValueError, 'part size or release serial'):
        MANIFEST(self.root, serial, split.VERSION)

  def installer(self):
    path = self.root / pkg.SELECTOR
    build.selector(path, self.parts)
    archive = path.read_bytes()
    first = dict(name=pkg.SELECTOR, size=len(archive), sha256=sha256(archive).hexdigest())
    raw = receiver.release_bytes(dict(target=pkg.TARGET, serial=10, files=[first, *self.parts]))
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
    self.assertLessEqual({'r2_host.py', 'r2_diag.py'}, set(api.link.MODULE_HASHES))
    # The deployed receiver refuses to replace the active store or add-on.
    self.assertEqual(api.link.STORE, pkg.DATA / 'nx4-grid8-px4214-boot1')
    self.assertEqual(api.link.ADDON.name, 'nx4_grid8_px4214_boot1_v1')
    self.assertNotIn(api.link.STORE, (api.link.PX421_STORE, *(pkg.DATA / s for s in (SERIAL3, SERIAL4, SERIAL5, SERIAL6, SERIAL7, SERIAL8, SERIAL9))))
    self.assertNotIn(api.link.ADDON, api.SELECTORS)
    self.assertEqual(api.SELECTORS.keys(), {api.OLD, api.FIRST_R2, api.PX429, api.PX4211, api.PX4212, api.PX4214, api.PX4214_DIAG2, api.PX4214_STALL1})
    target = b'/' + api.link.ADDON.name.encode() + b'/'
    self.assertEqual(api.previous_hook(target), b'/nx4_grid8_px4214_stall1_v1/')
    self.assertEqual(api.WEIGHTS, px4214.WEIGHTS)
    self.assertEqual(api.link.OVERLAY, px4214.HASHES)
    self.assertEqual(api.link.OVERLAY.keys(), {*api.EDITS, *api.RECORDS, *api.ADDED, api.WEIGHTS_FILE})
    self.assertEqual(api.link.ADDED, sorted(api.ADDED))
    return api

  def test_signed_installer_and_legacy_selector(self):
    api = self.installer()
    api.assemble(self.root, api.PARTS, self.dest, len(BODY), self.digest, PINNED)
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
      old_key = 'carrot_springbock_noo_v8_r2_px420_bsd'
      self.assertNotIn(old_key, reply)
      engine = fixture.packet(fixture.Msg.ENGINE_REQ, sha256=link.R2_MODEL, nbytes=link.R2_SIZE)
      self.assertEqual(active.handle(engine), 'handled')
      wrong = fixture.packet(fixture.Msg.ENGINE_REQ, sha256=link.MODEL, nbytes=link.SIZE)
      self.assertEqual(active.handle(wrong), 'nx4_px_contract')
      for bad in ({cap: link.SPEC}, {old_key: link.SPEC}, {link.R2_KEY: '0' * 64}, {link.READY: False}):
        base = fixture.session()
        base.handle(fixture.packet(client=client | bad))
        self.assertEqual(base.handle(fixture.choose(link.R2, client=client | bad)), 'nx4_invalid_switch')
      split_key = 'carrot_springbock_noo_v8_px420_bsd'
      old = fixture.session()
      legacy = {'name': 'jetlinkd-rs', 'nonce': 'abc', link.READY: True, split_key: link.SPEC}
      reply = old.handle(fixture.packet(client=legacy))
      self.assertNotIn(link.NOO, reply[link.READY])
      self.assertNotIn(link.R2_KEY, reply)
      self.assertEqual(old.handle(fixture.choose(link.NOO, client=legacy)), 'nx4_invalid_switch')
      with patch.dict(link.session_type.__globals__, validate=lambda m: link.require(m != link.R2, 'bad')):
        self.assertNotIn(link.R2_KEY, fixture.session().handle(fixture.packet(client=client)))

  def test_r2_session_shares_the_selector_timing_module(self):
    link = self.installer().link
    graph = self.root / link.GRAPH
    graph.parent.mkdir(parents=True)
    graph.write_text('{}')
    host, spec, timing = NS(session_type=Mock()), NS(ModelSpec=NS(from_dict=dict)), object()
    with (patch.dict(sys.modules, {'jetlink': NS(spec=spec), 'jetlink.spec': spec, 'r2_host': host}),
          patch.object(sys, 'path', list(sys.path)), patch.dict(link.r2_types.__globals__, load_timing=lambda: timing)):
      link.r2_types(NS(EngineHost=object), 'parent', 'protocol', self.root)
    host.session_type.assert_called_once_with('parent', 'protocol', timing)

  def test_px4214_hello_and_older_comma_only_returns_to_ls2(self):
    link = self.installer().link
    self.assertEqual(link.WIRE, {link.PX: 'carrot_parallax_v4214_bsd', link.R2: 'carrot_springbock_noo_v8_r2_px4214_bsd'})
    who = {'name': 'jetlinkd-rs', 'nonce': 'abc'}
    with patch.object(fixture, 'link', link), patch.dict(link.session_type.__globals__, validate=Mock()):
      client = who | {link.READY: True, link.WIRE[link.PX]: link.SPEC}
      base = fixture.session()
      self.assertEqual(base.handle(fixture.packet(client=client))[link.READY], [link.PX])
      with self.assertRaises(link.Switch) as switch:
        base.handle(fixture.choose(link.PX, client=client))
      self.assertEqual(switch.exception.args, (link.PX,))
      engine = fixture.packet(fixture.Msg.ENGINE_REQ, 2, sha256=link.MODEL, nbytes=link.SIZE)
      active = fixture.session(link.PX)
      self.assertEqual(active.handle(fixture.packet(client=client))[link.WIRE[link.PX]], link.SPEC)
      self.assertEqual(active.handle(engine), 'handled')
      old_px = {link.READY_421: True, 'carrot_parallax_v421_bsd': link.SPEC}
      old_r2 = {link.READY_421: True, link.R2_KEY: link.R2_PLAN, 'carrot_springbock_noo_v8_r2_px420_bsd': link.R2_SPEC}
      old_noo = {'carrot_springbock_noo_v8_px420_bsd': link.SPEC}
      px429 = {link.READY_429: True, link.R2_KEY: link.R2_PLAN}
      old_px429 = px429 | {'carrot_parallax_v429_bsd': link.SPEC}
      old_r2_429 = px429 | {'carrot_springbock_noo_v8_r2_px429_bsd': link.R2_SPEC}
      px4211 = {link.READY_4211: True, link.R2_KEY: link.R2_PLAN}
      old_px4211 = px4211 | {'carrot_parallax_v4211_bsd': link.SPEC}
      old_r2_4211 = px4211 | {'carrot_springbock_noo_v8_r2_px4211_bsd': link.R2_SPEC}
      px4212 = {link.READY_4212: True, link.R2_KEY: link.R2_PLAN}
      old_px4212 = px4212 | {'carrot_parallax_v4212_bsd': link.SPEC}
      old_r2_4212 = px4212 | {'carrot_springbock_noo_v8_r2_px4212_bsd': link.R2_SPEC}
      for old in (old_px, old_r2, old_noo, old_px429, old_r2_429, old_px4211, old_r2_4211, old_px4212, old_r2_4212,
                  {link.READY_421: True, link.WIRE[link.PX]: link.SPEC}, px429 | {link.WIRE[link.PX]: link.SPEC},
                  px4211 | {link.WIRE[link.PX]: link.SPEC}, px4211 | {link.WIRE[link.R2]: link.R2_SPEC},
                  px4212 | {link.WIRE[link.PX]: link.SPEC}, px4212 | {link.WIRE[link.R2]: link.R2_SPEC},
                  {link.READY: True, 'carrot_parallax_v421_bsd': link.SPEC},
                  {link.READY: True, 'carrot_parallax_v429_bsd': link.SPEC},
                  {link.READY: True, 'carrot_parallax_v4211_bsd': link.SPEC},
                  {link.READY: True, 'carrot_parallax_v4212_bsd': link.SPEC}):
        old = who | old
        inventories = link.READY, link.READY_4212, link.READY_4211, link.READY_429, link.READY_421
        key = next((k for k in inventories if k in old), link.READY_420)
        for mode in ('base', link.PX, link.R2):
          s = fixture.session(mode)
          if mode == link.R2:  # No matching r2 offer, so the r2 host itself hands over to LS2.
            with self.assertRaises(link.Switch) as switch:
              s.handle(fixture.packet(client=old))
            self.assertEqual(switch.exception.args, ('base',))
            continue
          reply = s.handle(fixture.packet(client=old))
          self.assertEqual(reply[link.CAP], mode)
          self.assertEqual(reply[key], [link.PX] if key == link.READY else [])
          self.assertFalse(any(k.startswith(link.POLICY_PREFIXES) for k in reply))
          self.assertNotIn(link.R2_KEY, reply)
          for target in {link.PX, link.R2} - {mode}:
            self.assertEqual(s.handle(fixture.choose(target, client=old)), 'nx4_invalid_switch')
            s.handle(fixture.packet(client=old))
          if mode != 'base':
            self.assertEqual(s.handle(engine), 'nx4_px_contract')
            s.handle(fixture.packet(client=old))
            with self.assertRaises(link.Switch) as switch:
              s.handle(fixture.choose('base', client=old))
            self.assertEqual(switch.exception.args, ('base',))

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

  def local_installer(self, start=SERIAL9):
    api = self.installer()
    link = api.link
    store = self.root / 'nx4-grid8-px4214-boot1'
    previous = self.root / 'nx4-grid8-px421'
    source = previous / link.PX
    runtime = source / 'runtime'
    files = {'tools/jetlink/server.py': b'host', HEADS + 'parallax_v4.npz': b'weights', HEADS + 'parallax_v4.json': b'record',
             HEADS + 'v4.py': b'NAME = "V4.2.1"', 'SOURCE_COMMIT': b'source', 'tools/jetlink/updater': b'unused'}
    for name, data in files.items():
      path = runtime / name
      path.parent.mkdir(parents=True, exist_ok=True)
      path.write_bytes(data)
    manifest = source / 'nx4-manifest.json'
    manifest.write_text(json.dumps(dict(files=link.inventory(runtime))))
    link.MANIFESTS[link.PX] = link.digest(manifest)
    old = self.root / start
    index = {SERIAL2: 'nx4-manifest.json', SERIAL3: 'px420-source.json'}.get(start, 'px421-source.json')
    names = [index, 'runtime'] + ([] if start == SERIAL2 else ['cache', 'modules', 'prepared.json'])
    for name in names:
      (old / name).mkdir(parents=True)
      (old / name / 'marker').write_bytes(b'old')
    for folder in (previous / 'ccnc_models', previous / 'cache', self.root / 'cache'):
      folder.mkdir()
      (folder / 'marker').write_bytes(b'preserved')
    (self.root / 'cache/last-loaded.json').write_text(json.dumps(dict(sha256=link.LS2)))
    server = self.root / 'server.py'
    target = b'/tools/nx4_grid8_px4214_boot1_v1/server'
    server.write_bytes(api.hook(target, {SERIAL2: api.OLD, SERIAL3: api.FIRST_R2, SERIAL4: api.PX429, SERIAL5: api.PX4211,
                                         SERIAL6: api.PX4212, SERIAL7: api.PX4214, SERIAL8: api.PX4214_DIAG2,
                                         SERIAL9: api.PX4214_STALL1}[start]))

    def trusted(path):
      link.require(path.resolve(strict=True) == path and not path.is_symlink(), path)
      return path.stat()

    def settings(ns, func, **values):
      for key, value in values.items():
        setattr(ns, key, value)
        func.__globals__[key] = value

    edits, records = {HEADS + 'v4.py': [('V4.2.1', 'V4.2.14')]}, {HEADS + 'parallax_v4.json': b'new record'}
    added = {PARALLAX + 'mapinput.py': b'new module'}
    overlay = {HEADS + 'v4.py': b'NAME = "V4.2.14"', **records, **added, HEADS + 'parallax_v4.npz': WEIGHTS}
    addon = self.root / link.ADDON.name
    settings(link, link.validate, STORE=store, DATA=self.root, HOST=self.root, PX421_STORE=previous,
             ADDON=addon, R2_BYTES=len(BODY), R2_PLAN=self.digest, trusted=trusted, check_gate=Mock(),
             check_runtime=Mock(), check_cache=Mock(), ADDED=sorted(added),
             OVERLAY={k: sha256(v).hexdigest() for k, v in overlay.items()})
    settings(api.base, api.base.activate, SERVER=server, BACKUP=addon / 'server.py.original',
             MODULE=addon / 'nx4_px_link.py', stopped=Mock(return_value=77))
    settings(api, api.install, SERVER=server, stopped=api.base.stopped, verify_previous_addon=Mock(),
             WEIGHTS=PINNED, EDITS=edits, RECORDS=records, ADDED=added, entrypoint=lambda: (server.read_bytes(), b'original', target))
    self.replace(api.shutil, 'disk_usage', return_value=NS(free=4 << 30))
    self.replace(api.pwd, 'getpwnam', return_value=NS(pw_uid=3000, pw_gid=3000))
    self.replace(api.os, 'chown')
    self.replace(api.os, 'getgrouplist', return_value=[3000])
    probe = self.replace(api.subprocess, 'run')
    return api, old, probe

  def boot_fixture(self):
    api, _, _ = self.local_installer()
    link = api.link
    api.prepare(self.root, None, 77)
    api.install('install', 77)
    boot = self.root / 'boot-id'
    boot.write_text('first')
    api.pwd.getpwnam.return_value = NS(pw_uid=os.getuid(), pw_gid=os.getgid())
    state = link.validate.__globals__
    state.update(BOOT_ID=boot, activation=lambda: 'activation', COLD=False, boot_health=Mock())
    if not os.getuid():  # root fixtures cannot be the service account
      state['boot_dir'] = lambda: link.STORE / 'resume'
    directory = state['boot_dir']()
    self.assertEqual((link.STORE / 'boot.key').stat().st_mode & 0o777, 0o440)
    self.assertEqual(directory.stat().st_mode & 0o777, 0o700)
    (link.PX421_STORE / 'prepared.json').write_text(json.dumps({'sha256': self.digest}))
    return link, state, boot, directory

  def test_approved_cold_boot_skips_ls2_and_requires_complete_handshake_to_rearm(self):
    link, state, boot, directory = self.boot_fixture()
    choice, nonce = '3' * 64, '1' * 32
    health = {'carrot_health': {'severity': 'ok', 'storage_mode': 'protected', 'age_s': .1}}
    for mode in (link.R2, link.PX):
      state['COLD'] = False
      boot.write_text('first')
      sha = link.R2_MODEL if mode == link.R2 else link.MODEL
      key = link.boot_key(mode, choice)
      session = NS(_usb2=lambda: True, _nx4_policy=True, _parallax_negotiated=True, _forecast_ok=True,
                   frames=36, _ccnc=object(), _nonce=nonce, request=NS(sha256=sha),
                   host=NS(status=lambda *a: {'state': 'ready'}, loaded_sha=lambda: sha),
                   telemetry=NS(read=lambda: health))
      arm = dict(action='arm', choice=choice, proof=link.proof(key, 'arm', nonce))
      self.assertNotIn('proof', link.boot_offer(mode, nonce))
      self.assertNotIn(link.BOOT, link.boot_state(session, mode, arm))
      session.frames = 37
      self.assertNotIn(link.BOOT, link.boot_state(session, mode, arm | {'proof': '0' * 64}))
      self.assertFalse((directory / 'approved').exists())
      self.assertEqual(link.boot_state(session, mode, arm)[link.BOOT], link.proof(key, 'arm-ok', nonce))
      self.assertFalse(link.boot_offer(mode, nonce)['cold'])
      with patch.object(os, 'execv', side_effect=SystemExit) as execute:
        link.resume_once()
        execute.assert_not_called()
        self.assertFalse(any(directory.iterdir()))
        session.frames = 38  # one cold retry in P
        self.assertIn(link.BOOT, link.boot_state(session, mode, arm))
        session.frames = 37
        boot.write_text('second')
        server = NS(main=Mock())
        with patch.dict(sys.modules, {'jetlink.transport.usbbulk': NS(UsbBulkTransport=fixture.Usb)}), \
             patch.object(sys, 'argv', ['server', *link.BASE_ARGS]), self.assertRaises(SystemExit):
          link.attach(server, fixture.Session, NS(Msg=fixture.Msg))
        self.assertEqual(execute.call_args.args[1][-1], mode)
        server.main.assert_not_called()
        self.assertTrue((directory / 'attempt').exists())
        self.assertFalse((directory / 'approved').exists())
        link.resume_once()  # service crash must not re-exec
        execute.assert_called_once()
      state['COLD'] = True
      offer = link.boot_offer(mode, nonce)
      self.assertEqual(offer, dict(cold=True, plan=self.digest, proof=link.proof(key, 'cold', nonce)))
      resume = dict(action='resume', choice=choice, proof=link.proof(key, 'resume', nonce))
      health['carrot_health']['thermal_severity'] = 'error'
      self.assertNotIn(link.BOOT, link.boot_state(session, mode, resume))
      self.assertFalse((directory / 'approved').exists())
      health['carrot_health']['thermal_severity'] = 'ok'
      self.assertIn(link.BOOT, link.boot_state(session, mode, resume))
      self.assertEqual(link.current_marker(mode)['boot'], 'second')
      self.assertFalse((directory / 'attempt').exists())
      self.assertEqual(link.serve(NS(main=Mock(side_effect=link.Switch('base')))), 0)
      self.assertFalse(any(directory.iterdir()))

  def test_damaged_unapproved_stale_or_faulted_resume_falls_back_once(self):
    link, state, boot, directory = self.boot_fixture()
    for case in ('absent', 'invalid', 'other', 'symlink', 'rights', 'activation', 'thermal', 'update', 'exec', 'plan'):
      with self.subTest(case=case), patch.object(os, 'execv', side_effect=OSError) as execute:
        boot.write_text('first')
        if case != 'absent':
          link.store_marker(link.R2, '2' * 64)
        saved = directory / 'approved'
        boot.write_text('next')
        if case == 'invalid':
          saved.write_bytes(b'bad')
        elif case == 'other':
          saved.write_text(json.dumps(dict(json.loads(saved.read_bytes()), mode=link.PX)))
        elif case == 'symlink':
          saved.unlink()
          saved.symlink_to(boot)
        elif case == 'rights':
          saved.chmod(0o644)
        elif case == 'activation':
          state['activation'] = lambda: 'other'
        elif case == 'thermal':
          state['boot_health'].side_effect = ValueError('thermal')
        elif case == 'update':
          link.check_gate.side_effect = ValueError('update pending')
        elif case == 'plan':
          (link.STORE / link.R2_ENGINE).write_bytes(b'changed')
        link.resume_once()
        link.resume_once()
        self.assertEqual(execute.call_count, int(case == 'exec'))
        self.assertFalse(any(directory.iterdir()))
        self.assertNotIn(link.AUTO, os.environ)
        state['boot_health'].side_effect = link.check_gate.side_effect = None

  def test_plan_snapshot_used_once_no_rehash_on_hello_or_engine_request(self):
    link, _, _, _ = self.boot_fixture()
    path = link.STORE / link.R2_ENGINE
    client = {'name': 'jetlinkd-rs', 'nonce': 'a' * 32, link.READY: True, link.BOOT: True,
              link.R2_KEY: link.R2_PLAN, link.WIRE[link.R2]: link.R2_SPEC}
    with patch.object(fixture, 'link', link), patch.object(os, 'open', wraps=os.open) as opened, \
         patch.dict(link.validate.__globals__, digest=Mock(wraps=link.digest)) as state:
      snap = link.VerifiedPlan(link.R2)
      snap.verified()
      self.assertEqual(snap.consume(), BODY)
      with self.assertRaises(ValueError):
        snap.consume()
      session = fixture.session(link.R2)
      self.assertEqual(session.handle(fixture.packet(client=client))[link.BOOT], {'plan': self.digest})
      req = fixture.packet(fixture.Msg.ENGINE_REQ, sha256=link.R2_MODEL, nbytes=link.R2_SIZE)
      self.assertEqual(session.handle(req), 'handled')
      self.assertEqual(sum(c.args[0] == path for c in opened.call_args_list), 1)
      self.assertFalse(any(c.args[0] == path for c in state['digest'].call_args_list))
      snap = link.VerifiedPlan(link.R2)
      snap.verified()
      path.write_bytes(b'X' + BODY[1:])
      with self.assertRaises(ValueError):
        snap.consume()
      with self.assertRaises(ValueError):
        link.VerifiedPlan(link.R2).verified()
      self.assertEqual(session.handle(req), 'nx4_unavailable')

  def test_pair_requires_exact_installed_signature_full_live_check_and_fresh_park(self):
    api = self.installer()
    raw = (self.root / 'unsigned').read_bytes()
    sig = (self.root / 'signature').read_bytes().hex().encode()
    receipt = self.root / 'installed'
    receipt.write_bytes(raw + b'\n' + sig + b'\n' + (self.root / pkg.SELECTOR).read_bytes())
    self.replace(pkg, 'RECEIPT', receipt)
    self.replace(pkg, 'installer', return_value=api)
    self.replace(api, 'maintenance', receiver.nullcontext)
    self.replace(api.link, 'check_gate')
    self.replace(receiver.rx, 'running')
    self.replace(receiver.rx, 'usb_route')
    service = self.replace(receiver.rx, 'service')
    live = self.replace(receiver.rx, 'live')
    issue = self.replace(api.link, 'boot_key', return_value=b'x' * 32)
    prefix = b'\n'.join([raw, sig, api.link.R2.encode(), api.link.R2_PLAN.encode(), b'1' * 64, b''])
    for bad in (prefix.replace(sig, b'0' * 128), prefix.replace(api.link.R2_PLAN.encode(), b'0' * 64), prefix):
      with receiver.channel([b'OTHER\n'], prefix=bad) as (wire, seen), self.assertRaises(pkg.Refused):
        receiver.rx.receive(receiver.rx.PAIR, '', wire, self.root)
    issue.assert_not_called()
    live.reset_mock()
    with receiver.channel([b'PARKED\n'], prefix=prefix) as (wire, seen):
      self.assertEqual(receiver.rx.receive(receiver.rx.PAIR, '', wire, self.root), 'PAIRED ' + '78' * 32)
    self.assertEqual(seen, [b'PARKED?\n'])
    live.assert_called_once_with(api, True)
    service.assert_not_called()
    issue.assert_called_once_with(api.link.R2, '1' * 64)

  def preserved(self, api):
    previous = api.link.PX421_STORE
    self.assertEqual((previous / api.link.PX / 'runtime' / HEADS / 'parallax_v4.npz').read_bytes(), b'weights')
    for root in (previous / 'ccnc_models', previous / 'cache', self.root / 'cache'):
      self.assertEqual((root / 'marker').read_bytes(), b'preserved')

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

  def test_corrupt_parts_or_low_space_publish_nothing(self):
    api, old, probe = self.local_installer()
    before = api.SERVER.read_bytes()
    path = self.root / self.parts[1]['name']
    original = path.read_bytes()
    path.write_bytes(original[:-1] + b'x')
    with self.assertRaisesRegex(ValueError, 'part SHA-256'):
      api.prepare(self.root, None, 77)
    path.write_bytes(original)
    with patch.dict(api.install.__globals__, WEIGHTS=(PINNED[0], '0' * 64)), self.assertRaisesRegex(ValueError, 'PX weights'):
      api.prepare(self.root, None, 77)
    with patch.object(api.shutil, 'disk_usage', return_value=NS(free=2 << 30)), self.assertRaisesRegex(ValueError, 'space'):
      api.prepare(self.root, None, 77)
    probe.assert_not_called()
    self.assertFalse(api.link.STORE.exists())
    self.assertFalse(list(self.root.glob('.nx4-r2-*')))
    self.assertEqual(api.SERVER.read_bytes(), before)
    self.assertTrue(old.is_dir())
    self.preserved(api)

  def test_shared_host_has_only_the_pinned_changes(self):
    api, _, probe = self.local_installer()
    link = api.link
    runtime = link.PX421_STORE / link.PX / 'runtime'
    source = runtime / 'tools/jetlink/server.py'
    source.write_bytes(b'bad')
    with self.assertRaisesRegex(ValueError, 'PX421 host changed'):
      api.prepare(self.root, None, 77)
    source.write_bytes(b'host')
    with patch.dict(api.install.__globals__, EDITS={}), self.assertRaisesRegex(ValueError, 'PX4214 host'):
      api.prepare(self.root, None, 77)
    for bad in ({}, {PARALLAX + 'mapinput.py': b'other'}):  # a missing or changed new module
      with patch.dict(api.install.__globals__, ADDED=bad), self.assertRaisesRegex(ValueError, 'PX4214'):
        api.prepare(self.root, None, 77)
    for bad in ([], [PARALLAX + 'mapinput.py', HEADS + 'v4.py']):  # an index which does not match the approved list
      with patch.dict(link.validate.__globals__, ADDED=bad), self.assertRaisesRegex(ValueError, 'PX4214 files'):
        api.prepare(self.root, None, 77)
    probe.assert_not_called()
    api.prepare(self.root, None, 77)
    new = link.STORE / 'runtime'
    self.assertEqual({str(p.relative_to(new)): p.read_bytes() for p in new.rglob('*') if p.is_file()},
                     {'tools/jetlink/server.py': b'host', 'SOURCE_COMMIT': b'source', HEADS + 'parallax_v4.npz': WEIGHTS,
                      HEADS + 'parallax_v4.json': b'new record', HEADS + 'v4.py': b'NAME = "V4.2.14"',
                      PARALLAX + 'mapinput.py': b'new module'})
    self.assertNotEqual(source.stat().st_ino, (new / 'tools/jetlink/server.py').stat().st_ino)
    self.preserved(api)
    link.check_cache.reset_mock()
    link.check_runtime.reset_mock()
    link.validate(link.R2, full=True)
    link.check_cache.assert_not_called()
    link.check_runtime.assert_not_called()
    link.validate(link.PX, full=True)
    link.check_cache.assert_called_once_with(link.PX421_STORE, link.PX, full=True)
    link.check_runtime.assert_called_once_with(link.PX421_STORE, link.PX)
    (new / 'tools/jetlink/server.py').write_bytes(b'evil')
    for mode in link.WIRE:
      for full in (False, True):
        with self.assertRaisesRegex(ValueError, 'PX4214 runtime changed'):
          link.validate(mode, full=full)
    self.assertEqual(link.available(), [])

  def check_commit(self, start):
    api, old, _ = self.local_installer(start)
    link = api.link
    api.prepare(self.root, None, 77)
    api.install('check', 77)
    self.assertTrue(old.is_dir())
    _, _, target = api.entrypoint()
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
    self.assertEqual(api.SERVER.read_bytes(), b'/tools/nx4_grid8_v421_bsd/server')
    api.install('install', 77)
    self.assertEqual(api.SERVER.read_bytes(), target)
    self.assertFalse(old.exists())
    self.preserved(api)

  def test_commit_then_retire_live_repeat_and_rollback_from_serial_2(self):
    self.check_commit(SERIAL2)

  def test_commit_then_retire_live_repeat_and_rollback_from_serial_3(self):
    self.check_commit(SERIAL3)

  def test_commit_then_retire_live_repeat_and_rollback_from_serial_4(self):
    self.check_commit(SERIAL4)

  def test_commit_then_retire_live_repeat_and_rollback_from_serial_5(self):
    self.check_commit(SERIAL5)

  def test_commit_then_retire_live_repeat_and_rollback_from_serial_6(self):
    self.check_commit(SERIAL6)

  def test_commit_then_retire_live_repeat_and_rollback_from_serial_7(self):
    self.check_commit(SERIAL7)

  def test_commit_then_retire_live_repeat_and_rollback_from_serial_8(self):
    self.check_commit(SERIAL8)

  def test_commit_then_retire_live_repeat_and_rollback_from_serial_9(self):
    self.check_commit(SERIAL9)

  def check_failure(self, start):
    api, old, _ = self.local_installer(start)
    api.prepare(self.root, None, 77)
    previous = api.SERVER.read_bytes()
    marker = old / 'runtime/marker'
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
    self.preserved(api)

  def test_interrupted_activation_and_late_receipt_failure_preserve_old_store_for_retry_from_serial_2(self):
    self.check_failure(SERIAL2)

  def test_interrupted_activation_and_late_receipt_failure_preserve_old_store_for_retry_from_serial_3(self):
    self.check_failure(SERIAL3)

  def test_interrupted_activation_and_late_receipt_failure_preserve_old_store_for_retry_from_serial_4(self):
    self.check_failure(SERIAL4)

  def test_interrupted_activation_and_late_receipt_failure_preserve_old_store_for_retry_from_serial_5(self):
    self.check_failure(SERIAL5)

  def test_interrupted_activation_and_late_receipt_failure_preserve_old_store_for_retry_from_serial_6(self):
    self.check_failure(SERIAL6)

  def test_interrupted_activation_and_late_receipt_failure_preserve_old_store_for_retry_from_serial_7(self):
    self.check_failure(SERIAL7)

  def test_interrupted_activation_and_late_receipt_failure_preserve_old_store_for_retry_from_serial_8(self):
    self.check_failure(SERIAL8)

  def test_interrupted_activation_and_late_receipt_failure_preserve_old_store_for_retry_from_serial_9(self):
    self.check_failure(SERIAL9)

  def test_partial_retirement_restores_both_old_stores(self):
    api, first, _ = self.local_installer()
    split_store = self.root / SERIAL2
    for name in ('nx4-manifest.json', 'runtime'):
      (split_store / name).mkdir(parents=True)
    api.prepare(self.root, None, 77)
    before = api.SERVER.read_bytes()
    rename, moved = Path.rename, []

    def fail_second(path, dest):
      if dest.parent == api.RETIRED and moved:
        raise OSError('rename')
      moved.append(path)
      return rename(path, dest)

    with patch.object(Path, 'rename', fail_second), self.assertRaisesRegex(OSError, 'rename'):
      api.install('install', 77)
    self.assertEqual(moved, [split_store])
    self.assertFalse(split_store.exists())
    with self.assertRaisesRegex(ValueError, 'rollback conflict'):
      api.write(api.SERVER, b'other')
    api.write(api.SERVER, before)
    self.assertEqual(api.SERVER.read_bytes(), before)
    self.assertTrue(first.is_dir() and split_store.is_dir() and not api.RETIRED.exists())

  def test_retirement_refuses_symlink_unknown_files_or_noncanonical_store(self):
    api, old, _ = self.local_installer()
    api.prepare(self.root, None, 77)
    (old / 'unknown').write_bytes(b'user data')
    with self.assertRaisesRegex(ValueError, 'unexpected old store'):
      api.install('install', 77)
    self.assertEqual((old / 'unknown').read_bytes(), b'user data')
    (old / 'unknown').unlink()
    old.rename(old.with_name('unrelated'))
    old.symlink_to(api.link.PX421_STORE)
    with self.assertRaises(ValueError):
      api.install('install', 77)
    self.assertTrue(old.is_symlink())
    self.preserved(api)
    with patch.object(api.link, 'NOO', api.link.PX), self.assertRaisesRegex(ValueError, 'retirement path'):
      api.install('install', 77)

  def test_only_approved_entry_points_and_selectors(self):
    api = self.installer()
    host = b'x' + api.OLD.name.encode()
    target = b'/' + api.link.ADDON.name.encode() + b'/'
    server = self.root / 'server.py'
    backup = self.root / api.OLD.name / 'server.py.original'
    backup.parent.mkdir()
    backup.write_bytes(host)
    check = Mock()
    selectors = {backup.parent: '', api.FIRST_R2: '', api.PX429: '', api.PX4211: '', api.PX4212: '', api.PX4214: '',
                 api.PX4214_DIAG2: '', api.PX4214_STALL1: ''}
    values = dict(SERVER=server, OLD=backup.parent, SELECTORS=selectors, verify_previous_addon=Mock(), verify_addon_source=check)
    with (patch.dict(api.entrypoint.__globals__, values), patch.object(api.base, 'trusted'),
          patch.object(api.base, 'patched', return_value=b'/' + api.OLD.name.encode() + b'/'),
          patch.object(Path, 'resolve', return_value=api.link.BASE)):
      for addon in (*api.SELECTORS, api.link.ADDON):
        server.write_bytes(b'/' + addon.name.encode() + b'/')
        self.assertEqual(api.entrypoint(), (server.read_bytes(), host, target))
      self.assertEqual([c.args[0] for c in check.call_args_list],
                       [api.PX4214_STALL1, api.FIRST_R2, api.PX429, api.PX4211, api.PX4212, api.PX4214, api.PX4214_DIAG2])
      for other in (host, b'/nx4_grid8_v420_bsd/', b'/nx4_grid8_other/'):
        server.write_bytes(other)
        with self.assertRaisesRegex(ValueError, 'intact PX421, r2, PX429, PX4211, PX4212 or PX4214'):
          api.entrypoint()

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
