"""Offline tests. No Jetson, network, model, systemd or GPU access."""
import contextlib
import gc
import hashlib
import json
import os
from pathlib import Path
import struct
import sys
import tempfile
import threading
import time
from types import SimpleNamespace as NS
import unittest
from unittest.mock import Mock, patch
import weakref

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
    client = {'name': 'jetlinkd-rs', 'nonce': nonce, link.READY: True}
    if policy:
      client[link.WIRE[policy]] = link.SPEC
    values.setdefault('client', client)
  return NS(msg_type=kind, seq=seq, payload=memoryview(json.dumps(values).encode()))


def choose(target=PX, parked=True, seq=2, **kw):
  kw.setdefault('policy', target if target in link.WIRE else None)
  return packet(seq=seq, **kw, **{link.SELECT: target, link.PARKED: parked})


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

  def test_407_cannot_activate_noo_or_negotiate_in_place(self):
    old = {'name': 'jetlinkd-rs', 'nonce': '0123abcd', 'carrot_springbock_noo_v8_px407_grid8': link.SPEC}
    s = session()
    self.assertEqual(link.READY, 'tuna_nx4_grid8_v421_bsd')
    self.assertNotIn('tuna_nx4_grid8_v1', s.handle(packet(client=old)))
    self.assertEqual(s.handle(choose(NOO)), 'nx4_invalid_switch')
    for bad in (choose(NOO, client=old), choose(NOO, policy=None), choose(NOO, policy=PX),
                choose(NOO, client={**old, link.WIRE[NOO]: link.SPEC}), choose(PX)):
      s.handle(packet(policy=NOO))
      self.assertEqual(s.handle(bad), 'nx4_invalid_switch')
    s = session(NOO)
    self.assertNotIn(link.WIRE[NOO], s.handle(packet(client=old)))
    self.assertEqual(s.handle(packet(Msg.ENGINE_REQ, 2, sha256=link.MODEL, nbytes=link.SIZE)), 'nx4_px_contract')
    s.handle(packet(client=old))
    with self.assertRaises(link.Switch):
      s.handle(choose('base'))

  def test_420_comma_can_switch_from_base_to_original_noo_and_back(self):
    old = {'name': 'jetlinkd-rs', 'nonce': '0123abcd'}
    for key in ('carrot_parallax_v3104', 'carrot_parallax_v420_bsd', link.WIRE[NOO]):
      reply = session().handle(packet(client={**old, key: link.SPEC}))
      self.assertEqual(reply[link.READY_420], [NOO])
      self.assertNotIn(link.READY, reply)
    client = {**old, 'carrot_springbock_noo_v8_px420_bsd': link.SPEC}
    base = session()
    base.handle(packet(client=client))
    with self.assertRaises(link.Switch) as switch:
      base.handle(choose(NOO, client=client))
    self.assertEqual(switch.exception.args, (NOO,))
    noo = session(NOO)
    self.assertEqual(noo.handle(packet(client=client))[link.WIRE[NOO]], link.SPEC)
    self.assertEqual(noo.handle(packet(Msg.ENGINE_REQ, 2, sha256=link.MODEL, nbytes=link.SIZE)), 'handled')
    noo.handle(packet(client=old))
    with self.assertRaises(link.Switch) as switch:
      noo.handle(choose('base', client=old))
    self.assertEqual(switch.exception.args, ('base',))
    new_px = {**old, link.WIRE[PX]: link.SPEC}
    base.handle(packet(client=new_px))
    self.assertEqual(base.handle(choose(PX, client=new_px)), 'nx4_invalid_switch')

  def test_wrong_420_px_or_421_noo_and_mixed_offers_never_accept_the_shared_graph(self):
    for mode, policy in [(PX, 'carrot_parallax_v420_bsd'), (NOO, 'carrot_springbock_noo_v8_px421_bsd')]:
      old = {'name': 'jetlinkd-rs', 'nonce': '0123abcd', policy: link.SPEC, link.READY: True}
      for offer in (old, {**old, link.WIRE[mode]: link.SPEC}):
        s = session()
        self.assertNotIn('tuna_nx4_grid8_v420_bsd', s.handle(packet(client=offer)))
        self.assertEqual(s.handle(choose(mode)), 'nx4_invalid_switch')
        s = session(mode)
        self.assertNotIn(link.WIRE[mode], s.handle(packet(client=offer)))
        self.assertEqual(s.handle(packet(Msg.ENGINE_REQ, 2, sha256=link.MODEL, nbytes=link.SIZE)), 'nx4_px_contract')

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
    stack.enter_context(patch.object(link, 'load_timing', return_value=None))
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


def staged_sensor(folder):
  source = Path(__file__).resolve().parents[2] / 'host_sensors.py'
  target = folder / source.name
  target.write_bytes(source.read_bytes().replace(b'\r\n', b'\n'))
  return target


class Display(unittest.TestCase):
  def test_base_usb_before_reader_wrap(self):
    class Base:
      def __init__(self, transport, original):
        self.t = NS(transport=transport)
        self.telemetry = NS(health=object(), original=original)

    tmp = tempfile.TemporaryDirectory()
    self.addCleanup(tmp.cleanup)
    root = Path(tmp.name)
    staged_sensor(root)
    bulk = NS(UsbBulkTransport=Usb)
    with patch.object(link, 'ADDON', root), patch.object(link, 'trusted'), patch.dict(
        sys.modules, {'jetlink.transport.usbbulk': bulk}), patch.object(threading.Thread, 'start') as start:
      cls = link.base_display(Base)
      original = NS(read=lambda: {'temp_c': 65.3})
      self.assertIs(cls(object(), original).telemetry.original, original)
      first = cls(Usb(), original).telemetry.original
      second = cls(Usb(), original).telemetry.original
      start.assert_called_once()
      self.assertIs(first.sensors, second.sensors)
      first.sensors.snapshot = time.monotonic(), dict(gpu_percent=0, power_w=13.1, fan_rpm=0)
      row = second.read()
      self.assertEqual(row['temp_c'], 65.3)
      self.assertEqual(row['carrot_sensors']['fan_rpm'], 0)
      self.assertEqual(row['carrot_sensors']['gpu_percent'], 0)
      self.assertEqual(row['carrot_sensors']['power_w'], 13.1)
      first.sensors.snapshot = time.monotonic() - 4, dict(fan_rpm=2400)
      self.assertEqual(second.read()['carrot_sensors'], {})

  def test_untrusted_sampler_keeps_base(self):
    with patch.object(link, 'trusted', side_effect=ValueError):
      self.assertIs(link.base_display(Session), Session)


class Timing(unittest.TestCase):
  protocol = NS(Msg=Msg, Status=NS(OK=0), unpack_infer_req=struct.Struct('<II').unpack_from,
                unpack_infer_resp=struct.Struct('<IIIII').unpack_from)

  class Reader:
    def _put(self, item):
      return item

  class Wire(Session):
    def __init__(self):
      super().__init__(Usb())
      self.t = Timing.Reader()
      self.t.transport = Usb()
      self.send_lock = threading.Lock()
      self.t.send = Mock()
      self._reset(0)

    def _reset(self, seq):
      self.request = None

    def _send(self, kind, seq, parts=(), flags=0):
      with self.send_lock:
        self.t.send(kind, seq, parts, flags)

    def on_infer(self, req):
      frame, status = Timing.protocol.unpack_infer_req(req.payload)
      header = struct.pack('<IIIII', 0 if status else frame, status, 22000, 250, 23000)
      self._send(Msg.INFER_RESP, req.seq, (header, b'private tensor'), req.flags)

  def setUp(self):
    stack = contextlib.ExitStack()
    self.addCleanup(stack.close)
    stack.enter_context(patch.dict(os.environ, JETLINK_TIMING='1'))
    stack.enter_context(patch.object(link, 'ADDON', Path(__file__).resolve().parents[1]))
    stack.enter_context(patch.object(link, 'trusted'))
    link.load_timing.cache_clear()
    self.addCleanup(link.load_timing.cache_clear)
    # Retain real queue semantics without launching a daemon or touching tmpfs.
    with patch.object(threading.Thread, 'start') as start:
      self.tm = link.load_timing()
      self.assertIs(self.tm, link.load_timing())
      start.assert_called_once()
    self.tm.begin.__globals__['_enabled'] = False
    self.assertEqual(self.tm._writer.path.parent, Path('/run/carrot-jetlink'))
    self.queue = self.tm._writer.pending

  def connect(self, mode='base', sha=install.LS2):
    cls = link.session_type(self.Wire, self.protocol, Usb, mode, LinkError, self.tm)
    session = cls()
    session.request = NS(sha256=sha)
    return session

  def infer(self, s, status=0, flags=0):
    s.handle(NS(msg_type=Msg.INFER_REQ, seq=73, flags=flags, payload=struct.pack('<II', 145, status) + b'private image'))

  def test_all_models_projection_early_replies_and_session_reuse(self):
    for mode, sha in [('base', install.LS2), ('base', 'a' * 64), (PX, link.MODEL), (NOO, link.MODEL)]:
      s = self.connect(mode, sha)
      for status, flags in ((0, 0), (0, 32), (1, 0), (2, 0)):
        self.infer(s, status, flags)
        row = self.queue.get_nowait()
        self.assertEqual((row['schema'], row['mode'], row['model_sha256']), (2, mode, sha))
        self.assertEqual((row['frame_id'], row['wire_seq'], row['status']), (145, 73, status))
        self.assertEqual((row['gpu_us'], row['queue_us'], row['total_us']), (22000, 250, 23000))
        self.assertEqual(s.t.send.call_args.args[3], flags)
        self.assertRegex(row['session_id'], '^[0-9a-f]{32}$')
        self.assertNotIn('private', json.dumps(row))
        self.assertNotIn('runqueue_wait_ns', row)
        self.assertNotIn('send_wait_ns', row)
        self.assertGreaterEqual(row['thread_cpu_ns'], row['send_cpu_ns'])
        if (status, flags) == (0, 0):
          first = row['session_id']
        self.assertEqual(row['session_id'], first)
      s._reset(1)
      s._send(Msg.INFER_RESP, 73, (struct.pack('<IIIII', 145, 1, 0, 0, 0),))
      direct = self.queue.get_nowait()
      self.assertNotEqual(first, direct['session_id'])
      self.assertIsNone(direct['model_sha256'])
      self.assertEqual((direct['frame_id'], direct['wire_seq']), (145, 73))
      self.assertEqual(s.t.send.call_count, 5)
      self.assertTrue(self.queue.empty())

  def test_ls2_confirmation_requires_successful_usb_reply_on_this_activation(self):
    with patch.object(link, 'activation', return_value='12:34'), patch('builtins.print') as log:
      base = self.connect()
      self.infer(base, status=1)
      self.infer(self.connect(sha='f' * 64))
      base.t.transport.peer = 'tcp'
      self.infer(base)
      base.t.transport.peer = 'usb'
      log.assert_not_called()
      self.infer(base)
      self.infer(base)
      log.assert_called_once_with(link.PROBES['base'], '12:34', flush=True)

  def test_aux_lock_and_transport_intervals_are_distinct(self):
    s = self.connect()
    entered, attempt = threading.Event(), threading.Event()
    points = []
    mark = self.tm.mark

    def observe(key):
      mark(key)
      if key == 'send_lock_start_ns' and getattr(self.tm._local, 'row', None) is not None:
        attempt.set()

    def send(kind, *args):
      self.assertTrue(s.send_lock.locked())
      if kind == Msg.PING:
        entered.set()
        attempt.wait(2)
      points.append(time.monotonic_ns())

    s.t.send.side_effect = send
    aux = threading.Thread(target=s._send, args=(Msg.PING, 41))
    with patch.object(self.tm, 'mark', observe):
      aux.start()
      self.assertTrue(entered.wait(2))
      self.infer(s)
      aux.join(2)
    row = self.queue.get_nowait()
    stamps = [row['dispatch_ns'], row['send_start_ns'], row['send_lock_start_ns'], points[0], row['send_lock_ns'],
              row['usb_send_start_ns'], points[1], row['usb_send_done_ns'], row['send_done_ns']]
    self.assertEqual(stamps, sorted(stamps))
    self.assertTrue(self.queue.empty())

  def test_wait_counters_and_send_failure(self):
    s = self.connect()
    s.t.send.side_effect = LinkError('simulated USB failure')
    wait = Mock(side_effect=[10, 12, 21, 24])
    with patch.dict(self.tm.begin.__globals__, _wait=wait), patch.object(self.tm, '_wait', wait), \
         self.assertRaisesRegex(LinkError, 'USB failure'):
      self.infer(s)
    row = self.queue.get_nowait()
    self.assertEqual((row['send_failed'], row['send_wait_ns'], row['runqueue_wait_ns']), (1, 9, 14))
    self.assertFalse(s.send_lock.locked())
    self.assertIsNone(self.tm._local.row)
    s.t.send.assert_called_once()

  def test_only_exact_read_ahead_object_gets_enqueue_time(self):
    class Packet:
      msg_type, seq, flags, payload = Msg.INFER_REQ, 73, 0, struct.pack('<II', 145, 0)

    s = self.connect()
    early, later = Packet(), Packet()
    self.assertIs(s.t._put(later), later)
    s.handle(early)  # queued before the instrumentation was attached
    self.assertNotIn('rx_queued_ns', self.queue.get_nowait())
    s._reset(1)
    s.handle(later)
    row = self.queue.get_nowait()
    self.assertLessEqual(row['rx_queued_ns'], row['dispatch_ns'])
    ref = weakref.ref(later)
    del later
    gc.collect()
    self.assertIsNone(ref())
    ambiguous = Packet()
    s.t._put(ambiguous)
    s.t._put(ambiguous)
    s.handle(ambiguous)
    self.assertNotIn('rx_queued_ns', self.queue.get_nowait())

  def test_slow_retention_boundaries_rotation_and_failure_isolation(self):
    with tempfile.TemporaryDirectory() as temp:
      normal = self.tm.Recorder(Path(temp) / 'normal')
      slow = self.tm.Recorder(Path(temp) / 'slow')
      link.keep_slow(normal, slow)
      normal._append(dict(dispatch_ns=10, send_start_ns=40_000_010, send_done_ns=50_000_009))
      self.assertFalse(slow.path.exists())
      for fields in (dict(send_start_ns=10, send_done_ns=10_000_010),
                     dict(rx_queued_ns=1, dispatch_ns=2, send_done_ns=50_000_001),
                     dict(dispatch_ns=10, send_done_ns=50_000_010), dict(send_failed=1)):
        normal._append(fields)
      self.assertEqual(len(slow.path.read_text().splitlines()), 4)
      slow.limit = slow.path.stat().st_size
      normal._append(dict(send_failed=1))
      self.assertEqual(len(slow.path.with_suffix('.1').read_text().splitlines()), 4)
      with patch.object(slow, '_append', side_effect=OSError('full')):
        normal._append(dict(send_failed=1))
      normal._append({})
      self.assertEqual(json.loads(normal.path.read_text().splitlines()[-1]), {'slow_dropped': 1})

  def test_unavailable_diagnostics_or_full_queue_cannot_stop_replies(self):
    s = self.connect()
    with patch.object(link.os, 'urandom', side_effect=OSError('no entropy')):
      self.infer(s)
    with patch.object(self.tm, 'begin', side_effect=RuntimeError('diagnostics unavailable')):
      self.infer(s)
    self.assertTrue(self.queue.empty())
    for _ in range(self.queue.maxsize + 1):
      self.infer(s)
    self.assertEqual(self.tm._writer.dropped, 1)
    self.assertEqual(s.t.send.call_count, self.queue.maxsize + 3)

  def test_opt_out_or_untrusted_helper_does_not_load(self):
    for value in ('0', '1'):
      link.load_timing.cache_clear()
      with patch.dict(os.environ, JETLINK_TIMING=value), patch.object(link, 'digest', return_value='corrupt'), \
           patch.object(link.runpy, 'run_path') as run:
        self.assertIsNone(link.load_timing())
        run.assert_not_called()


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
    addon = base / 'tools/jetlink/nx4_grid8_v421_bsd'
    self.server = server = base / 'tools/jetlink/server.py'
    self.original = b'if __name__ == "__main__":\n' + install.END
    server.write_bytes(self.original)
    self.store = root / 'nx4-grid8-px421'
    self.store.mkdir()
    self.legacy = server.parent / 'nx4_px_v1'
    self.previous = server.parent / 'nx4_grid8_v1'
    self.previous_store = root / 'nx4-grid8'
    self.px420 = server.parent / 'nx4_grid8_v420_bsd'
    self.store420 = root / 'nx4-grid8-px420'
    self.old = root / 'legacy/candidate'
    self.old.mkdir(parents=True)
    stack.enter_context(patch.multiple(install, ORIGINAL=hashlib.sha256(self.original).hexdigest(),
                                       SERVER=server, BACKUP=addon / 'server.py.original', LEGACY=self.legacy, OLD=self.old,
                                       PREVIOUS=self.previous, PREVIOUS_STORE=self.previous_store, SENSOR_SOURCE=staged_sensor(root),
                                       PX420_ADDON=self.px420, PX420_STORE=self.store420,
                                       TIMING_SOURCE=Path(__file__).resolve().parents[1] / 'frame_timing.py',
                                       MODULE=addon / 'nx4_px_link.py', link=link))
    stack.enter_context(patch.multiple(link, HOST=root, DATA=root, STORE=self.store, BASE=base, TOOLS=server.parent, ADDON=addon))
    stack.enter_context(patch.object(install, 'trusted'))
    trusted = link.trusted
    stack.enter_context(patch.object(link, 'trusted', side_effect=lambda path: path.lstat()
                                     if path in (addon, self.previous, self.px420) or path.parent in (addon, self.previous, self.px420) else trusted(path)))
    stack.enter_context(patch.object(link, 'check_gate'))
    self.stopped = stack.enter_context(patch.object(install, 'stopped'))
    self.validate = stack.enter_context(patch.object(link, 'validate'))

  def old_entry(self):
    self.legacy.mkdir()
    (self.legacy / 'server.py.original').write_bytes(self.original)
    old = install.patched(self.original).replace(b'/nx4_grid8_v421_bsd/', b'/nx4_px_v1/')
    self.server.write_bytes(old)
    return old

  def test_check_install_upgrade_repeat_and_remove_without_candidate(self):
    self.old_entry()
    install.install('check', 1)
    self.assertFalse(link.ADDON.exists())
    install.install('install', 1)
    install.install('install', 1)
    self.assertEqual(install.BACKUP.read_bytes(), self.original)
    self.assertEqual((link.ADDON / 'frame_timing.py').read_bytes(), install.TIMING_SOURCE.read_bytes())
    self.assertEqual(self.server.read_bytes(), install.patched(self.original))
    self.validate.side_effect = ValueError('missing candidate')
    install.install('remove', 1)
    self.assertEqual(self.server.read_bytes(), self.original)

  def test_packaged_sampler_and_installer(self):
    import runpy
    import tarfile
    package = runpy.run_path(str(Path(__file__).resolve().parents[1] / 'package_selector.py'))
    dest = self.root / 'test.tar'
    package['build'](dest)
    with tarfile.open(dest) as archive:
      source = archive.extractfile('grid8-timing/host_sensors.py').read()
      self.assertEqual(hashlib.sha256(source).hexdigest(), link.SENSOR_SHA)
      self.assertEqual(source, install.addon_files()[link.ADDON / 'host_sensors.py'])

  def test_bad_sensor_digest(self):
    with patch.object(install, 'SENSOR_SOURCE', install.TIMING_SOURCE), self.assertRaisesRegex(ValueError, 'incorrect host_sensors'):
      install.addon_files()

  def test_timing_integrity_before_and_after_install_and_independent_recovery(self):
    old = self.old_entry()
    invalid = self.root / 'invalid.py'
    invalid.write_bytes(b'pass\n')
    with patch.object(install, 'TIMING_SOURCE', invalid), self.assertRaisesRegex(ValueError, 'incorrect frame_timing'):
      install.install('install', 1)
    self.assertEqual(self.server.read_bytes(), old)
    self.assertFalse(link.ADDON.exists())
    install.install('install', 1)
    module = link.ADDON / 'frame_timing.py'
    module.write_bytes(invalid.read_bytes())
    for action in ('check', 'install'):
      with self.assertRaisesRegex(ValueError, 'extension differs'):
        install.install(action, 1)
    with self.assertRaisesRegex(ValueError, 'extension differs'):
      install.retire(1)
    module.unlink()
    with patch.object(install, 'TIMING_SOURCE', module):
      install.install('remove', 1)
    self.assertEqual(self.server.read_bytes(), self.original)

  def test_post_install_failure_restores_exact_previous_hook(self):
    old = self.old_entry()
    self.validate.side_effect = [None, None, ValueError('gate lost')]
    with self.assertRaises(ValueError):
      install.install('install', 1)
    self.assertEqual(self.server.read_bytes(), old)

  def previous_entry(self, *, px420=False):
    folder = self.px420 if px420 else self.previous
    folder.mkdir()
    (folder / 'server.py.original').write_bytes(self.original)
    module = folder / 'nx4_px_link.py'
    module.write_bytes(b'# previous selector')
    for name, source in install.addon_files().items():
      if name.name != module.name:
        (folder / name.name).write_bytes(source)
    selectors = install.PX420_SELECTORS if px420 else install.PREVIOUS_SELECTORS
    allow = patch.dict(selectors, {link.digest(module): install.DISPLAY})
    allow.start()
    self.addCleanup(allow.stop)
    hook = install.px420_hook if px420 else install.previous_hook
    previous = hook(install.patched(self.original))
    self.server.write_bytes(previous)
    return previous

  def test_407_to_421_failure_restore_rollback_and_v8_recovery(self):
    old = self.previous_entry()
    before = {p: p.read_bytes() for p in self.previous.iterdir()}
    self.validate.side_effect = [None, None, ValueError('post-install failure')]
    with self.assertRaisesRegex(ValueError, 'post-install failure'):
      install.install('install', 1)
    self.assertEqual(self.server.read_bytes(), old)
    self.validate.side_effect = None
    install.install('install', 1)
    current = self.server.read_bytes()
    self.assertIn(b'/nx4_grid8_v421_bsd/', current)
    self.assertEqual(before, {p: p.read_bytes() for p in self.previous.iterdir()})
    self.validate.side_effect = ValueError('4.2.1 unavailable')
    with patch.object(install, 'verify_previous', side_effect=ValueError('bad 4.0.7 cache')):
      with self.assertRaisesRegex(ValueError, 'bad 4.0.7 cache'):
        install.install('rollback-407', 1)
    self.assertEqual(self.server.read_bytes(), current)
    with patch.object(install, 'verify_previous'):
      install.install('rollback-407', 1)
    self.assertEqual(self.server.read_bytes(), old)
    install.install('remove', 1)
    self.assertEqual(self.server.read_bytes(), self.original)

  def test_px420_rollback_works_without_421_and_stays_separate_from_407(self):
    old = self.previous_entry(px420=True)
    before = {p: p.read_bytes() for p in self.px420.iterdir()}
    self.assertEqual(install.migration_store(), self.store420)
    with patch.object(install, 'verify_previous') as verify:
      self.validate.side_effect = [None, None, ValueError('post-install failure')]
      with self.assertRaisesRegex(ValueError, 'post-install failure'):
        install.install('install', 1)
      self.assertEqual(self.server.read_bytes(), old)
      self.validate.side_effect = None
      install.install('install', 1)
      self.assertIn(b'/nx4_grid8_v421_bsd/', self.server.read_bytes())
      self.validate.side_effect = ValueError('4.2.1 unavailable')
      install.install('rollback-420', 1)
      self.assertEqual(self.server.read_bytes(), old)
      self.assertEqual(before, {p: p.read_bytes() for p in self.px420.iterdir()})
      self.assertTrue(all(c.args == (self.store420,) for c in verify.call_args_list))
      (self.px420 / 'nx4_px_link.py').write_bytes(b'# modified')
      with self.assertRaisesRegex(ValueError, 'unknown 4.2.0'):
        install.install('install', 1)
      self.assertEqual(self.server.read_bytes(), old)

  def test_untrusted_prior_selector_or_missing_helper_never_reactivated(self):
    self.previous_entry()
    install.install('install', 1)
    current = self.server.read_bytes()
    for name in ('host_sensors.py', 'frame_timing.py', 'nx4_px_link.py', 'server.py.original'):
      path = self.previous / name
      original = path.read_bytes()
      path.write_bytes(b'changed')
      with self.assertRaises(ValueError):
        install.install('rollback-407', 1)
      self.assertEqual(self.server.read_bytes(), current)
      path.write_bytes(original)

  def test_migrate_407_uses_isolated_plan_and_probes_both_before_publish(self):
    self.check_migration(px420=False)

  def test_migrate_420_uses_isolated_plan_and_probes_both_before_publish(self):
    self.check_migration(px420=True)

  def check_migration(self, *, px420):
    old = self.previous_entry(px420=px420)
    source = self.store420 if px420 else self.previous_store
    self.store.rmdir()
    plan = source / link.ENGINE
    plan.parent.mkdir(parents=True)
    plan.write_bytes(b'old engine')
    plan.with_suffix('.json').write_bytes(b'metadata')
    (source / 'prepared.json').write_text(json.dumps({'sha256': link.digest(plan)}))
    original = plan.stat()
    with patch.object(install, 'verify_previous') as verify, patch.object(install, 'unpack'), \
         patch.object(link.pwd, 'getpwnam', return_value=NS(pw_uid=123, pw_gid=123)), \
         patch.object(install.os, 'chown'), patch.object(install.shutil, 'disk_usage', return_value=NS(free=3 << 30)), \
         patch.object(link, 'runtime_marks', return_value={}), patch.object(link, 'trusted', side_effect=lambda p: p.lstat()), \
         patch.object(install, 'worker') as worker:
      worker.side_effect = [None, RuntimeError('NOO probe failed')]
      with self.assertRaisesRegex(RuntimeError, 'NOO probe failed'):
        install.prepare(self.root, None, 1)
      self.assertFalse(self.store.exists())
      self.assertEqual(self.server.read_bytes(), old)
      worker.reset_mock(side_effect=True)
      install.prepare(self.root, None, 1)
      self.assertEqual([c.args for c in verify.call_args_list], [(source,), (source,)])
      self.assertEqual([c.args[1:4] for c in worker.call_args_list], [('probe', PX, None), ('probe', NOO, None)])
    self.assertEqual(plan.stat().st_ctime_ns, original.st_ctime_ns)
    self.assertFalse(plan.samefile(self.store / link.ENGINE))
    self.assertEqual((self.store / link.ENGINE).read_bytes(), b'old engine')
    self.assertEqual(plan.read_bytes(), b'old engine')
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
    success = link.PROBES[PX] + ' ' + link.activation() + '\n'
    restored = link.PROBES['base'] + ' ' + link.activation() + '\n'
    with patch.object(install.subprocess, 'check_output', return_value='NX4_GRID8_PX407_CCNC_OK\n' + restored + success) as journal:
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

  def test_retire_420_requires_both_live_profiles_then_ls2_and_removes_only_old_px(self):
    self.previous_entry(px420=True)
    old = self.store420 / 'parallax420'
    (old / 'runtime').mkdir(parents=True)
    model = old / 'runtime/policy'
    model.write_bytes(b'old policy')
    (old / 'nx4-manifest.json').write_text(json.dumps({'files': {'policy': link.digest(model)}}))
    keep = [self.store420 / p for p in ('ccnc_models', NOO, 'cache', 'retired-3104', 'prepared.json')]
    for p in keep:
      p.write_bytes(b'preserved')
    (self.root / 'cache').mkdir()
    last = self.root / 'cache/last-loaded.json'
    last.write_text(json.dumps({'sha256': install.LS2}))
    with patch.object(install, 'verify_previous') as verify, patch.object(link, 'trusted', side_effect=lambda p: p.lstat()), \
         patch.object(install.subprocess, 'check_output') as journal:
      with self.assertRaisesRegex(ValueError, 'install 4.2.1 first'):
        install.retire_420(1)
      install.install('install', 1)
      self.assertTrue(model.exists())
      tag = link.activation()
      px, noo, ls2 = (link.PROBES[k] + ' ' + tag + '\n' for k in (PX, NOO, 'base'))
      good = px + noo + ls2
      for wrong in ('', px + ls2, noo + ls2, ls2 + px + noo, good + px, good.replace(tag, '1:0')):
        journal.return_value = wrong
        with self.assertRaisesRegex(ValueError, 'this boot'):
          install.retire_420(1)
        self.assertTrue(model.exists())
      journal.return_value = good
      last.write_text('{}')
      with self.assertRaisesRegex(ValueError, 'LS2'):
        install.retire_420(1)
      last.write_text(json.dumps({'sha256': install.LS2}))
      verify.side_effect = ValueError('old files changed')
      with self.assertRaisesRegex(ValueError, 'old files changed'):
        install.retire_420(1)
      verify.side_effect = None
      extra = old / 'untracked'
      extra.symlink_to(keep[0])
      with self.assertRaisesRegex(ValueError, 'unknown 4.2.0'):
        install.retire_420(1)
      self.assertTrue(model.exists())
      extra.unlink()
      self.stopped.side_effect = ValueError('service restarted')
      with self.assertRaisesRegex(ValueError, 'service restarted'):
        install.retire_420(1)
      self.assertTrue(model.exists())
      self.stopped.side_effect = None
      install.retire_420(1)
      self.assertFalse(old.exists())
      self.assertTrue(all(p.read_bytes() == b'preserved' for p in keep))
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
