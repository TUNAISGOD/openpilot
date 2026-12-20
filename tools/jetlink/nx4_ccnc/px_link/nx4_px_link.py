"""Optional USB v2 selector for the local NX4 memfix release only."""
import hashlib
import json
import os
from pathlib import Path
import platform
import pwd
import runpy
import signal
import stat
import sys

HOST = Path('/opt/carrot-jetlink')
V8 = '84087a5b78118acc40234bfd8ef64235421f1aab'
PX = 'c335f5e14a242a2ea9f72f8769b19626d6877173'
BASE = HOST / 'releases' / (V8 + '-memfix')
TOOLS = BASE / 'tools/jetlink'
ADDON = TOOLS / 'nx4_px_v1'
CANDIDATE = Path('/run/carrot-data/nx4-px-3104-1220/candidate')
RUNTIME = CANDIDATE / 'runtime'
CACHE = CANDIDATE / 'cache'
MODEL = '74830595ed4276e9b897b3a38bb214f93fa58e684e1d1ccd3ee47241813e8be9'
SPEC = '50f643820370cb61799f1c871b71ee3753ba517cc5e00a5813b1065a84cd2900'
ONNX = CACHE / 'models' / (MODEL[:16] + '.onnx')
PLAN = CACHE / 'engines' / (MODEL[:16] + '.trt10.3.0.Orin-sm87.plan')
LARGE = {ONNX: MODEL, PLAN: '430533671259d303b3a68705121b477ec9d1b6ca940964423b093bafe10b309d'}
AUX = {'ccnc_lane_aux.py': 'acbe9f5c8be75e498c12afae793e59455f0f76dad92e58d962de65b88beb08b0',
       'lane_strip_v4.onnx': '4a41cd4dcb8b4778264508c6924661cd449017243a5ee456a0d0232e91d840fb'}
CAP = 'tuna_nx4_px_v1'
SELECT = 'tuna_nx4_select_v1'
PARKED = 'tuna_nx4_parked'
WIRE = 'carrot_parallax_v3104'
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
          and json.loads(Path('/run/carrot-storage.json').read_bytes())['state'] == 'protected', 'storage/gate')
  ready = json.loads(Path('/run/carrot-jetlink-boot-ready.json').read_bytes())
  require(ready['boot_id'] == Path('/proc/sys/kernel/random/boot_id').read_text().strip()
          and ready['source_commit'] == V8, 'V8 boot not approved')
  for name in ('transaction.json', 'pending.json'):
    require(not (HOST / 'updates' / name).exists(), 'update pending')


def marks():
  # The root-owned record binds the two large SHA-checked files across restarts.
  # ctime also changes on a same-length rewrite with restored mtime.
  result = {}
  for path in LARGE:
    st = path.lstat()
    require(stat.S_ISREG(st.st_mode) and st.st_nlink == 1, path)
    result[path.name] = [st.st_ino, st.st_size, st.st_ctime_ns]
  return result


def validate(*, installing=False, full=False):
  check_gate()
  uid = pwd.getpwnam('jetlink').pw_uid
  for p in (CANDIDATE, RUNTIME, CACHE, CACHE / 'models', CACHE / 'engines', CACHE / 'ccnc_models'):
    require(p.resolve(strict=True) == p and p.is_dir() and p.stat().st_uid == uid, p)
  for name, sha in AUX.items():
    require(digest(TOOLS / name) == sha, name)
  manifest = CANDIDATE / 'nx4-manifest.json'
  require(digest(manifest) == '593869c0a50dadf48f200edf501da8366ac11954a08380002c32b538245ec6df', manifest)
  files = json.loads(manifest.read_bytes())['files']
  if full:
    inventory = {str(p.relative_to(RUNTIME)): 'link:' + os.readlink(p) if p.is_symlink() else digest(p)
                 for p in RUNTIME.rglob('*') if p.is_symlink() or not p.is_dir()}
    require(inventory == files, 'NX4 runtime changed')
  else:
    for key in ('tools/jetlink/server.py', 'third_party/jetlink/jetlink/server/session.py',
                'third_party/jetlink/jetlink/server/ccnc_lane_aux.py', 'third_party/jetlink/jetlink/server/lane_strip_v4.onnx'):
      require(digest(RUNTIME / key) == files[key], key)
  require((RUNTIME / 'SOURCE_COMMIT').read_text().strip() == PX, 'PX source')
  require(digest(PLAN.with_suffix('.json')) == '59158916339005a8d0447f9797f056f6d004d297fbb017e5605ba73af6148ebb',
          'PX engine metadata')
  require(list((CACHE / 'engines').glob('*.plan')) == [PLAN] and list((CACHE / 'models').glob('*.onnx')) == [ONNX],
          'mixed PX cache')
  last = CACHE / 'last-loaded.json'
  require(not last.is_symlink() and json.loads(last.read_bytes()) == {
    'sha256': MODEL, 'frame_skip': 4, 'backend': 'trt'}, 'PX preload')
  initial = marks()
  if installing:
    for path, sha in LARGE.items():
      require(digest(path) == sha, path)
    require(initial == marks(), 'PX files changed during check')
  else:
    require(initial == json.loads((ADDON / 'verified.json').read_bytes()), 'PX model or plan changed')
  return initial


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


def session_type(parent, protocol, usb_type, mode, link_error):
  msg = protocol.Msg
  px = mode == 'parallax'

  class Selector(parent):
    _offer = None
    _eligible = False
    _driving = False

    def _usb2(self):
      transport = getattr(self.t, 'transport', self.t)
      return (isinstance(transport, usb_type) and transport.protocol_version == 2
              and getattr(transport, 'peer', None) == 'usb')

    def on_infer(self, packet):
      # The PX wrapper can assemble a chunked frame inside its own handle().
      self._offer = None
      self._driving = True
      return super().on_infer(packet)

    def _send_json(self, kind, seq, obj, flags=0):
      if kind == msg.HELLO_RESP and self._usb2():
        # V8 CarrotSession adds both AUX flags one level later, from this same worker.
        aux = (obj.get('carrot_aux_v1') is True and obj.get('carrot_aux_v2') is True
               and obj.get(WIRE) == SPEC) if px else self.lane_aux.enabled
        if aux:
          try:
            validate()
          except Exception as exc:
            print('NX4 selector unavailable:', exc, flush=True)
            if px and not self._driving:
              raise Switch('base') from exc
          else:
            obj = {**obj, CAP: mode}
            if self._eligible:
              self._offer = seq
        elif px and obj.get(WIRE) == SPEC and not self._driving:
          raise Switch('base')
      return super()._send_json(kind, seq, obj, flags)

    def handle(self, packet):
      kind = packet.msg_type
      previous, self._offer = self._offer, None
      if kind == msg.INFER_REQ:
        self._driving = True  # Sticky even when _greet resets frame counters.
      elif kind == msg.HELLO_REQ:
        obj = request(packet)
        client = obj.get('client')
        self._eligible = isinstance(client, dict) and SELECT not in obj and PARKED not in obj
        target = obj.get(SELECT)
        if (previous is not None and packet.seq > previous and self._usb2()
            and obj.get(PARKED) is True and target == ('base' if px else 'parallax')):
          if not px:
            try:
              validate()
            except Exception as exc:
              return self._error(packet.seq, 'nx4_unavailable', str(exc))
          if self._driving:
            # _serve closes this USB transport and opens a fresh session with the
            # same engine. Never carry this request or its parked flag across.
            raise link_error('NX4 requires a fresh USB session after inference')
          raise Switch(target)
      elif kind == msg.ENGINE_REQ:
        obj = request(packet)
        if px:
          if (not self._usb2() or not self._parallax_negotiated or self._ccnc is None
              or obj.get('sha256') != MODEL or obj.get('nbytes') != 766236295 or obj.get('frame_skip', 4) != 4):
            return self._error(packet.seq, 'nx4_px_contract')
        elif str(obj.get('sha256', '')).lower().startswith(MODEL[:16]):
          return self._error(packet.seq, 'nx4_px_separate_cache')
      elif px and kind in (msg.UPLOAD_CHUNK, msg.UPLOAD_DONE):
        return self._error(packet.seq, 'nx4_px_prebuilt_only')
      return super().handle(packet)

  return Selector


def attach(server, parent, protocol):
  # Called only by the local V8 entry point after its unmodified boot gate.
  from jetlink.transport.usbbulk import UsbBulkTransport
  require(os.getuid() == pwd.getpwnam('jetlink').pw_uid and sys.argv[1:] == BASE_ARGS, 'service arguments')
  validate(full=True)
  server.Session = session_type(parent, protocol, UsbBulkTransport, 'base', server.LinkError)

  def run():
    try:
      return server.main()
    except Switch as switch:
      require(switch.args == ('parallax',), 'unexpected target')
      print('NX4 switching to separate Parallax runtime', flush=True)
      os.execv(sys.executable, [sys.executable, '-I', '-B', str(ADDON / 'nx4_px_link.py'), 'parallax'])

  return run


def parallax():
  require(os.getuid() == pwd.getpwnam('jetlink').pw_uid and Path(__file__).resolve() == ADDON / 'nx4_px_link.py',
          'installed selector required')
  validate(full=True)
  os.chdir(RUNTIME)
  os.environ.update(CCNC_AUX_MODEL_DIR=str(CACHE / 'ccnc_models'), CCNC_AUX_GPU='0', JETLINK_CACHE=str(CACHE))
  # Import classes only. Never call the candidate's updater, stock boot or CAN driver setup.
  entry = RUNTIME / 'tools/jetlink/server.py'
  sys.argv = [str(entry), '--backend', 'trt', '--transport', 'usb', '--cache', str(CACHE)]
  ns = runpy.run_path(str(entry))
  from jetlink.transport.usbbulk import UsbBulkTransport
  server = ns['server']
  server.Session = session_type(ns['CarrotSession'], ns['P'], UsbBulkTransport, 'parallax', server.LinkError)

  class PrebuiltHost(server.EngineHost):
    def _load_engine(self, artifact):
      require(artifact == PLAN, 'unexpected engine path')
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
          # main() handles SIGINT with USB, control and GPU cleanup. Restart=always starts V8.
          os.kill(os.getpid(), signal.SIGINT)

  server.EngineHost = PrebuiltHost
  ns['health_worker']()
  try:
    return server.main()
  except Switch:
    print('NX4 returning to V8', flush=True)
    return 0


if __name__ == '__main__':
  require(sys.argv[1:] == ['parallax'], 'not a standalone server')
  raise SystemExit(parallax())
