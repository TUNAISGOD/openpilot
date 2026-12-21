"""Only the embedded PX420 release or an offline-signed successor may supply a Grid8 installer."""
import base64
import hashlib
import io
import json
from pathlib import Path
import re
import runpy
import subprocess
import tarfile
from types import SimpleNamespace

DATA = Path('/run/carrot-data')
HOME = DATA / 'nx4-pull-update'
PRIVATE = HOME / 'private'
RELEASE_KEY = HOME / 'release-key.pem'
RECEIPT = PRIVATE / 'installed'
SELECTOR = 'grid8-timing.tar'
LIMIT = 2 << 20
TARGET = 'nx4-jetson-grid8-v2'
INITIAL = {
  'target': TARGET, 'serial': 1,
  'files': [
    {'name': SELECTOR, 'size': 81920, 'sha256': 'f7e510fbb6bfc625f20fae8704d22dcb870f3e01bffa8efa013184f3ada4b9a0'},
    {'name': 'nx4-parallax-px420.tar.gz', 'size': 74583574, 'sha256': '18acc527b92b4de5805bfb46e48a90c29cdbcf80d5e4956cb8c5eef8c25465f5'},
    {'name': 'nx4-noo-px420.tar.gz', 'size': 142605381, 'sha256': '76bbe36376fd6ecd370e4f13d885beda7e23e0f8e9abc6d7d27b652eb6d100f1'},
  ],
}
MEMBERS = {'install.py', 'nx4_px_link.py', 'prepare_engine.py', 'frame_timing.py', 'host_sensors.py', 'README.md', 'SHA256SUMS'}
SERVER = Path('/opt/carrot-jetlink/releases/84087a5b78118acc40234bfd8ef64235421f1aab-memfix/tools/jetlink/server.py')


class Refused(Exception):
  """Stable wire error. Never forward subprocess output, paths or arbitrary exception text."""


def require(ok, code):
  if not ok:
    raise Refused(code)


def public_key(pem):
  # RFC 8410 SubjectPublicKeyInfo, Ed25519, no algorithm parameters.
  lines = pem.splitlines()
  require(len(pem) <= 512 and len(lines) >= 3 and lines[0] == b'-----BEGIN PUBLIC KEY-----' and
          lines[-1] == b'-----END PUBLIC KEY-----', 'release-key')
  der = base64.b64decode(b''.join(lines[1:-1]), validate=True)
  require(len(der) == 44 and der[:12] == bytes.fromhex('302a300506032b6570032100'), 'release-key')
  return der[12:]


def unique(pairs):
  obj = dict(pairs)
  require(len(obj) == len(pairs), 'manifest')
  return obj


def signed(raw, signature, scratch):
  require(0 < len(raw) <= 2048 and raw.isascii() and b'\r' not in raw and b'\n' not in raw and
          re.fullmatch(b'[0-9a-f]{128}', signature), 'signature')
  require(RELEASE_KEY.is_file() and not RELEASE_KEY.is_symlink(), 'release-key')
  pem = RELEASE_KEY.read_bytes()
  public_key(pem)
  key, data, sig = (scratch / name for name in ('key.pem', 'release.json', 'signature'))
  key.write_bytes(pem)
  data.write_bytes(raw)
  sig.write_bytes(bytes.fromhex(signature.decode('ascii')))
  verify = subprocess.run(['/usr/bin/openssl', 'pkeyutl', '-verify', '-pubin', '-inkey', key, '-rawin', '-in', data,
                           '-sigfile', sig], timeout=5, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
  require(verify.returncode == 0, 'signature')
  obj = json.loads(raw, object_pairs_hook=unique)
  require(type(obj) is dict and set(obj) == {'target', 'serial', 'files'} and obj['target'] == TARGET and
          type(obj['serial']) is int and 2 <= obj['serial'] <= 2147483647, 'manifest')
  files = obj['files']
  require(type(files) is list and len(files) == 3, 'manifest')
  for item, limit in zip(files, (LIMIT, 512 << 20, 512 << 20), strict=True):
    require(type(item) is dict and set(item) == {'name', 'size', 'sha256'} and type(item['name']) is str and
            type(item['size']) is int and 0 < item['size'] <= limit and type(item['sha256']) is str and
            re.fullmatch('[0-9a-f]{64}', item['sha256']), 'manifest')
  match = re.fullmatch(r'nx4-parallax-px([0-9]{3,6})\.tar\.gz', files[1]['name'])
  require(files[0]['name'] == SELECTOR and match and files[2]['name'] == 'nx4-noo-px' + match[1] + '.tar.gz', 'manifest')
  return obj


def check_version(active, requested, previous, raw):
  require(requested['serial'] > active['serial'] or (requested['serial'] == active['serial'] and raw == previous), 'serial')


def check_selector(archive, release):
  expected = release['files'][0]
  require(len(archive) == expected['size'] and hashlib.sha256(archive).hexdigest() == expected['sha256'], 'selector')


def installer(archive, release, dest):
  # Private directory. No tar path, symlink, permission or owner is applied to the host.
  check_selector(archive, release)
  dest.mkdir(mode=0o700)
  missing = MEMBERS.copy()
  with tarfile.open(fileobj=io.BytesIO(archive), mode='r:') as tar:
    for item in tar:
      name = item.name.removeprefix('grid8-timing/')
      require(item.name == 'grid8-timing/' + name and name in missing and item.isreg() and 0 < item.size <= LIMIT, 'selector')
      missing.remove(name)
      (dest / name).write_bytes(tar.extractfile(item).read())
  require(not missing, 'selector')
  api = SimpleNamespace(**runpy.run_path(str(dest / 'install.py')))
  require(api.SERVER == SERVER and api.link.DATA == DATA and api.link.STORE.parent == DATA and
          api.link.ADDON.parent == SERVER.parent and api.link.ADDON.name.startswith('nx4_grid8_') and
          api.link.STORE.name.startswith('nx4-grid8-'), 'installer')
  require([api.BUNDLES[k] for k in (api.link.PX, api.link.NOO)] == [(f['name'], f['sha256']) for f in release['files'][1:]], 'installer')
  api.addon_files()
  return api
