"""Parked, offline NX4 Grid8 maintenance. Never mounts storage or changes service state."""
import argparse
from contextlib import contextmanager
import fcntl
import hashlib
import json
import os
from pathlib import Path
import pwd
import runpy
import shutil
import stat
import subprocess
import tarfile
import tempfile
from types import SimpleNamespace

SOURCE = Path(__file__).resolve().with_name('nx4_px_link.py')
SENSOR_SOURCE = SOURCE.with_name('host_sensors.py')
TIMING_SOURCE = SOURCE.with_name('frame_timing.py')
link = SimpleNamespace(**runpy.run_path(str(SOURCE)))
require = link.require
SERVER = link.TOOLS / 'server.py'
BACKUP = link.ADDON / 'server.py.original'
MODULE = link.ADDON / SOURCE.name
LEGACY = link.TOOLS / 'nx4_px_v1'
OLD = link.DATA / 'nx4-px-3104-1220/candidate'
OLD_MODEL = Path('cache/models') / (link.MODEL[:16] + '.onnx')
LS2 = '27760d1f4b506c4003d8e9a3b802b5c7eb755762c723b09056dbf0f9ad4cc9f7'
ORIGINAL = '66b592164ad898588e3ac69c653eda2af19523748750a129249ed723e1e4cda5'
BUNDLES = {link.PX: ('nx4-parallax-grid8.tar.gz', '6e2810fc81c4efbbdfcb56048ec1bfc0bab645f6cdc6f6e945d5ab993e8fc759'),
           link.NOO: ('nx4-noo-grid8.tar.gz', '9b8c969efd66153e8cbf2ce45222129f9d30daab5e977f0449fccaad7347c03a')}
END = b'  server.Session = CarrotSession\n  raise SystemExit(server.main())\n'
HOOK = b"""  server.Session = CarrotSession
  run = server.main
  try:
    import runpy
    run = runpy.run_path(str(ROOT / 'tools/jetlink/nx4_grid8_v1/nx4_px_link.py'))['attach'](server, CarrotSession, P)
  except Exception as exc:
    print('NX4 extension disabled:', exc, flush=True)
  raise SystemExit(run())
"""


def patched(original):
  require(hashlib.sha256(original).hexdigest() == ORIGINAL and original.endswith(END), 'unsupported V8 server')
  result = original[:-len(END)] + HOOK
  compile(result, str(SERVER), 'exec')
  return result


def trusted(path):
  # The original V8 installation also allows the root group to write.
  st = path.lstat()
  require(path.resolve(strict=True) == path and st.st_uid == st.st_gid == 0 and not st.st_mode & stat.S_IWOTH
          and (stat.S_ISDIR(st.st_mode) or (stat.S_ISREG(st.st_mode) and st.st_nlink == 1)), path)


def sync(path):
  fd = os.open(path, os.O_DIRECTORY)
  try:
    os.fsync(fd)
  finally:
    os.close(fd)


def write(path, data, mode=0o644):
  with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as f:
    temp = Path(f.name)
    try:
      f.write(data)
      f.flush()
      os.fchmod(f.fileno(), mode)
      os.fsync(f.fileno())
      os.replace(temp, path)
    finally:
      temp.unlink(missing_ok=True)
  sync(path.parent)


@contextmanager
def maintenance():
  require(os.geteuid() == 0, 'run as root')
  fd = os.open('/run/lock/carrot-n16-v8-install.lock', os.O_RDONLY | os.O_CREAT | os.O_NOFOLLOW | os.O_NONBLOCK, 0o644)
  try:
    require(stat.S_ISREG(os.fstat(fd).st_mode), 'invalid installer lock')
    fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
    yield
  finally:
    os.close(fd)


def stopped(previous=None):
  reply = subprocess.check_output(['systemctl', 'show', 'carrot-jetlink.service', '-p', 'LoadState', '-p', 'ActiveState',
                                   '-p', 'InactiveEnterTimestampMonotonic', '-p', 'Restart', '-p', 'User'],
                                  text=True, timeout=5)
  state = dict(line.split('=', 1) for line in reply.splitlines() if '=' in line)
  stamp = state.get('InactiveEnterTimestampMonotonic', '')
  require(state.get('User') == 'jetlink' and state.get('Restart') == 'always' and state.get('LoadState') == 'loaded'
          and state.get('ActiveState') == 'inactive' and stamp.isdecimal(), 'expected stopped NX4 service (jetlink, Restart=always)')
  require(previous is None or previous == stamp, 'service restarted during maintenance')
  return stamp


def unpack(bundles, root, mode):
  name, checksum = BUNDLES[mode]
  source = bundles / name
  require(source.is_file() and not source.is_symlink(), source)
  # Extract only our exact, private copy. Jetson's Python may predate the tar data filter.
  folder = root / mode
  folder.mkdir()
  snapshot = root / 'bundle.tmp'
  shutil.copyfile(source, snapshot)
  require(link.digest(snapshot) == checksum, name)
  with tarfile.open(snapshot, 'r:gz') as archive:
    for item in archive:
      path = Path(item.name)
      require(not path.is_absolute() and '..' not in path.parts and path.parts
              and (path.parts[0] == 'runtime' or item.name == 'nx4-manifest.json'), path)
      dest = folder / path
      if item.isdir():
        dest.mkdir(exist_ok=True, parents=True)
      elif item.isfile():
        dest.parent.mkdir(exist_ok=True, parents=True)
        with archive.extractfile(item) as source, dest.open('xb') as out:
          shutil.copyfileobj(source, out)
        dest.chmod(0o755 if item.mode & 0o111 else 0o644)
      else:
        require(item.issym() and item.name == 'runtime/openpilot/system/hardware/comma/agnos.json'
                and item.linkname == '../../../common/hardware/comma/agnos.json', path)
        dest.symlink_to(item.linkname)
  snapshot.unlink()
  link.check_runtime(root, mode)


def worker(root, action, mode, model, account):
  scratch = root / 'scratch'
  env = dict(PATH='/usr/bin:/bin', HOME=str(scratch), TMPDIR=str(scratch), OPENBLAS_NUM_THREADS='1',
             OMP_NUM_THREADS='1', CCNC_AUX_GPU='0', CCNC_AUX_MODEL_DIR=str(root / 'ccnc_models'),
             JETLINK_CACHE=str(root / 'cache'))
  subprocess.run([link.HOST / 'venv/bin/python', '-I', '-B', '-u', root / 'prepare_engine.py',
                  action, mode, link.WIRE[mode], model, link.TAG], check=True, timeout=900, cwd=root, env=env,
                 user=account.pw_uid, group=account.pw_gid, extra_groups=os.getgrouplist('jetlink', account.pw_gid))


def publish_cache(root, account):
  # Move out of the worker's scratch area. Neither policy can replace the
  # engine, edit metadata or rebuild at runtime. No ONNX in the serving cache.
  for name in ('cache', 'cache/models', 'cache/engines'):
    (root / name).mkdir()
  for relative in (link.ENGINE, link.ENGINE.with_suffix('.json')):
    src = root / 'scratch/engines' / relative.name
    dst = root / relative
    require(src.resolve(strict=True) == src, src)
    src.rename(dst)
    st = dst.lstat()
    require(stat.S_ISREG(st.st_mode) and st.st_nlink == 1 and st.st_uid == account.pw_uid and st.st_size > 0, dst)
    os.chown(dst, 0, 0)
    dst.chmod(0o644)
  write(root / 'cache/last-loaded.json', json.dumps({'sha256': link.MODEL, 'frame_skip': 4, 'backend': 'trt'}).encode())


def verify_profiles(root):
  for mode in link.WIRE:
    link.validate(mode, full=True, root=root)


def prepare(bundles, model, stamp):
  require(not os.path.lexists(link.STORE), 'Grid8 directory already exists; check it or preserve it before a fresh build')
  require(model.resolve(strict=True) == model and model.is_file() and model.stat().st_size == link.SIZE, model)
  require(link.digest(model) == link.MODEL, 'incorrect driving ONNX')
  require(shutil.disk_usage(link.DATA).free >= (2 << 30), 'need 2 GiB free on protected DATA after bundle transfer')
  account = pwd.getpwnam('jetlink')
  require(account.pw_uid != 0, 'service account required')
  with tempfile.TemporaryDirectory(dir=link.DATA, prefix='.nx4-grid8-') as temp:
    root = Path(temp)
    for mode in link.WIRE:
      unpack(bundles, root, mode)
    for folder in (root / 'scratch', root / 'ccnc_models'):
      folder.mkdir(mode=0o700)
      os.chown(folder, account.pw_uid, account.pw_gid)
    write(root / 'prepare_engine.py', SOURCE.with_name('prepare_engine.py').read_bytes())
    root.chmod(0o755)
    link.check_gate()
    stopped(stamp)
    worker(root, 'build', link.PX, model, account)
    stopped(stamp)
    require(link.digest(model) == link.MODEL, 'driving ONNX changed during build')
    publish_cache(root, account)
    profiles = {}
    for mode in link.WIRE:
      link.check_gate()
      stopped(stamp)
      worker(root, 'probe', mode, model, account)
      profiles[mode] = link.runtime_marks(root, mode)
    (root / 'prepare_engine.py').unlink()
    shutil.rmtree(root / 'scratch')
    plan = root / link.ENGINE
    record = {'profiles': profiles, 'plan': link.mark(plan), 'sha256': link.digest(plan)}
    write(root / 'prepared.json', json.dumps(record, sort_keys=True).encode())
    verify_profiles(root)
    stopped(stamp)
    require(not os.path.lexists(link.STORE), 'Grid8 directory appeared during preparation')
    root.rename(link.STORE)
    sync(link.DATA)
    print('Grid8 prepared, plan SHA256 =', record['sha256'], 'service unchanged')


def entrypoint():
  for p in (link.HOST, link.HOST / 'releases', link.BASE, link.BASE / 'tools', link.TOOLS, SERVER):
    trusted(p)
  require((link.HOST / 'current').resolve(strict=True) == link.BASE, 'current is not the local memfix release')
  current = SERVER.read_bytes()
  if hashlib.sha256(current).hexdigest() == ORIGINAL:
    original = current
  else:
    backup = LEGACY / BACKUP.name if b'/nx4_px_v1/' in current else BACKUP
    trusted(backup.parent)
    trusted(backup)
    original = backup.read_bytes()
  changed = patched(original)
  legacy = changed.replace(b'/nx4_grid8_v1/', b'/nx4_px_v1/')
  require(current in (original, changed, legacy), 'unknown server edits; refusing replacement')
  return current, original, changed


def addon_files():
  require(TIMING_SOURCE.is_file() and not TIMING_SOURCE.is_symlink(), TIMING_SOURCE)
  timing = TIMING_SOURCE.read_bytes()
  require(hashlib.sha256(timing).hexdigest() == link.TIMING_SHA, 'incorrect frame_timing.py')
  files = {MODULE: SOURCE.read_bytes(), link.ADDON / 'frame_timing.py': timing}
  require(SENSOR_SOURCE.is_file() and not SENSOR_SOURCE.is_symlink(), SENSOR_SOURCE)
  sensors = SENSOR_SOURCE.read_bytes()
  require(hashlib.sha256(sensors).hexdigest() == link.SENSOR_SHA, 'incorrect host_sensors.py')
  files[link.ADDON / 'host_sensors.py'] = sensors
  for path, source in files.items():
    compile(source, str(path), 'exec')
  return files


def verify_addon(files):
  link.trusted(link.ADDON)
  for path, source in files.items():
    link.trusted(path)
    require(path.read_bytes() == source, 'installed extension differs; remove before reinstalling: ' + path.name)


def install(action, stamp):
  current, original, changed = entrypoint()
  if action == 'remove':
    # Recovery is independent of either candidate, GPU or a boot-ready marker.
    if current != original:
      stopped(stamp)
      require(SERVER.read_bytes() == current, 'concurrent server update')
      write(SERVER, original, 0o664)
    require(link.digest(SERVER) == ORIGINAL, 'V8 recovery failed')
    print('Original V8 restored. Data and backups retained. Service unchanged.')
    return
  files = addon_files()
  verify_profiles(link.STORE)
  installed = current == changed
  for p in (link.ADDON, BACKUP, *files):
    if os.path.lexists(p):
      trusted(p)
  if installed:
    verify_addon(files)
  elif action == 'install':
    link.ADDON.mkdir(mode=0o755, exist_ok=True)
    trusted(link.ADDON)
    link.ADDON.chmod(0o755)
    if BACKUP.exists():
      require(BACKUP.read_bytes() == original, 'different backup exists')
    else:
      write(BACKUP, original, 0o600)
    for path, source in files.items():
      write(path, source)
    stopped(stamp)
    link.check_gate()
    require(SERVER.read_bytes() == current and BACKUP.read_bytes() == original, 'concurrent update')
    verify_addon(files)
    try:
      write(SERVER, changed)
      require(SERVER.read_bytes() == changed, 'post-install mismatch')
      verify_addon(files)
      stopped(stamp)
      for mode in link.WIRE:
        link.validate(mode)
    except BaseException:
      if SERVER.read_bytes() == changed:
        write(SERVER, current, 0o664 if current == original else 0o644)
      raise
    installed = True
  print('Grid8 verified, installed =', installed, 'server SHA256 =', link.digest(SERVER), 'service unchanged')


def confirm_return():
  last = link.HOST / 'cache/last-loaded.json'
  require(not last.is_symlink() and json.loads(last.read_bytes()).get('sha256') == LS2, 'LS2 must be the last V8 engine')
  # Only entries from the real service in *this boot*, in order. The online
  # marker requires a successful auxiliary reply and a PX prediction on USB.
  lines = subprocess.check_output(['journalctl', '--no-pager', '-o', 'cat', '-b', '-u', 'carrot-jetlink.service',
                                   '--grep=^(NX4_GRID8_PX407_CCNC_OK|ORIN_USB_FRAME_OK )'], text=True, timeout=20)
  observed = False
  for line in lines.splitlines():
    if line == 'NX4_GRID8_PX407_CCNC_OK':
      observed = True
    elif observed and line.startswith('ORIN_USB_FRAME_OK ' + LS2 + ' '):
      return
  raise ValueError('this boot needs a real PX407 + CCNC frame followed by an LS2 USB frame')


def legacy_files(root):
  # No recursive deletion of the candidate, its CCNC cache, or the old
  # staging directory. Only the pinned 3.10.4 runtime and driving files.
  files = {Path('nx4-manifest.json'): '593869c0a50dadf48f200edf501da8366ac11954a08380002c32b538245ec6df',
           OLD_MODEL: link.MODEL,
           link.ENGINE: '430533671259d303b3a68705121b477ec9d1b6ca940964423b093bafe10b309d',
           link.ENGINE.with_suffix('.json'): '59158916339005a8d0447f9797f056f6d004d297fbb017e5605ba73af6148ebb'}
  for relative, sha in files.items():
    path = root / relative
    require(path.resolve(strict=True) == path and path.stat().st_nlink == 1 and link.digest(path) == sha, path)
  runtime = root / 'runtime'
  require(runtime.resolve(strict=True) == runtime and not runtime.is_mount() and
          link.inventory(runtime) == json.loads((root / 'nx4-manifest.json').read_bytes())['files'], 'unknown 3.10.4 edits')
  last = root / 'cache/last-loaded.json'
  require(last.resolve(strict=True) == last and last.stat().st_nlink == 1 and json.loads(last.read_bytes()) ==
          {'sha256': link.MODEL, 'frame_skip': 4, 'backend': 'trt'}, 'unexpected 3.10.4 preload')
  paths = [runtime, last, *(root / relative for relative in files)]
  if os.path.lexists(LEGACY):
    trusted(LEGACY)
    module, record = LEGACY / SOURCE.name, LEGACY / 'verified.json'
    if os.path.lexists(module):
      trusted(module)
      require(link.digest(module) == 'e7ca2d877cf61fb972cd9bf62f851c0f088abce1e42f13e887be522290ffc198', module)
      paths.append(module)
    if os.path.lexists(record):
      trusted(record)
      marks = {}
      for name in (OLD_MODEL, link.ENGINE):
        st = (root / name).stat()
        marks[name.name] = [st.st_ino, st.st_size, st.st_ctime_ns]
      require(json.loads(record.read_bytes()) == marks, '3.10.4 verification record changed')
      paths.append(record)
  return paths


def retire(stamp):
  current, _, changed = entrypoint()
  require(current == changed, 'install Grid8 first')
  verify_addon(addon_files())
  link.validate(link.PX, full=True)
  confirm_return()
  require(OLD.resolve(strict=True) == OLD and OLD.is_dir() and not OLD.is_mount(), OLD)
  expected = OLD.stat()
  require(shutil.rmtree.avoids_symlink_attacks, 'safe cleanup unavailable')
  # First detach the candidate from the service-writable parent. Check all
  # identities again inside the root-owned directory before deleting anything.
  detached = link.STORE / 'retired-3104'
  require(not os.path.lexists(detached), detached)
  stopped(stamp)
  OLD.rename(detached)
  try:
    require(detached.is_dir() and os.path.samestat(expected, detached.lstat()), '3.10.4 candidate changed')
    paths = legacy_files(detached)
    stopped(stamp)
    link.check_gate()
  except BaseException:
    if not os.path.lexists(OLD):
      detached.rename(OLD)
    raise
  shutil.rmtree(paths[0])
  for p in paths[1:]:
    p.unlink()
  sync(link.STORE)
  print('Retired 3.10.4 driving files. Old CCNC data and remaining files preserved at', detached)


def main():
  parser = argparse.ArgumentParser(description=__doc__)
  commands = parser.add_subparsers(dest='action', required=True)
  for name in ('check', 'prepare', 'install', 'remove', 'retire-3104'):
    cmd = commands.add_parser(name)
    cmd.add_argument('--parked', action='store_true', required=True, help='confirm Park and assistance off')
    if name == 'prepare':
      cmd.add_argument('bundles', type=Path)
      cmd.add_argument('--model', type=Path, default=OLD / OLD_MODEL)
    elif name == 'retire-3104':
      cmd.add_argument('--confirmed-px407-ccnc', action='store_true', required=True)
      cmd.add_argument('--confirmed-ls2', action='store_true', required=True)
  args = parser.parse_args()
  with maintenance():
    os.umask(0o022)
    stamp = stopped()
    if args.action == 'prepare':
      link.check_gate()
      entrypoint()
      addon_files()
      prepare(args.bundles, args.model.absolute(), stamp)
    elif args.action == 'retire-3104':
      retire(stamp)
    else:
      install(args.action, stamp)


if __name__ == '__main__':
  main()
