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
PREVIOUS = link.TOOLS / 'nx4_grid8_v1'
PREVIOUS_STORE = link.DATA / 'nx4-grid8'
PX420_ADDON = link.TOOLS / 'nx4_grid8_v420_bsd'
PX420_STORE = link.DATA / 'nx4-grid8-px420'
PX420_PROFILES = {
  'parallax420': ('6d4f9e6f251c6a53c878c83699210269f408e822', 'b557247c03c1d9c3bbd44827bb2c2862992cb73de251eb136dd4db1f6dc7a616'),
  link.NOO: ('8259e3e08d88c8cd92d128e48feec5351acb3869', 'e5dfad6da4e1fba022519d6355a945ddb5b50b6f241807a18c67f6ad921be0be'),
}
PREVIOUS_PROFILES = {
  'parallax407': ('4118bbfde0cc1e13729d9d25672e9e75acd39d21', 'c94ce55290902f3b5b6a596ff3c8193bf4b80d75328d5c380507a7c15c99400c'),
  link.NOO: ('70aafcf42002c02c6d75364876b08ebaa63cc92a', '282f41f6f8eec97faa605a09c078c1e5c50983cf5d9d78f0822ed602305c4562'),
}
# Released selectors and their required helper modules. Never import
# an older selector into this root process, even during rollback.
TIMING = {'frame_timing.py': link.TIMING_SHA}
DISPLAY = {**TIMING, 'host_sensors.py': link.SENSOR_SHA}
PX420_SELECTORS = {'e8d5790cbb45669c0c15220fb75db131760f906bd89a9e2daca5c04acc30f3ce': DISPLAY}
PREVIOUS_SELECTORS = {
  '9b704e3a5f43d82e2f83330c03b4ce208345ef891888e2cf2d2f1bd2c56c5165': {},
  'c77b5ff9eefe14fcafadbb9019a84c1d7606713498eeffbc552f88add315bc71': TIMING,
  '37464467f349ed42e5413314ce292aaff69abc9cbc8f26f28afdcd1dc49bd92d': DISPLAY,
  '8f864796c1d759b5e773806903f8347bf7f7290e74c62170297dd128de4ac5b3': DISPLAY,
}
OLD = link.DATA / 'nx4-px-3104-1220/candidate'
OLD_MODEL = Path('cache/models') / (link.MODEL[:16] + '.onnx')
LS2 = link.LS2
ORIGINAL = '66b592164ad898588e3ac69c653eda2af19523748750a129249ed723e1e4cda5'
# The installed Pull receiver requires matching filename suffixes. The NOO
# archive itself must remain byte-for-byte identical to the original v8/420.
BUNDLES = {link.PX: ('nx4-parallax-px421.tar.gz', 'b9651d829998b9fb840984b03fb2ddbb1ddb232dd316a95d0a3c31f7bbc72684'),
           link.NOO: ('nx4-noo-px421.tar.gz', '76bbe36376fd6ecd370e4f13d885beda7e23e0f8e9abc6d7d27b652eb6d100f1')}
END = b'  server.Session = CarrotSession\n  raise SystemExit(server.main())\n'
HOOK = b"""  server.Session = CarrotSession
  run = server.main
  try:
    import runpy
    run = runpy.run_path(str(ROOT / 'tools/jetlink/nx4_grid8_v421_bsd/nx4_px_link.py'))['attach'](server, CarrotSession, P)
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
                  action, mode, link.WIRE[mode], model if model is not None else '-', link.TAG], check=True, timeout=900, cwd=root, env=env,
                 user=account.pw_uid, group=account.pw_gid, extra_groups=os.getgrouplist('jetlink', account.pw_gid))


def publish_cache(root, account, *, previous=None):
  # Move out of the worker's scratch area. Neither policy can replace the
  # engine, edit metadata or rebuild at runtime. No ONNX in the serving cache.
  for name in ('cache', 'cache/models', 'cache/engines'):
    (root / name).mkdir()
  for relative in (link.ENGINE, link.ENGINE.with_suffix('.json')):
    src = previous / relative if previous is not None else root / 'scratch/engines' / relative.name
    dst = root / relative
    require(src.resolve(strict=True) == src, src)
    if previous is not None:
      # A rename or hardlink would invalidate the old inode/ctime proof.
      link.trusted(src)
      shutil.copyfile(src, dst)
      require(link.digest(dst) == link.digest(src), 'Grid8 cache copy changed')
    else:
      src.rename(dst)
    st = link.trusted(dst) if previous is not None else dst.lstat()
    require(stat.S_ISREG(st.st_mode) and st.st_nlink == 1 and (previous is not None or st.st_uid == account.pw_uid) and st.st_size > 0, dst)
    os.chown(dst, 0, 0)
    dst.chmod(0o644)
  write(root / 'cache/last-loaded.json', json.dumps({'sha256': link.MODEL, 'frame_skip': 4, 'backend': 'trt'}).encode())


def verify_profiles(root):
  for mode in link.WIRE:
    link.validate(mode, full=True, root=root)


def migration_store():
  # The deployed Pull receiver calls verify_previous() and prepare(..., None, stamp).
  # Never fall back silently to an older plan when 4.2.0 is present but damaged.
  if os.path.lexists(PX420_STORE) or b'/nx4_grid8_v420_bsd/' in SERVER.read_bytes():
    return PX420_STORE
  return PREVIOUS_STORE


def verify_previous(store=None):
  link.check_gate()
  if store is None:
    store = migration_store()
  require(store in (PX420_STORE, PREVIOUS_STORE), 'unknown Grid8 migration source')
  profiles = PX420_PROFILES if store == PX420_STORE else PREVIOUS_PROFILES
  for mode, (source, manifest) in profiles.items():
    link.verify_tree(store, mode, source, manifest)
    link.check_cache(store, mode, full=True)


def prepare(bundles, model, stamp, *, previous=None):
  require(not os.path.lexists(link.STORE), 'Grid8 directory already exists; check it or preserve it before a fresh build')
  if model is None:
    if previous is None:
      previous = migration_store()
    verify_previous(previous)
  else:
    require(previous is None, 'choose migration or a new build')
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
    if model is not None:
      worker(root, 'build', link.PX, model, account)
      stopped(stamp)
      require(link.digest(model) == link.MODEL, 'driving ONNX changed during build')
    publish_cache(root, account, previous=previous)
    if previous is not None:
      proof = json.loads((previous / 'prepared.json').read_bytes())
      require(link.digest(root / link.ENGINE) == proof['sha256'], 'Grid8 plan changed during migration')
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
    folder = next((directory for directory in (LEGACY, PREVIOUS, PX420_ADDON)
                   if b'/' + directory.name.encode() + b'/' in current), link.ADDON)
    backup = folder / BACKUP.name
    trusted(backup.parent)
    trusted(backup)
    original = backup.read_bytes()
  changed = patched(original)
  legacy = changed.replace(b'/nx4_grid8_v421_bsd/', b'/nx4_px_v1/')
  require(current in (original, changed, legacy, previous_hook(changed), px420_hook(changed)), 'unknown server edits; refusing replacement')
  return current, original, changed


def previous_hook(changed):
  return changed.replace(b'/nx4_grid8_v421_bsd/', b'/nx4_grid8_v1/')


def px420_hook(changed):
  return changed.replace(b'/nx4_grid8_v421_bsd/', b'/nx4_grid8_v420_bsd/')


def verify_previous_addon(original, *, px420=False):
  folder, selectors, version = (PX420_ADDON, PX420_SELECTORS, '4.2.0') if px420 else (PREVIOUS, PREVIOUS_SELECTORS, '4.0.7')
  link.trusted(folder)
  backup, module = folder / BACKUP.name, folder / SOURCE.name
  trusted(backup)
  require(backup.read_bytes() == original, f'different {version} backup')
  link.trusted(module)
  helpers = selectors.get(link.digest(module))
  require(helpers is not None, f'unknown {version} selector')
  for name, expected in helpers.items():
    path = folder / name
    link.trusted(path)
    require(link.digest(path) == expected, f'incorrect {version} ' + name)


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


def activate(stamp, current, target, verify):
  stopped(stamp)
  link.check_gate()
  require(SERVER.read_bytes() == current, 'concurrent server update')
  mode = stat.S_IMODE(SERVER.stat().st_mode)
  try:
    write(SERVER, target)
    require(SERVER.read_bytes() == target, 'post-install mismatch')
    verify()
    stopped(stamp)
    link.check_gate()
  except BaseException:
    if SERVER.read_bytes() == target:
      write(SERVER, current, mode)
    raise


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
  if action in ('rollback-407', 'rollback-420'):
    # Do not depend on the new runtime or its helpers for recovery.
    px420 = action == 'rollback-420'
    target = px420_hook(changed) if px420 else previous_hook(changed)
    require(current in (changed, original, target), 'not a Grid8 installation')
    verify_previous_addon(original, px420=px420)
    verify_previous(PX420_STORE if px420 else PREVIOUS_STORE)
    if current != target:
      activate(stamp, current, target, lambda: verify_previous_addon(original, px420=px420))
    print(action, 'selector restored. Grid8 stores retained. Service unchanged.')
    return
  if current == px420_hook(changed):
    verify_previous_addon(original, px420=True)
    verify_previous(PX420_STORE)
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
    require(BACKUP.read_bytes() == original, 'concurrent backup update')
    verify_addon(files)

    def verify():
      verify_addon(files)
      for mode in link.WIRE:
        link.validate(mode)

    activate(stamp, current, changed, verify)
    installed = True
  print('Grid8 verified, installed =', installed, 'server SHA256 =', link.digest(SERVER), 'service unchanged')


def confirm_return(*, both=False):
  last = link.HOST / 'cache/last-loaded.json'
  require(not last.is_symlink() and json.loads(last.read_bytes()).get('sha256') == LS2, 'LS2 must be the last V8 engine')
  # Use the trusted unit field and this server inode. A successful boot,
  # synthetic preparation, or an earlier activation is not sufficient.
  generation = link.activation()
  lines = subprocess.check_output(['journalctl', '--no-pager', '-o', 'cat', '-b', '_SYSTEMD_UNIT=carrot-jetlink.service',
                                   '--grep=^NX4_GRID8_.*PX421_.*_OK ' + generation + '$'], text=True, timeout=20)
  needed = {link.PROBES[link.PX]}
  if both:
    needed.add(link.PROBES[link.NOO])
  returned = False
  for line in lines.splitlines():
    event, _, stamp = line.partition(' ')
    if stamp == generation and event in link.PROBES.values():
      needed.discard(event)
      returned = event == link.PROBES['base']
  require(not needed and returned, 'this boot needs verified 4.2.1 + CCNC followed by an LS2 USB frame')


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


def retire_420(stamp):
  # Deliberately unreachable from prepare/install and the Git Pull receiver.
  # Only the old standalone PX profile belongs to this cleanup. The NOO
  # runtime, shared plan, CCNC data, selector and backups stay where they are.
  current, original, target = entrypoint()
  require(current == target, 'install 4.2.1 first')
  generation = link.activation()
  verify_addon(addon_files())
  verify_profiles(link.STORE)
  verify_previous_addon(original, px420=True)
  verify_previous(PX420_STORE)
  old = PX420_STORE / 'parallax420'
  manifest = old / 'nx4-manifest.json'
  files = {old / 'runtime' / name for name in json.loads(manifest.read_bytes())['files']}
  files.add(manifest)
  folders = {p for path in files for p in path.parents if p == old or old in p.parents}
  require(set(old.rglob('*')) | {old} == files | folders, 'unknown 4.2.0 files or directories')
  for folder in folders:
    require(stat.S_ISDIR(link.trusted(folder).st_mode) and not folder.is_mount(), folder)
  for path in files:
    st = path.lstat()
    require((stat.S_ISREG(st.st_mode) or stat.S_ISLNK(st.st_mode)) and st.st_nlink == 1, path)
  confirm_return(both=True)
  stopped(stamp)
  link.check_gate()
  require(SERVER.read_bytes() == target and link.activation() == generation, 'activation changed during cleanup')
  # Every path above is under a root-owned directory and comes from the
  # pinned 4.2.0 manifest. Never follow symlinks or recurse into new entries.
  for path in files:
    path.unlink()
  for folder in sorted(folders, key=lambda p: len(p.parts), reverse=True):
    folder.rmdir()
  sync(PX420_STORE)
  print('Removed only the verified 4.2.0 Parallax profile. NOO, CCNC and shared caches retained.')


def main():
  parser = argparse.ArgumentParser(description=__doc__)
  commands = parser.add_subparsers(dest='action', required=True)
  migrations = {'migrate-407': PREVIOUS_STORE, 'migrate-420': PX420_STORE}
  for name in ('check', 'prepare', *migrations, 'install', 'rollback-407', 'rollback-420', 'remove', 'retire-3104', 'retire-420'):
    cmd = commands.add_parser(name)
    cmd.add_argument('--parked', action='store_true', required=True, help='confirm Park and assistance off')
    if name == 'prepare' or name in migrations:
      cmd.add_argument('bundles', type=Path)
    if name == 'prepare':
      cmd.add_argument('--model', type=Path, default=OLD / OLD_MODEL)
    elif name in ('retire-3104', 'retire-420'):
      cmd.add_argument('--confirmed-px421-ccnc', action='store_true', required=True)
      cmd.add_argument('--confirmed-ls2', action='store_true', required=True)
      if name == 'retire-420':
        cmd.add_argument('--confirmed-noo-ccnc', action='store_true', required=True)
  args = parser.parse_args()
  with maintenance():
    os.umask(0o022)
    stamp = stopped()
    if args.action == 'prepare' or args.action in migrations:
      link.check_gate()
      entrypoint()
      addon_files()
      prepare(args.bundles, args.model.absolute() if args.action == 'prepare' else None, stamp, previous=migrations.get(args.action))
    elif args.action == 'retire-420':
      retire_420(stamp)
    elif args.action == 'retire-3104':
      retire(stamp)
    else:
      install(args.action, stamp)


if __name__ == '__main__':
  main()
