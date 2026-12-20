"""Install/remove the local memfix extension. Never starts or stops a service."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import runpy
import stat
import tempfile
from types import SimpleNamespace

SOURCE = Path(__file__).resolve().with_name('nx4_px_link.py')
link = SimpleNamespace(**runpy.run_path(str(SOURCE)))
SERVER = link.TOOLS / 'server.py'
BACKUP = link.ADDON / 'server.py.original'
MODULE = link.ADDON / SOURCE.name
RECORD = link.ADDON / 'verified.json'
ORIGINAL = '66b592164ad898588e3ac69c653eda2af19523748750a129249ed723e1e4cda5'
END = b'  server.Session = CarrotSession\n  raise SystemExit(server.main())\n'
HOOK = b"""  server.Session = CarrotSession
  run = server.main
  try:
    import runpy
    run = runpy.run_path(str(ROOT / 'tools/jetlink/nx4_px_v1/nx4_px_link.py'))['attach'](server, CarrotSession, P)
  except Exception as exc:
    print('NX4 extension disabled:', exc, flush=True)
  raise SystemExit(run())
"""


def patched(original):
  link.require(hashlib.sha256(original).hexdigest() == ORIGINAL and original.endswith(END), 'unsupported V8 server')
  result = original[:-len(END)] + HOOK
  compile(result, str(SERVER), 'exec')
  return result


def trusted(path):
  st = path.lstat()
  link.require(path.resolve(strict=True) == path and st.st_uid == st.st_gid == 0
               and not st.st_mode & stat.S_IWOTH
               and (stat.S_ISDIR(st.st_mode) or (stat.S_ISREG(st.st_mode) and st.st_nlink == 1)), path)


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
  fd = os.open(path.parent, os.O_DIRECTORY)
  try:
    os.fsync(fd)
  finally:
    os.close(fd)


def install(action):
  link.require(os.geteuid() == 0, 'run as root')
  for p in (link.HOST, link.HOST / 'releases', link.BASE, link.BASE / 'tools', link.TOOLS, SERVER):
    trusted(p)
  link.require((link.HOST / 'current').resolve(strict=True) == link.BASE, 'current is not the local memfix release')
  current = SERVER.read_bytes()
  installed = hashlib.sha256(current).hexdigest() != ORIGINAL
  if os.path.lexists(link.ADDON):
    trusted(link.ADDON)
    for p in (BACKUP, MODULE, RECORD):
      if os.path.lexists(p):
        trusted(p)
  original = BACKUP.read_bytes() if installed else current
  changed = patched(original)
  link.require(not installed or current == changed, 'unknown server edits; refusing replacement')
  if action == 'remove':
    # Recovery must work even when the PX candidate or boot-ready marker has vanished.
    if installed:
      write(SERVER, original, 0o664)
    link.require(link.digest(SERVER) == ORIGINAL, 'V8 recovery failed')
    if link.ADDON.exists():
      for p in (MODULE, RECORD):
        p.unlink(missing_ok=True)
    print('Original V8 restored. Backup retained. Service unchanged.')
    return
  verified = link.validate(installing=True, full=True)
  source = SOURCE.read_bytes()
  compile(source, str(MODULE), 'exec')
  if installed:
    link.require(MODULE.read_bytes() == source and json.loads(RECORD.read_bytes()) == verified,
                 'installed extension differs; remove before reinstalling')
  if action == 'install' and not installed:
    link.ADDON.mkdir(mode=0o755, exist_ok=True)
    trusted(link.ADDON)
    link.ADDON.chmod(0o755)  # The installing shell may use umask 077.
    if BACKUP.exists():
      link.require(BACKUP.read_bytes() == original, 'different backup exists')
    else:
      write(BACKUP, original, 0o600)
    write(MODULE, source)
    write(RECORD, json.dumps(verified, sort_keys=True).encode())
    link.validate()
    link.require(SERVER.read_bytes() == original and BACKUP.read_bytes() == original
                 and MODULE.read_bytes() == source, 'concurrent update')
    try:
      write(SERVER, changed)
      link.require(SERVER.read_bytes() == changed, 'post-install mismatch')
      link.validate()
    except BaseException:
      if SERVER.read_bytes() == changed:
        write(SERVER, original, 0o664)
      raise
    installed = True
  print('NX4 verified, installed =', installed, 'server SHA256 =', link.digest(SERVER), 'service unchanged')


if __name__ == '__main__':
  parser = argparse.ArgumentParser(description=__doc__)
  parser.add_argument('action', choices=('check', 'install', 'remove'))
  install(parser.parse_args().action)
