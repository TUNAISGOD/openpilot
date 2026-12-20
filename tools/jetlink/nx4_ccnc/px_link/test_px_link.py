"""Offline tests. No Jetson, network, model, systemd or GPU access."""
import contextlib
import hashlib
import json
from pathlib import Path
import sys
import tempfile
from types import SimpleNamespace as NS
import unittest
from unittest.mock import Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import install
import nx4_px_link as link


class Usb:
  peer = 'usb'
  protocol_version = 2


class LinkError(IOError):
  pass


class Msg:
  HELLO_REQ, HELLO_RESP, INFER_REQ, ENGINE_REQ, UPLOAD_CHUNK, UPLOAD_DONE, PING = range(7)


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
      client = link.request(packet).get('client', {})
      self._parallax_negotiated = client.get(link.WIRE) == link.SPEC
      reply = {'carrot_aux_v1': self.lane_aux.enabled, 'carrot_aux_v2': self.lane_aux.enabled}
      if self._parallax_negotiated and self.px:
        reply[link.WIRE] = link.SPEC
      return self._send_json(Msg.HELLO_RESP, packet.seq, reply)
    if packet.msg_type == Msg.INFER_REQ:
      self.on_infer(packet)
    return 'handled'


def session(mode='base', transport=None, aux=True):
  cls = link.session_type(Session, NS(Msg=Msg), Usb, mode, LinkError)
  cls.px = mode == 'parallax'
  return cls(transport or Usb(), aux)


def packet(kind=Msg.HELLO_REQ, seq=1, **values):
  if kind == Msg.HELLO_REQ:
    values.setdefault('client', {'name': 'jetlinkd-rs', link.WIRE: link.SPEC})
  return NS(msg_type=kind, seq=seq, payload=memoryview(json.dumps(values).encode()))


def choose(target='parallax', parked=True, seq=2):
  return packet(seq=seq, **{link.SELECT: target, link.PARKED: parked})


class Negotiation(unittest.TestCase):
  def setUp(self):
    check = patch.object(link, 'validate')
    self.addCleanup(check.stop)
    self.validate = check.start()

  def test_switch_both_directions(self):
    for current, target in [('base', 'parallax'), ('parallax', 'base')]:
      s = session(current)
      reply = s.handle(packet())
      self.assertEqual(reply[link.CAP], current)
      self.assertEqual(link.WIRE in reply, current == 'parallax')
      with self.assertRaises(link.Switch) as raised:
        s.handle(choose(target))
      self.assertEqual(raised.exception.args, (target,))

  def test_usb2_only(self):
    v3 = Usb()
    v3.protocol_version = 3
    for t in (NS(peer='usb', protocol_version=2), v3):
      s = session(transport=t)
      self.assertNotIn(link.CAP, s.handle(packet()))
      self.assertNotIn(link.CAP, s.handle(choose()))
    s = session()
    s.handle(packet())
    s.t.transport.peer = 'tcp'
    self.assertNotIn(link.CAP, s.handle(choose()))

  def test_no_switch_first_request_stale_missing_or_false_parked(self):
    s = session()
    s.handle(choose())
    s.handle(choose(seq=3))
    for req in (choose(seq=1), choose('base'), choose('wrong'), choose(parked=1), choose(parked='true'),
                choose(parked=False), packet(seq=2, **{link.SELECT: 'parallax'})):
      s.handle(packet())
      s.handle(req)
    s.handle(packet())
    s.handle(packet(Msg.PING, 2))
    s.handle(choose(seq=3))

  def test_parked_request_after_frames_only_closes_transport_then_requires_fresh_handshake(self):
    for mode in ('base', 'parallax'):
      target = 'parallax' if mode == 'base' else 'base'
      for direct in (True, False):
        s = session(mode)
        s.handle(packet())
        (s.on_infer if direct else s.handle)(packet(Msg.INFER_REQ, 2))
        s.handle(choose(target, seq=3))  # Inference invalidates any previous HELLO offer.
        s.handle(packet(seq=3))
        self.assertEqual(s.frames, 0)
        with self.assertRaisesRegex(LinkError, 'fresh USB session'):
          s.handle(choose(target, seq=4))
        self.assertTrue(s._driving)
        self.assertIsNone(s._offer)
        fresh = session(mode)
        self.assertFalse(fresh._driving)
        fresh.handle(choose(target, seq=5))  # A replay cannot select on a new transport.
        self.assertEqual(fresh.handle(packet())[link.CAP], mode)
        fresh.handle(choose(target, parked=False))
        fresh.handle(packet())
        with self.assertRaises(link.Switch) as raised:
          fresh.handle(choose(target))
        self.assertEqual(raised.exception.args, (target,))

  def test_no_disconnect_for_invalid_request_after_frames(self):
    for mode, target in [('base', 'parallax'), ('parallax', 'base')]:
      s = session(mode)
      s.handle(packet())
      s.handle(packet(Msg.INFER_REQ, 2))
      for req in (choose(target, seq=1), choose(mode), choose('unknown'), choose(target, False),
                  choose(target, 1), choose(target, 'true'), packet(seq=2, **{link.SELECT: target})):
        s.handle(packet())
        s.handle(req)
      s.handle(packet())
      s.handle(packet(Msg.PING, 2))
      s.handle(choose(target, seq=3))
      s.handle(packet())
      s.t.transport.peer = 'tcp'
      s.handle(choose(target))
      s.t.transport.peer = 'usb'
      s.handle(packet())
      s.t.transport.protocol_version = 3
      s.handle(choose(target))
      self.assertTrue(s._driving)

  def test_candidate_revoked_and_recovery(self):
    s = session()
    s.handle(packet())
    px = session('parallax')
    px.handle(packet())
    self.validate.side_effect = ValueError('bad plan')
    self.assertEqual(s.handle(choose()), 'nx4_unavailable')
    self.assertNotIn(link.CAP, s.handle(packet()))
    with self.assertRaises(link.Switch):
      px.handle(choose('base'))
    with self.assertRaises(link.Switch):
      session('parallax').handle(packet())

  def test_no_aux_no_negotiation(self):
    self.assertNotIn(link.CAP, session(aux=False).handle(packet()))
    with self.assertRaises(link.Switch):
      session('parallax', aux=False).handle(packet())
    self.assertNotIn(link.CAP, session('parallax').handle(packet(client={'name': 'legacy'})))

  def test_prebuilt_cache_isolation(self):
    req = packet(Msg.ENGINE_REQ, 2, sha256=link.MODEL, nbytes=766236295)
    self.assertEqual(session().handle(req), 'nx4_px_separate_cache')
    s = session('parallax')
    s.handle(packet())
    self.assertEqual(s.handle(req), 'handled')
    for bad in (dict(sha256='b' * 64, nbytes=766236295), dict(sha256=link.MODEL, nbytes=0),
                dict(sha256=link.MODEL, nbytes=766236295, frame_skip=2)):
      self.assertEqual(s.handle(packet(Msg.ENGINE_REQ, 3, **bad)), 'nx4_px_contract')
    for kind in (Msg.UPLOAD_CHUNK, Msg.UPLOAD_DONE):
      self.assertEqual(s.handle(packet(kind, 4)), 'nx4_px_prebuilt_only')


class Runtime(unittest.TestCase):
  def setUp(self):
    stack = contextlib.ExitStack()
    self.addCleanup(stack.close)
    stack.enter_context(patch.dict(sys.modules, {'jetlink.transport.usbbulk': NS(UsbBulkTransport=Usb)}))
    stack.enter_context(patch.object(link.pwd, 'getpwnam', return_value=NS(pw_uid=link.os.getuid())))
    self.check = stack.enter_context(patch.object(link, 'validate'))

  def test_exec_only_after_v8_cleanup(self):
    cleaned = []

    def main():
      try:
        raise link.Switch('parallax')
      finally:
        cleaned.append('closed')

    with patch.object(sys, 'argv', ['server.py', *link.BASE_ARGS]), patch.object(link.os, 'execv') as execute:
      run = link.attach(NS(main=main, LinkError=LinkError), Session, NS(Msg=Msg))
      self.assertFalse(cleaned)
      run()
      self.assertEqual(cleaned, ['closed'])
      execute.assert_called_once_with(sys.executable, [sys.executable, '-I', '-B',
                                                       str(link.ADDON / 'nx4_px_link.py'), 'parallax'])

  def test_px_environment_and_loader_failure(self):
    class Host:
      def _load_engine(self, artifact):
        raise ValueError('bad artifact')

      def _run(self, job):
        job.state = 'failed'

    def main():
      self.assertEqual(link.os.environ['CCNC_AUX_MODEL_DIR'], str(link.CACHE / 'ccnc_models'))
      self.assertEqual(link.os.environ['JETLINK_CACHE'], str(link.CACHE))
      self.assertEqual(sys.argv[sys.argv.index('--cache') + 1], str(link.CACHE))
      self.assertNotIn(str(link.HOST / 'cache'), sys.argv)
      engine = server.EngineHost()
      with self.assertRaises(RuntimeError):
        engine._load_engine(link.PLAN)
      with self.assertRaises(RuntimeError):
        engine._build_job()
      engine._run(NS())
      raise link.Switch('base')

    server = NS(main=main, EngineHost=Host, LinkError=LinkError)
    ns = {'server': server, 'P': NS(Msg=Msg), 'CarrotSession': Session, 'health_worker': Mock()}
    with patch.object(link, '__file__', str(link.ADDON / 'nx4_px_link.py')), patch.object(sys, 'argv', []), \
         patch.object(link.os, 'chdir'), patch.dict(link.os.environ), patch.object(link.os, 'kill') as kill, \
         patch.object(link.runpy, 'run_path', return_value=ns) as loader:
      self.assertEqual(link.parallax(), 0)
      self.check.assert_called_once_with(full=True)
      loader.assert_called_once_with(str(link.RUNTIME / 'tools/jetlink/server.py'))
      kill.assert_called_once_with(link.os.getpid(), link.signal.SIGINT)


class Installation(unittest.TestCase):
  def setUp(self):
    stack = contextlib.ExitStack()
    self.addCleanup(stack.close)
    root = Path(stack.enter_context(tempfile.TemporaryDirectory()))
    base = root / 'releases' / 'memfix'
    (base / 'tools/jetlink').mkdir(parents=True)
    (root / 'current').symlink_to(base)
    addon = base / 'tools/jetlink/nx4_px_v1'
    server = base / 'tools/jetlink/server.py'
    self.original = b'if __name__ == "__main__":\n' + install.END
    server.write_bytes(self.original)
    self.server = server
    stack.enter_context(patch.multiple(install, ORIGINAL=hashlib.sha256(self.original).hexdigest(),
                                       SERVER=server, BACKUP=addon / 'server.py.original',
                                       MODULE=addon / 'nx4_px_link.py', RECORD=addon / 'verified.json'))
    stack.enter_context(patch.multiple(install.link, HOST=root, BASE=base, TOOLS=server.parent, ADDON=addon))
    stack.enter_context(patch.object(install.os, 'geteuid', return_value=0))
    stack.enter_context(patch.object(install, 'trusted'))
    self.validate = stack.enter_context(patch.object(install.link, 'validate', return_value={}))

  def test_check_install_repeat_remove_without_candidate(self):
    install.install('check')
    self.assertFalse(install.link.ADDON.exists())
    install.install('install')
    install.install('install')
    self.assertEqual(install.BACKUP.read_bytes(), self.original)
    self.assertEqual(self.server.read_bytes(), install.patched(self.original))
    self.validate.side_effect = ValueError('missing candidate')
    install.install('remove')
    self.assertEqual(self.server.read_bytes(), self.original)
    self.assertFalse(install.MODULE.exists())

  def test_post_install_failure_restores_original(self):
    self.validate.side_effect = [{}, {}, ValueError('gate lost')]
    with self.assertRaises(ValueError):
      install.install('install')
    self.assertEqual(self.server.read_bytes(), self.original)

  def test_never_replace_someone_elses_changes(self):
    install.install('install')
    self.server.write_bytes(b'other release')
    with self.assertRaises(ValueError):
      install.install('remove')
    self.assertEqual(self.server.read_bytes(), b'other release')

  def test_large_file_mark_rejects_links(self):
    with patch.object(link, 'LARGE', {self.server: 'sha'}):
      before = link.marks()
      self.server.write_bytes(b'edited')
      self.assertNotEqual(link.marks(), before)
      self.server.with_suffix('.link').hardlink_to(self.server)
      with self.assertRaises(ValueError):
        link.marks()


if __name__ == '__main__':
  unittest.main()
