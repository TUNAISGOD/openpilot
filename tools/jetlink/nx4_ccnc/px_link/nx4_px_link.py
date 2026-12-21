"""USB v2 Grid8 selector for the protected NX4 memfix release only."""
from collections import deque
from functools import cache
import hashlib
import json
import os
from pathlib import Path
import platform
import pwd
import re
import runpy
import signal
import stat
import sys
import time
from types import SimpleNamespace
import weakref

HOST = Path('/opt/carrot-jetlink')
V8 = '84087a5b78118acc40234bfd8ef64235421f1aab'
BASE = HOST / 'releases' / (V8 + '-memfix')
TOOLS = BASE / 'tools/jetlink'
ADDON = TOOLS / 'nx4_grid8_v421_bsd'
SENSOR_SHA = 'aed7d735e767607a202c9e714295e54fe64db63d660c1f51a2a586adffd9a790'
TIMING_SHA = 'd95b316e042b18d4bdc73ca17f18bbbc40a8691868b3da01262b5dceed231f07'
DATA = Path('/run/carrot-data')
STORE = DATA / 'nx4-grid8-px421'
MODEL = '74830595ed4276e9b897b3a38bb214f93fa58e684e1d1ccd3ee47241813e8be9'
SIZE = 766236295
SPEC = '50f643820370cb61799f1c871b71ee3753ba517cc5e00a5813b1065a84cd2900'
TAG = 'trt10.3.0.Orin-sm87'
ENGINE = Path('cache/engines') / (MODEL[:16] + '.' + TAG + '.plan')
GRAPH = 'openpilot/selfdrive/modeld/jetlink/jetson_model.json'
LIB = 'third_party/jetlink/jetlink'
AUX = {'ccnc_lane_aux.py': 'acbe9f5c8be75e498c12afae793e59455f0f76dad92e58d962de65b88beb08b0',
       'lane_strip_v4.onnx': '4a41cd4dcb8b4778264508c6924661cd449017243a5ee456a0d0232e91d840fb'}
PX = 'parallax421'
NOO = 'springbock_noo_v8'
LS2 = '27760d1f4b506c4003d8e9a3b802b5c7eb755762c723b09056dbf0f9ad4cc9f7'
PROBES = {PX: 'NX4_GRID8_PX421_CCNC_OK', NOO: 'NX4_GRID8_PX421_NOO420_CCNC_OK', 'base': 'NX4_GRID8_PX421_LS2_OK'}
WIRE = {PX: 'carrot_parallax_v421_bsd', NOO: 'carrot_springbock_noo_v8_px420_bsd'}
POLICY_PREFIXES = ('carrot_parallax_', 'carrot_springbock_noo_')
SOURCES = {PX: 'a13462183fecceab35199ae8169fa4d896ede6a1', NOO: '8259e3e08d88c8cd92d128e48feec5351acb3869'}
MANIFESTS = {PX: 'b0d6fcf8fce35de059958ad0b5d8a4e9cf840223ba26eefeb41bfb2fdc772a8b',
             NOO: 'e5dfad6da4e1fba022519d6355a945ddb5b50b6f241807a18c67f6ad921be0be'}
CAP = 'tuna_nx4_px_v1'
READY = 'tuna_nx4_grid8_v421_bsd'
READY_420 = 'tuna_nx4_grid8_v420_bsd'
SELECT = 'tuna_nx4_select_v1'
PARKED = 'tuna_nx4_parked'
BASE_ARGS = ['--backend', 'trt', '--transport', 'usb', '--cache', str(HOST / 'cache'),
             '--control-socket', '/run/carrot-jetlink/control.sock']


def require(ok, detail):
  if not ok:
    raise ValueError(str(detail))


def digest(path):
  require(path.is_file() and not path.is_symlink(), path)
  h = hashlib.sha256()
  with path.open('rb') as stream:
    for buf in iter(lambda: stream.read(1024 * 1024), b''):
      h.update(buf)
  return h.hexdigest()


def check_gate():
  require(platform.machine() == 'aarch64' and Path('/etc/nv_tegra_release').read_text().startswith(
    '# R36 (release), REVISION: 4.7,'), 'Jetson L4T 36.4.7 required')
  require((HOST / 'current').resolve(strict=True) == BASE and (BASE / 'SOURCE_COMMIT').read_text().strip() == V8,
          'not the NX4 memfix release')
  require((HOST / 'boot-update-required').is_file() and (HOST / 'protected-runtime.json').is_file()
          and json.loads(Path('/run/carrot-storage.json').read_bytes())['state'] == 'protected'
          and DATA.is_mount() and not DATA.is_symlink(), 'storage/gate')
  ready = json.loads(Path('/run/carrot-jetlink-boot-ready.json').read_bytes())
  require(ready['boot_id'] == Path('/proc/sys/kernel/random/boot_id').read_text().strip()
          and ready['source_commit'] == V8, 'V8 boot not approved')
  for name in ('transaction.json', 'pending.json'):
    require(not os.path.lexists(HOST / 'updates' / name), 'update pending')
  for name, sha in AUX.items():
    require(digest(TOOLS / name) == sha, name)


def trusted(path):
  st = path.lstat()
  require(path.resolve(strict=True) == path and st.st_uid == 0 and not st.st_mode & 0o022
          and (stat.S_ISDIR(st.st_mode) or (stat.S_ISREG(st.st_mode) and st.st_nlink == 1)), path)
  return st


def mark(path):
  st = trusted(path)
  require(stat.S_ISREG(st.st_mode) and st.st_size > 0, path)
  return [st.st_ino, st.st_size, st.st_ctime_ns]


def inventory(runtime):
  return {str(p.relative_to(runtime)): 'link:' + os.readlink(p) if p.is_symlink() else digest(p)
          for p in runtime.rglob('*') if p.is_symlink() or not p.is_dir()}


def check_runtime(root, mode):
  verify_tree(root, mode, SOURCES[mode], MANIFESTS[mode])


def verify_tree(root, mode, source, manifest_sha):
  folder = root / mode
  runtime = folder / 'runtime'
  manifest = folder / 'nx4-manifest.json'
  require(digest(manifest) == manifest_sha, manifest)
  files = json.loads(manifest.read_bytes())['files']
  require(inventory(runtime) == files, 'Grid8 runtime changed: ' + mode)
  require((runtime / 'SOURCE_COMMIT').read_text().strip() == source, 'Grid8 source')
  for name, sha in AUX.items():
    require(files[LIB + '/server/' + name] == sha, name)
  for p in (folder, manifest, runtime, *runtime.rglob('*')):
    if not p.is_symlink():
      trusted(p)


def runtime_marks(root, mode):
  runtime = root / mode / 'runtime'
  files = ['tools/jetlink/server.py', 'SOURCE_COMMIT', GRAPH, 'openpilot/selfdrive/modeld/parallax/heads/parallax_v4.npz',
           LIB + '/parallax_wire.py', LIB + '/server/session.py', *(LIB + '/server/' + name for name in AUX)]
  for name in ('turn.plan', 'curb.plan'):
    key = LIB + '/' + name
    if mode == NOO:
      files.append(key)
    else:
      require(not os.path.lexists(runtime / key), 'unexpected NOO engine')
  return {key: mark(runtime / key) for key in files}


def validate(mode, *, full=False, root=None):
  root = STORE if root is None else root
  check_gate()
  require(mode in WIRE, 'unknown Grid8 profile')
  check_cache(root, mode, full=full)
  if full:
    check_runtime(root, mode)


def check_cache(root, mode, *, full):
  for p in (root, root / 'cache', root / 'cache/engines', root / 'cache/models', root / 'prepared.json', root / mode):
    trusted(p)
  aux = root / 'ccnc_models'
  require(aux.resolve(strict=True) == aux and aux.is_dir() and aux.stat().st_uid == pwd.getpwnam('jetlink').pw_uid, aux)
  plan = root / ENGINE
  proof = json.loads((root / 'prepared.json').read_bytes())
  require(proof['plan'] == mark(plan) and proof['profiles'][mode] == runtime_marks(root, mode),
          'Grid8 artifacts changed; prepare again')
  require(list(plan.parent.glob('*.plan')) == [plan] and not any((root / 'cache/models').iterdir()), 'mixed cache')
  sidecar = plan.with_suffix('.json')
  preload = root / 'cache/last-loaded.json'
  trusted(sidecar)
  trusted(preload)
  meta = json.loads(sidecar.read_bytes())
  spec = meta['spec']
  require(meta['backend'] == 'trt' and meta['trt_version'] == '10.3.0' and meta['device'] == 'Orin-sm87'
          and hashlib.sha256(json.dumps(spec, sort_keys=True, separators=(',', ':')).encode()).hexdigest() == SPEC
          and spec == json.loads((root / mode / 'runtime' / GRAPH).read_bytes()), 'Grid8 engine contract')
  require(json.loads(preload.read_bytes()) == {'sha256': MODEL, 'frame_skip': 4, 'backend': 'trt'}, 'Grid8 preload')
  if full:
    require(digest(plan) == proof['sha256'], 'Grid8 plan checksum')


def available():
  ready = []
  for mode in WIRE:
    try:
      validate(mode)
    except Exception as exc:
      print('NX4 unavailable:', mode, exc, flush=True)
    else:
      ready.append(mode)
  return ready


class Switch(BaseException):
  """Escape the session's bad-message handler, unwinding USB and GPU cleanup."""


def request(msg):
  if len(msg.payload) <= 4096:
    try:
      obj = json.loads(bytes(msg.payload))
      if isinstance(obj, dict):
        return obj
    except (ValueError, RecursionError):
      pass
  return {}


def keep_slow(writer, slow):
  # Both files are written by the same background worker. A slow-log failure
  # must not put the main writer into its one-second error backoff.
  primary = writer._append

  def append(row):
    if slow.dropped:
      row['slow_dropped'] = slow.dropped
    primary(row)
    try:
      end = row.get('send_done_ns', 0)
      start = row.get('rx_queued_ns', row.get('dispatch_ns', end))
      if row.get('send_failed') or end - row.get('send_start_ns', end) >= 10_000_000 or end - start >= 50_000_000:
        slow._append(row)
    except Exception:
      slow.dropped += 1

  writer._append = append


@cache
def load_timing():
  # frame_timing starts its own bounded writer at import. Load only once, after
  # the boot gate, never in the installer or while probing the engine.
  if os.environ.get('JETLINK_TIMING') == '0':
    return None
  try:
    path = ADDON / 'frame_timing.py'
    trusted(ADDON)
    trusted(path)
    require(digest(path) == TIMING_SHA, 'timing module changed')
    timing = SimpleNamespace(**runpy.run_path(str(path)))
    require(timing._writer is not None, 'writer unavailable')
    # logind removes the service user's /dev/shm files at SSH logout.
    # The service owns this private tmpfs directory throughout model switches.
    timing._writer.path = Path('/run/carrot-jetlink') / timing._writer.path.name
    slow = timing._writer.path.with_name('jetlink-timing-slow-%d.jsonl' % os.geteuid())
    keep_slow(timing._writer, timing.Recorder(slow, limit=1 << 20))
    return timing
  except Exception as exc:
    print('NX4 timing disabled:', exc, flush=True)
    return None


def observe_reader(reader, infer, stamps):
  # The read-ahead worker may have started before we attach. Match only the
  # same logical Message object (after chunk assembly), never just its seq.
  put = weakref.WeakMethod(reader._put)

  def enqueue(item):
    try:
      if item.msg_type == infer:
        stamps.append((weakref.ref(item), item.seq, time.monotonic_ns()))
    except Exception:
      pass
    return put()(item)

  reader._put = enqueue


def timed_session(parent, protocol, mode, timing):
  # All three Session._send implementations have exactly one statement
  # inside this lock: self.t.send(kind, seq, parts, flags). Bracket that call
  # without replacing the transport or skipping the Carrot/CCNC wrappers.
  class SendLock:
    def __init__(self, lock):
      self.lock = lock

    def __getattr__(self, name):
      return getattr(self.lock, name)

    def __enter__(self):
      timing.mark('send_lock_start_ns')
      result = self.lock.__enter__()
      try:
        timing.mark('send_lock_ns')
        timing.mark('usb_send_start_ns')
        return result
      except BaseException:
        self.lock.release()
        raise

    def __exit__(self, *args):
      try:
        timing.mark('usb_send_done_ns')
      finally:
        self.lock.__exit__(*args)

  class Timed(parent):
    def __init__(self, *args, **kwargs):
      super().__init__(*args, **kwargs)
      self.send_lock = SendLock(self.send_lock)
      self._rx = deque(maxlen=4)  # two queued, one dispatching, one waiting for room
      try:
        observe_reader(self.t, protocol.Msg.INFER_REQ, self._rx)
      except Exception:
        pass

    def _reset(self, seq):
      super()._reset(seq)
      # A HELLO may recycle both frame and wire numbers without a reconnect.
      self._timing_session = None

    def _begin_timing(self, seq):
      try:
        timing.begin(self.t, seq)
        row = timing._local.row
        if row is not None:
          if not getattr(self, '_timing_session', None):
            self._timing_session = os.urandom(16).hex()
          sha = getattr(getattr(self, 'request', None), 'sha256', None)
          row.update(schema=2, mode=mode, session_id=self._timing_session,
                     model_sha256=sha.lower() if isinstance(sha, str) and re.fullmatch('[a-fA-F0-9]{64}', sha) else None)
        return row
      except Exception:
        timing._local.row = None
        return None

    def on_infer(self, packet):
      row = self._begin_timing(packet.seq)
      try:
        stamps = [ns for ref, seq, ns in tuple(self._rx) if ref() is packet and seq == packet.seq]
        if row is not None and len(stamps) == 1 and stamps[0] <= row['dispatch_ns']:
          row['rx_queued_ns'] = stamps[0]
        # NOT_READY and BAD_SHAPE can reply with frame 0 even for valid headers.
        timing.identify(protocol.unpack_infer_req(packet.payload)[0])
      except Exception:
        pass
      try:
        return super().on_infer(packet)
      finally:
        timing.finish()

    def _send(self, kind, seq, parts=(), flags=0):
      if kind != protocol.Msg.INFER_RESP:
        return super()._send(kind, seq, parts, flags)
      row = getattr(timing._local, 'row', None)
      direct = row is None
      if direct:
        row = self._begin_timing(seq)
      if row is None:
        return super()._send(kind, seq, parts, flags)
      cpu = wait = None
      try:
        frame, status, gpu, queue, total = protocol.unpack_infer_resp(parts[0])
        row.setdefault('frame_id', frame)
        row.update(wire_seq=seq, status=status, gpu_us=gpu, queue_us=queue, total_us=total)
        wait = timing._wait()
        cpu = time.thread_time_ns()
      except Exception:
        pass
      timing.mark('send_start_ns')
      try:
        return super()._send(kind, seq, parts, flags)
      except BaseException:
        row['send_failed'] = 1
        raise
      finally:
        timing.mark('send_done_ns')
        try:
          if cpu is not None:
            row['send_cpu_ns'] = time.thread_time_ns() - cpu
          if wait is not None:
            end = timing._wait()
            if end is not None and end >= wait:
              row['send_wait_ns'] = end - wait
        except Exception:
          pass
        if direct:
          timing.finish()

  return Timed


def activation():
  # A re-install or rollback atomically replaces this file. Never accept a
  # successful probe recorded before this particular activation.
  st = (TOOLS / 'server.py').stat()
  return f'{st.st_ino}:{st.st_ctime_ns}'


def session_type(parent, protocol, usb_type, mode, link_error, timing=None):
  msg = protocol.Msg
  grid = mode in WIRE
  require(grid or mode == 'base', 'unexpected runtime')
  try:
    generation = activation()
  except OSError:
    generation = None  # Missing cleanup evidence must not interrupt inference.

  class Selector(parent):
    _offer = None
    _nonce = None
    _target = None
    _inventory = READY_420
    _nx4_policy = False
    _driving = False
    _lane_ok = _forecast_ok = _observed = False

    def _usb2(self):
      transport = getattr(self.t, 'transport', self.t)
      return (isinstance(transport, usb_type) and transport.protocol_version == 2
              and getattr(transport, 'peer', None) == 'usb')

    def on_infer(self, packet):
      # The candidate may assemble a chunked frame inside its own handle().
      self._offer = None
      self._driving = True
      return super().on_infer(packet)

    def _start_ccnc(self):
      super()._start_ccnc()
      if not grid or self._ccnc is None:
        return
      from jetlink.server import ccnc_lane_aux as aux
      worker = self._ccnc
      send = worker.send
      self._lane_ok = self._forecast_ok = self._observed = False

      def observe(kind, seq, parts):
        send(kind, seq, parts)
        if kind == aux.RESPONSE and not self._lane_ok and self._ccnc is worker:
          head = aux.decode(parts[0])[0]
          if head.get('ok') is True and {o['name'] for o in head['outputs']} == {'color', 'type'}:
            self._lane_ok = True
            self._report_probe()

      worker.send = observe

    def _report_probe(self):
      if generation and self._lane_ok and self._forecast_ok and not self._observed:
        self._observed = True
        print(PROBES[mode], generation, flush=True)

    def _send(self, kind, seq, parts=(), flags=0):
      result = super()._send(kind, seq, parts, flags)
      # Keep the evidence in the boot journal. Never write to disk per frame.
      if (grid and kind == msg.INFER_RESP and self._nx4_policy and not self._forecast_ok
          and protocol.unpack_infer_resp(parts[0])[1] == protocol.Status.OK
          and len(parts) >= 2 and len(parts[1]) > 2066 and parts[1][2066] == 2):
        self._forecast_ok = True
        self._report_probe()
      elif (not grid and kind == msg.INFER_RESP and generation and not self._observed
            and getattr(getattr(self, 'request', None), 'sha256', None) == LS2
            and self._usb2() and self.lane_aux.enabled and protocol.unpack_infer_resp(parts[0])[1] == protocol.Status.OK):
        self._observed = True
        print(PROBES['base'], generation, flush=True)
      return result

    def _send_json(self, kind, seq, obj, flags=0):
      if kind == msg.HELLO_RESP and grid and not self._usb2():
        self._nx4_policy = self._parallax_negotiated = False
        obj = {key: v for key, v in obj.items() if not key.startswith(POLICY_PREFIXES)}
      if kind == msg.HELLO_RESP and self._usb2():
        # The V8 wrapper adds both AUX flags one level later from this same worker.
        aux = (obj.get('carrot_aux_v1') is True and obj.get('carrot_aux_v2') is True) if grid else self.lane_aux.enabled
        ready = available() if aux else []
        if grid:
          self._nx4_policy = self._nx4_policy and mode in ready and obj.get(WIRE[mode]) == SPEC
          if not self._nx4_policy:
            # The official NOO server can also echo standard Parallax. NX4
            # requires a parked handover to its separate standard runtime.
            obj = {key: v for key, v in obj.items() if not key.startswith(POLICY_PREFIXES)}
            self._parallax_negotiated = False
            self._standard_on_noo = False
          if mode not in ready and not self._driving:
            raise Switch('base')
        # A request for a different policy still needs to discover the current
        # runtime and get back to V8. Only ENGINE_REQ requires a matching echo.
        if aux or grid:
          # During staggered updates a 4.2.0 comma can still use the exact
          # same NOO runtime. Never offer it the new standalone policy.
          if self._inventory == READY_420:
            ready = [key for key in ready if key == NOO]
          obj = {**obj, CAP: mode, self._inventory: ready}
          if self._nonce:
            self._offer = (seq, self._nonce, ready, self._target)
      return super()._send_json(kind, seq, obj, flags)

    def handle(self, packet):
      kind = packet.msg_type
      previous, self._offer = self._offer, None
      if kind == msg.INFER_REQ:
        self._driving = True  # Sticky even when _greet resets frame counters.
      elif kind == msg.HELLO_REQ:
        obj = request(packet)
        client = obj.get('client')
        client = client if isinstance(client, dict) else {}
        nonce = client.get('nonce')
        if client.get('name') != 'jetlinkd-rs' or not isinstance(nonce, str) or not nonce:
          nonce = None
        self._nx4_policy = False
        self._nonce = None
        self._inventory = READY if client.get(READY) is True else READY_420
        policies = {k: v for k, v in client.items() if k.startswith(POLICY_PREFIXES)}
        self._target = next((key for key, wire in WIRE.items() if policies == {wire: SPEC}), None)
        if self._inventory == READY_420 and self._target == PX:
          self._target = None
        if SELECT in obj or PARKED in obj:
          target = obj.get(SELECT)
          if (not previous or not self._usb2() or packet.seq != previous[0] + 1 or nonce != previous[1]
              or obj.get(PARKED) is not True or target == mode
              or (target != 'base' and (target not in previous[2] or target != previous[3] or target != self._target))):
            return self._error(packet.seq, 'nx4_invalid_switch')
          if target != 'base':
            try:
              validate(target)
            except Exception as exc:
              return self._error(packet.seq, 'nx4_unavailable', str(exc))
          if self._driving:
            # Neither a target nor parking permission survives this disconnect.
            raise link_error('NX4 requires a fresh USB session after inference')
          raise Switch(target)
        self._nonce = nonce
        self._nx4_policy = bool(grid and nonce and self._usb2() and self._target == mode)
      elif kind == msg.ENGINE_REQ:
        obj = request(packet)
        if grid:
          if (not self._usb2() or not self._nx4_policy or not self._parallax_negotiated or self._ccnc is None
              or obj.get('sha256') != MODEL or obj.get('nbytes') != SIZE or obj.get('frame_skip', 4) != 4):
            return self._error(packet.seq, 'nx4_px_contract')
          try:
            validate(mode)
          except Exception as exc:
            return self._error(packet.seq, 'nx4_unavailable', str(exc))
        elif not obj or str(obj.get('sha256', '')).lower().startswith(MODEL[:16]):
          return self._error(packet.seq, 'nx4_px_separate_cache')
      elif grid and kind in (msg.UPLOAD_CHUNK, msg.UPLOAD_DONE):
        return self._error(packet.seq, 'nx4_px_prebuilt_only')
      return super().handle(packet)

  return Selector if timing is None else timed_session(Selector, protocol, mode, timing)


def serve(server):
  try:
    return server.main()
  except Switch as switch:
    target, = switch.args
    if target == 'base':
      print('NX4 returning to V8', flush=True)
      return 0  # Restart=always starts the original V8 boot gate.
    require(target in WIRE, 'unexpected target')
    print('NX4 switching to', target, flush=True)
    os.execv(sys.executable, [sys.executable, '-I', '-B', str(ADDON / 'nx4_px_link.py'), target])


def base_display(parent):
  # Only V8 lacks the USB sampler. Grid8 bundles already attach it in main.
  try:
    path = ADDON / 'host_sensors.py'
    trusted(ADDON)
    trusted(path)
    require(digest(path) == SENSOR_SHA, 'sensor module changed')
    attach_sensors = runpy.run_path(str(path))['attach_sensors']
  except Exception:
    print('NX4 USB display sensors unavailable', flush=True)
    return parent

  class DisplaySession(parent):
    def __init__(self, transport, *args, **kwargs):
      super().__init__(transport, *args, **kwargs)
      # The parent has wrapped self.t in VersionedReader. Keep the raw USB
      # argument for the sampler's transport check and never wrap host telemetry.
      try:
        attach_sensors(self.telemetry, transport)
      except Exception:
        print('NX4 USB sensor attachment failed', flush=True)

  return DisplaySession


def attach(server, parent, protocol):
  # Called only by the local V8 entry point after its unmodified boot gate.
  from jetlink.transport.usbbulk import UsbBulkTransport
  require(os.getuid() == pwd.getpwnam('jetlink').pw_uid and sys.argv[1:] == BASE_ARGS, 'service arguments')
  check_gate()
  server.Session = session_type(base_display(parent), protocol, UsbBulkTransport, 'base', server.LinkError, load_timing())
  return lambda: serve(server)


def grid8(mode):
  require(os.getuid() == pwd.getpwnam('jetlink').pw_uid and Path(__file__).resolve() == ADDON / 'nx4_px_link.py',
          'installed selector required')
  validate(mode)
  check_runtime(STORE, mode)
  runtime = STORE / mode / 'runtime'
  cache = STORE / 'cache'
  os.chdir(runtime)
  os.environ.update(CCNC_AUX_MODEL_DIR=str(STORE / 'ccnc_models'), CCNC_AUX_GPU='0', JETLINK_CACHE=str(cache),
                    OPENBLAS_NUM_THREADS='1', OMP_NUM_THREADS='1')
  # Only import classes, never a candidate updater, stock boot or CAN driver setup.
  entry = runtime / 'tools/jetlink/server.py'
  sys.argv = [str(entry), '--backend', 'trt', '--transport', 'usb', '--cache', str(cache)]
  ns = runpy.run_path(str(entry))
  from jetlink import parallax_wire as px
  from jetlink.transport.usbbulk import UsbBulkTransport
  require(px.CAPABILITY == WIRE[mode] and px.SPEC_SHA == SPEC and px.MODEL_SHA == MODEL, 'wrong Grid8 policy')
  server = ns['server']
  server.Session = session_type(ns['CarrotSession'], ns['P'], UsbBulkTransport, mode, server.LinkError, load_timing())

  class PrebuiltHost(server.EngineHost):
    def _load_engine(self, artifact):
      require(artifact == STORE / ENGINE, 'unexpected engine path')
      try:
        return super()._load_engine(artifact)
      except Exception as exc:
        # Do not let upstream discard and rebuild the installed artifact.
        raise RuntimeError('NX4 prebuilt load failed') from exc

    def _build_job(self, *args):
      raise RuntimeError('NX4 requires its prebuilt engine')

    def _run(self, job, *args):
      try:
        super()._run(job, *args)
      finally:
        if job.state != 'ready':
          print('NX4 engine load failed; returning to V8', flush=True)
          os.kill(os.getpid(), signal.SIGINT)

  server.EngineHost = PrebuiltHost
  ns['health_worker']()
  return serve(server)


if __name__ == '__main__':
  require(len(sys.argv) == 2 and sys.argv[1] in WIRE, 'not a standalone server')
  raise SystemExit(grid8(sys.argv[1]))
