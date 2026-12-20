"""Offline tests. No Jetson, network, model, systemd or GPU access."""
import contextlib
import hashlib
import json
import os
from pathlib import Path
import sys
import tempfile
from types import SimpleNamespace as NS
import unittest
from unittest.mock import Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import install
import nx4_px_link as link

PX, NOO = link.PX, link.NOO
MODES = ('base', PX, NOO)


class Usb:
  peer = 'usb'
  protocol_version = 2


class LinkError(IOError):
  pass


class Msg:
  HELLO_REQ, HELLO_RESP, INFER_REQ, ENGINE_REQ, UPLOAD_CHUNK, UPLOAD_DONE, PING, INFER_RESP = range(8)


class Session:
  def __init__(self, transport, aux=True):
    self.t = NS(transport=transport)
    self.lane_aux = NS(enabled=aux)
    self._ccnc = object() if aux else None
    self.frames = 0

  def _send_json(self, kind, seq, obj, flags=0):
    return obj

  def _error(self, seq, error, detail=''):
    return error

  def on_infer(self, packet):
    self.frames += 1

  def handle(self, packet):
    if packet.msg_type == Msg.HELLO_REQ:
      self.frames = 0
      self._policy = None  # upstream resets the live policy object on every HELLO
      client = link.request(packet).get('client', {})
      self._parallax_negotiated = self.mode in link.WIRE and client.get(link.WIRE[self.mode]) == link.SPEC
      reply = {'carrot_aux_v1': self.lane_aux.enabled, 'carrot_aux_v2': self.lane_aux.enabled}
      if self._parallax_negotiated:
        reply[link.WIRE[self.mode]] = link.SPEC
      return self._send_json(Msg.HELLO_RESP, packet.seq, reply)
    if packet.msg_type == Msg.INFER_REQ:
      self.on_infer(packet)
    return 'handled'


def session(mode='base', transport=None, aux=True):
  cls = link.session_type(Session, NS(Msg=Msg), Usb, mode, LinkError)
  cls.mode = mode
  return cls(transport or Usb(), aux)


def packet(kind=Msg.HELLO_REQ, seq=1, policy=PX, nonce='0123abcd', **values):
  if kind == Msg.HELLO_REQ:
    client = {'name': 'jetlinkd-rs', 'nonce': nonce}
    if policy:
      client[link.WIRE[policy]] = link.SPEC
    values.setdefault('client', client)
  return NS(msg_type=kind, seq=seq, payload=memoryview(json.dumps(values).encode()))


def choose(target=PX, parked=True, seq=2, **kw):
  return packet(seq=seq, policy=None, **kw, **{link.SELECT: target, link.PARKED: parked})


class Negotiation(unittest.TestCase):
  def setUp(self):
    check = patch.object(link, 'validate')
    self.addCleanup(check.stop)
    self.validate = check.start()

  def test_direct_switches_and_policy_mismatch(self):
    for current in MODES:
      for target in MODES:
        if current == target:
          continue
        s = session(current)
        reply = s.handle(packet(policy=target if target != 'base' else None))
        self.assertEqual(reply[link.CAP], current)
        self.assertEqual(reply[link.READY], [PX, NOO])
        self.assertFalse(set(link.WIRE.values()) & set(reply))
        with self.assertRaises(link.Switch) as raised:
          s.handle(choose(target))
        self.assertEqual(raised.exception.args, (target,))

  def test_usb2_only(self):
    v3 = Usb()
    v3.protocol_version = 3
    for t in (NS(peer='usb', protocol_version=2), v3):
      s = session(transport=t)
      self.assertNotIn(link.CAP, s.handle(packet()))
      self.assertEqual(s.handle(choose()), 'nx4_invalid_switch')
    s = session()
    s.handle(packet())
    s.t.transport.peer = 'tcp'
    self.assertEqual(s.handle(choose()), 'nx4_invalid_switch')

  def test_first_replay_wrong_client_missing_park_and_old_selector_denied(self):
    s = session()
    self.assertEqual(s.handle(choose()), 'nx4_invalid_switch')
    for req in (choose(seq=1), choose(seq=3), choose('base'), choose('wrong'), choose('parallax'), choose(parked=1),
                choose(parked='true'), choose(parked=False), choose(nonce='changed'), choose(nonce=None),
                choose(client={'name': 'other', 'nonce': '0123abcd'}), packet(seq=2, **{link.SELECT: PX})):
      s.handle(packet())
      self.assertEqual(s.handle(req), 'nx4_invalid_switch')
    s.handle(packet(nonce=''))
    self.assertEqual(s.handle(choose(nonce='')), 'nx4_invalid_switch')
    s.handle(packet())
    s.handle(packet(Msg.PING, 2))
    self.assertEqual(s.handle(choose(seq=3)), 'nx4_invalid_switch')

  def test_after_frames_force_fresh_hello_and_park(self):
    for mode in MODES:
      target = PX if mode == 'base' else 'base'
      for direct in (True, False):
        s = session(mode)
        s.handle(packet())
        (s.on_infer if direct else s.handle)(packet(Msg.INFER_REQ, 2))
        self.assertEqual(s.handle(choose(target, seq=3)), 'nx4_invalid_switch')
        s.handle(packet(seq=3))
        with self.assertRaisesRegex(LinkError, 'fresh USB session'):
          s.handle(choose(target, seq=4))
        self.assertTrue(s._driving)
        self.assertIsNone(s._offer)
        fresh = session(mode)
        self.assertFalse(fresh._driving)
        self.assertEqual(fresh.handle(choose(target, seq=5)), 'nx4_invalid_switch')
        self.assertEqual(fresh.handle(packet())[link.CAP], mode)
        self.assertEqual(fresh.handle(choose(target, parked=False)), 'nx4_invalid_switch')
        fresh.handle(packet())
        with self.assertRaises(link.Switch):
          fresh.handle(choose(target))

  def test_not_ready_revoked_and_recovery(self):
    s = session()
    s.handle(packet())
    px = session(PX)
    px.handle(packet())
    self.validate.side_effect = ValueError('bad plan')
    self.assertEqual(s.handle(choose()), 'nx4_unavailable')
    self.assertEqual(s.handle(packet())[link.READY], [])
    self.assertEqual(s.handle(choose()), 'nx4_invalid_switch')
    with self.assertRaises(link.Switch) as switched:
      px.handle(choose('base'))
    self.assertEqual(switched.exception.args, ('base',))
    with self.assertRaises(link.Switch):
      session(PX).handle(packet())

  def test_noo_missing_does_not_block_px(self):
    def ready(mode):
      if mode == NOO:
        raise ValueError('missing turn.plan')
    self.validate.side_effect = ready
    s = session()
    self.assertEqual(s.handle(packet())[link.READY], [PX])
    self.assertEqual(s.handle(choose(NOO)), 'nx4_invalid_switch')
    s.handle(packet())
    with self.assertRaises(link.Switch):
      s.handle(choose(PX))

  def test_aux_required_and_no_new_switch_when_driving(self):
    self.assertNotIn(link.CAP, session(aux=False).handle(packet()))
    with self.assertRaises(link.Switch):
      session(PX, aux=False).handle(packet())
    s = session(PX)
    s.on_infer(packet(Msg.INFER_REQ))
    self.validate.side_effect = ValueError('revoked')
    self.assertEqual(s.handle(packet())[link.READY], [])
    with self.assertRaises(LinkError):
      s.handle(choose('base'))

  def test_prebuilt_only_exact_policy(self):
    request = packet(Msg.ENGINE_REQ, 2, sha256=link.MODEL, nbytes=link.SIZE)
    self.assertEqual(session().handle(request), 'nx4_px_separate_cache')
    for mode, other in ((PX, NOO), (NOO, PX)):
      s = session(mode)
      self.assertEqual(s.handle(request), 'nx4_px_contract')
      for hello in (packet(policy=other), packet(policy=None), packet(policy=mode, nonce=''),
                    packet(client={'name': 'jetlinkd-rs', 'nonce': 'abc', link.WIRE[mode]: link.SPEC,
                                   'carrot_parallax_v3104': link.SPEC})):
        self.assertNotIn(link.WIRE[mode], s.handle(hello))
        self.assertEqual(s.handle(request), 'nx4_px_contract')
      self.assertEqual(s.handle(packet(policy=mode))[link.WIRE[mode]], link.SPEC)
      self.assertEqual(s.handle(request), 'handled')
      for bad in (dict(sha256='b' * 64, nbytes=link.SIZE), dict(sha256=link.MODEL, nbytes=0),
                  dict(sha256=link.MODEL, nbytes=link.SIZE, frame_skip=2)):
        self.assertEqual(s.handle(packet(Msg.ENGINE_REQ, 3, **bad)), 'nx4_px_contract')
      for kind in (Msg.UPLOAD_CHUNK, Msg.UPLOAD_DONE):
        self.assertEqual(s.handle(packet(kind, 4)), 'nx4_px_prebuilt_only')
      with patch.object(link, 'validate', side_effect=ValueError('corruption')):
        self.assertEqual(s.handle(request), 'nx4_unavailable')


class Runtime(unittest.TestCase):
  def setUp(self):
    stack = contextlib.ExitStack()
    self.addCleanup(stack.close)
    stack.enter_context(patch.dict(sys.modules, {'jetlink.transport.usbbulk': NS(UsbBulkTransport=Usb)}))
    stack.enter_context(patch.object(link.pwd, 'getpwnam', return_value=NS(pw_uid=os.getuid())))
    stack.enter_context(patch.object(link, 'check_gate'))
    stack.enter_context(patch.object(link, 'check_runtime'))
    self.check = stack.enter_context(patch.object(link, 'validate'))

  def test_exec_after_cleanup_and_only_for_grid8(self):
    cleaned = []

    def main():
      try:
        raise link.Switch(NOO)
      finally:
        cleaned.append('closed')

    with patch.object(sys, 'argv', ['server.py', *link.BASE_ARGS]), patch.object(os, 'execv') as execute:
      run = link.attach(NS(main=main, LinkError=LinkError), Session, NS(Msg=Msg))
      self.assertFalse(cleaned)
      run()
      self.assertEqual(cleaned, ['closed'])
      execute.assert_called_once_with(sys.executable, [sys.executable, '-I', '-B', str(link.ADDON / 'nx4_px_link.py'), NOO])
      with self.assertRaises(ValueError):
        link.serve(NS(main=Mock(side_effect=link.Switch('parallax'))))

  def test_grid8_environment_and_loader_failure(self):
    class Host:
      def _load_engine(self, artifact):
        raise ValueError('bad artifact')

      def _run(self, job):
        job.state = 'failed'

    def main():
      self.assertEqual(os.environ['CCNC_AUX_MODEL_DIR'], str(link.STORE / 'ccnc_models'))
      self.assertEqual(os.environ['CCNC_AUX_GPU'], '0')
      self.assertEqual(sys.argv[sys.argv.index('--cache') + 1], str(link.STORE / 'cache'))
      self.assertNotIn(str(link.HOST / 'cache'), sys.argv)
      engine = server.EngineHost()
      with self.assertRaises(RuntimeError):
        engine._load_engine(link.STORE / link.ENGINE)
      with self.assertRaises(RuntimeError):
        engine._build_job()
      engine._run(NS())
      raise link.Switch('base')

    server = NS(main=main, EngineHost=Host, LinkError=LinkError)
    ns = {'server': server, 'P': NS(Msg=Msg), 'CarrotSession': Session, 'health_worker': Mock()}
    px = NS(CAPABILITY=link.WIRE[NOO], MODEL_SHA=link.MODEL, SPEC_SHA=link.SPEC)
    with patch.object(link, '__file__', str(link.ADDON / 'nx4_px_link.py')), patch.object(sys, 'argv', []), \
         patch.object(os, 'chdir'), patch.dict(os.environ), patch.object(os, 'kill') as kill, \
         patch.dict(sys.modules, {'jetlink': NS(parallax_wire=px)}), patch.object(link.runpy, 'run_path', return_value=ns):
      self.assertEqual(link.grid8(NOO), 0)
      self.check.assert_called_once_with(NOO)
      kill.assert_called_once_with(os.getpid(), link.signal.SIGINT)
      with self.assertRaisesRegex(ValueError, 'wrong Grid8 policy'):
        link.grid8(PX)


class Maintenance(unittest.TestCase):
  def test_active_restarted_or_wrong_service_refused(self):
    stopped = 'User=jetlink\nRestart=always\nLoadState=loaded\nActiveState=inactive\nInactiveEnterTimestampMonotonic=55\n'
    with patch.object(install.subprocess, 'check_output', return_value=stopped) as query:
      self.assertEqual(install.stopped(), '55')
      with self.assertRaisesRegex(ValueError, 'restarted'):
        install.stopped('54')
      for original, wrong in [('inactive', 'active'), ('jetlink', 'root'), ('always', 'no'), ('55', 'unknown')]:
        query.return_value = stopped.replace(original, wrong)
        with self.assertRaises(ValueError):
          install.stopped()

  def test_damaged_archive_rejected_before_extracting(self):
    with tempfile.TemporaryDirectory() as temp:
      root = Path(temp)
      (root / install.BUNDLES[PX][0]).write_bytes(b'not a trusted bundle')
      with patch.object(install.tarfile, 'open') as extract, self.assertRaises(ValueError):
        install.unpack(root, root, PX)
      extract.assert_not_called()


class Installation(unittest.TestCase):
  def setUp(self):
    stack = contextlib.ExitStack()
    self.addCleanup(stack.close)
    root = self.root = Path(stack.enter_context(tempfile.TemporaryDirectory()))
    base = root / 'releases' / 'memfix'
    (base / 'tools/jetlink').mkdir(parents=True)
    (root / 'current').symlink_to(base)
    addon = base / 'tools/jetlink/nx4_grid8_v1'
    self.server = server = base / 'tools/jetlink/server.py'
    self.original = b'if __name__ == "__main__":\n' + install.END
    server.write_bytes(self.original)
    self.store = root / 'nx4-grid8'
    self.store.mkdir()
    self.legacy = server.parent / 'nx4_px_v1'
    self.old = root / 'legacy/candidate'
    self.old.mkdir(parents=True)
    stack.enter_context(patch.multiple(install, ORIGINAL=hashlib.sha256(self.original).hexdigest(),
                                       SERVER=server, BACKUP=addon / 'server.py.original', LEGACY=self.legacy, OLD=self.old,
                                       MODULE=addon / 'nx4_px_link.py', link=link))
    stack.enter_context(patch.multiple(link, HOST=root, DATA=root, STORE=self.store, BASE=base, TOOLS=server.parent, ADDON=addon))
    stack.enter_context(patch.object(install, 'trusted'))
    stack.enter_context(patch.object(link, 'check_gate'))
    self.stopped = stack.enter_context(patch.object(install, 'stopped'))
    self.validate = stack.enter_context(patch.object(link, 'validate'))

  def old_entry(self):
    self.legacy.mkdir()
    (self.legacy / 'server.py.original').write_bytes(self.original)
    old = install.patched(self.original).replace(b'/nx4_grid8_v1/', b'/nx4_px_v1/')
    self.server.write_bytes(old)
    return old

  def test_check_install_upgrade_repeat_and_remove_without_candidate(self):
    self.old_entry()
    install.install('check', 1)
    self.assertFalse(link.ADDON.exists())
    install.install('install', 1)
    install.install('install', 1)
    self.assertEqual(install.BACKUP.read_bytes(), self.original)
    self.assertEqual(self.server.read_bytes(), install.patched(self.original))
    self.validate.side_effect = ValueError('missing candidate')
    install.install('remove', 1)
    self.assertEqual(self.server.read_bytes(), self.original)

  def test_post_install_failure_restores_exact_previous_hook(self):
    old = self.old_entry()
    self.validate.side_effect = [None, None, ValueError('gate lost')]
    with self.assertRaises(ValueError):
      install.install('install', 1)
    self.assertEqual(self.server.read_bytes(), old)

  def test_never_replace_other_edits(self):
    install.install('install', 1)
    self.server.write_bytes(b'other release')
    with self.assertRaises(ValueError):
      install.install('remove', 1)
    self.assertEqual(self.server.read_bytes(), b'other release')

  def test_missing_plan_or_service_restart_never_activates(self):
    self.validate.side_effect = ValueError('bad plan')
    with self.assertRaises(ValueError):
      install.install('install', 1)
    self.validate.side_effect = None
    self.stopped.side_effect = ValueError('restarted')
    with self.assertRaises(ValueError):
      install.install('install', 1)
    self.assertEqual(self.server.read_bytes(), self.original)

  def test_retire_needs_real_ordered_evidence_and_verified_old_files(self):
    install.install('install', 1)
    cache = self.root / 'cache'
    cache.mkdir()
    (cache / 'last-loaded.json').write_text(json.dumps({'sha256': install.LS2}))
    success = 'NX4_GRID8_PX407_CCNC_OK\n'
    restored = 'ORIN_USB_FRAME_OK ' + install.LS2 + ' 99\n'
    with patch.object(install.subprocess, 'check_output', return_value=restored + success) as journal:
      with self.assertRaisesRegex(ValueError, 'this boot'):
        install.retire(1)
      self.assertTrue(self.old.exists())
      journal.return_value = success + restored
      with self.assertRaises(FileNotFoundError):
        install.retire(1)
      self.assertTrue(self.old.exists())
      (self.old / 'runtime').mkdir()
      (self.old / 'model').write_bytes(b'test')
      (self.old / 'ccnc').write_bytes(b'keep')
      with patch.object(install, 'legacy_files', side_effect=lambda root: [root / 'runtime', root / 'model']):
        install.retire(1)
      kept = self.store / 'retired-3104'
      self.assertEqual((kept / 'ccnc').read_bytes(), b'keep')
      self.assertFalse((kept / 'model').exists())
      self.assertEqual(self.server.read_bytes(), install.patched(self.original))

  def test_failed_second_probe_never_publishes_partial_install(self):
    self.store.rmdir()
    model = self.root / 'source.onnx'
    model.write_bytes(b'known')
    with patch.multiple(link, SIZE=5, MODEL=link.digest(model)), \
         patch.object(link.pwd, 'getpwnam', return_value=NS(pw_uid=123, pw_gid=123)), \
         patch.object(install.os, 'chown'), patch.object(install.shutil, 'disk_usage', return_value=NS(free=3 << 30)), \
         patch.object(install, 'unpack'), patch.object(install, 'publish_cache'), patch.object(link, 'runtime_marks'), \
         patch.object(install, 'worker', side_effect=[None, None, RuntimeError('turn engine failed')]):
      with self.assertRaisesRegex(RuntimeError, 'turn engine failed'):
        install.prepare(self.root, model, 1)
    self.assertFalse(self.store.exists())
    self.assertEqual(model.read_bytes(), b'known')
    self.assertEqual(self.server.read_bytes(), self.original)

  def test_legacy_cleanup_rejects_links_and_preserves_unknown_siblings(self):
    manifest = self.old / 'nx4-manifest.json'
    manifest.write_text('{"files": {}}')
    (self.old / 'runtime').mkdir()
    (self.old / 'cache/models').mkdir(parents=True)
    (self.old / 'cache/engines').mkdir()
    model = self.old / install.OLD_MODEL
    model.write_bytes(b'model')
    engine = self.old / link.ENGINE
    engine.write_bytes(b'plan')
    engine.with_suffix('.json').write_text('{}')
    (self.old / 'cache/last-loaded.json').write_text(json.dumps({'sha256': link.MODEL, 'frame_skip': 4, 'backend': 'trt'}))
    other = self.old / 'cache/ccnc_models'
    other.mkdir()
    files = {manifest: '593869c0a50dadf48f200edf501da8366ac11954a08380002c32b538245ec6df', model: link.MODEL,
             engine: '430533671259d303b3a68705121b477ec9d1b6ca940964423b093bafe10b309d',
             engine.with_suffix('.json'): '59158916339005a8d0447f9797f056f6d004d297fbb017e5605ba73af6148ebb'}
    with patch.object(link, 'digest', side_effect=files.__getitem__):
      paths = install.legacy_files(self.old)
      self.assertIn(engine, paths)
      self.assertNotIn(other, paths)
      model.unlink()
      model.symlink_to(self.server)
      with self.assertRaises(ValueError):
        install.legacy_files(self.old)
      self.assertEqual(self.server.read_bytes(), self.original)

  def test_hardlinks_and_copied_plan_not_accepted(self):
    with patch.object(link, 'trusted', side_effect=lambda p: p.lstat()):
      before = link.mark(self.server)
      self.server.write_bytes(b'x' * len(self.original))
      self.assertNotEqual(link.mark(self.server), before)
    self.server.with_suffix('.link').hardlink_to(self.server)
    with self.assertRaises(ValueError):
      link.mark(self.server)


if __name__ == '__main__':
  unittest.main()
