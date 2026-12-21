"""Verify signed Parallax / NOO inputs on a PC, without installing or extracting them."""
import argparse
import base64
import hashlib
import json
from pathlib import Path
import tarfile

from cryptography.exceptions import InvalidSignature
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PublicKey

DATA = Path(__file__).resolve().parents[2] / 'rust/crates/jetlink/data'
SOURCE = 'c335f5e14a242a2ea9f72f8769b19626d6877173'
NX4 = Path(__file__).resolve().parents[1] / 'jetlink/nx4_ccnc'
SOURCES = {
  '420': {'parallax': '6d4f9e6f251c6a53c878c83699210269f408e822', 'noo': '8259e3e08d88c8cd92d128e48feec5351acb3869'},
  '421': {'parallax': 'a13462183fecceab35199ae8169fa4d896ede6a1'},
}
WEIGHTS = 'openpilot/selfdrive/modeld/parallax/heads/parallax_v4.npz'
WEIGHTS_SHA = {'420': '9a9f503c6e0e12f3a30549aeb10092e571b8e739652fe8c544e85c93e970d248',
               '421': '1a6d35942efb7add6a7ada28188f8328379e4dd79c9313d71a7515affcdf6ee5'}
LIB = 'third_party/jetlink/jetlink/'
PLANS = {'turn.plan': '08ab0ace378b356ce5be641ebb69d8a49d21daac6ded7f6a01b7378487c95d17',
         'curb.plan': 'bd124ad673fd65e27f062a288253e376b1b76881077120119097f21ee0711aad'}
SPEC_SHA = '50f643820370cb61799f1c871b71ee3753ba517cc5e00a5813b1065a84cd2900'
# ajouatom/openpilot@a44c8c6b tools/jetlink/release-signing-public.pem, raw Ed25519.
PUBLIC_KEY = bytes.fromhex('121348f23e9558e9e3d3f2400fe09b34b4a7255654cc282a5a6139ed03bc60ec')


def canonical(value):
  return json.dumps(value, sort_keys=True, separators=(',', ':'), allow_nan=False).encode()


def verify_pins(release, spec, source=SOURCE):
  payload = {key: value for key, value in release.items() if key != 'signature'}
  signature = base64.b64decode(release['signature'], validate=True)
  Ed25519PublicKey.from_public_bytes(PUBLIC_KEY).verify(signature, canonical(payload))
  if (release['source_commit'] != source or release['format'] != 1 or release['storage_format'] != 1 or
      release['runtime'] != {'arch': 'aarch64', 'l4t': '36.4.7', 'tensorrt': '10.3.0'}):
    raise ValueError('Unexpected release or Jetson ABI')
  if (hashlib.sha256(canonical(spec)).hexdigest() != SPEC_SHA or
      (spec['sha256'], spec['nbytes']) != (release['model']['sha256'], release['model']['size'])):
    raise ValueError('Unexpected Parallax graph or wire contract')


def verify_asset(path, pin):
  if path.is_symlink() or not path.is_file() or path.stat().st_size != pin['size']:
    raise ValueError(f'{path}: unexpected file type or length')
  with path.open('rb') as stream:
    if hashlib.file_digest(stream, 'sha256').hexdigest() != pin['sha256']:
      raise ValueError(f'{path}: SHA-256 mismatch')


def profile_source(profile, version):
  if profile == 'noo' and version != '420':
    raise ValueError('NX4 keeps the split Springbock NOO v8 runtime with --version 420')
  return SOURCES[version][profile]


def verify_inputs(profile, bundle, onnx, version='420'):
  legacy = profile == '3104'
  source = SOURCE if legacy else profile_source(profile, version)
  manifest = DATA / 'parallax-release.json' if legacy else NX4 / ('px' + version) / (profile + '-release.json')
  release = json.loads(manifest.read_bytes())
  spec = json.loads((DATA / 'parallax.json').read_bytes())
  verify_pins(release, spec, source)
  verify_asset(bundle, release['bundle'])
  verify_asset(onnx, release['model'])
  with tarfile.open(bundle, mode='r:gz') as archive:
    commit = archive.extractfile('SOURCE_COMMIT').read().decode().strip()
    graph = json.load(archive.extractfile('openpilot/selfdrive/modeld/jetlink/jetson_model.json'))
    if commit != source or graph != spec:
      raise ValueError('Bundled Jetson source or graph does not match the signed profile')
    if not legacy:
      files = {WEIGHTS: WEIGHTS_SHA[version]}
      plans = {name for name in archive.getnames() if name.endswith('.plan')}
      if profile == 'noo':
        files.update({LIB + name: sha for name, sha in PLANS.items()})
      if plans != {name for name in files if name.endswith('.plan')}:
        raise ValueError('Unexpected NOO engine set')
      for name, sha in files.items():
        if not archive.getmember(name).isfile() or hashlib.file_digest(archive.extractfile(name), 'sha256').hexdigest() != sha:
          raise ValueError(f'Invalid policy asset: {name}')
  return release, spec


def main():
  parser = argparse.ArgumentParser(description=__doc__)
  parser.add_argument('bundle', type=Path)
  parser.add_argument('onnx', type=Path)
  parser.add_argument('--profile', choices=('3104', 'parallax', 'noo'), default='3104')
  parser.add_argument('--version', choices=SOURCES, help='Grid8 release, default 420')
  args = parser.parse_args()
  if args.profile == '3104' and args.version:
    parser.error('--version requires --profile parallax or noo')
  try:
    release, _ = verify_inputs(args.profile, args.bundle, args.onnx, args.version or '420')
  except InvalidSignature:
    parser.error('Invalid Jetson release signature')
  except (KeyError, TypeError, OSError, ValueError, tarfile.TarError) as error:
    parser.error(str(error))
  print('Verified', args.profile, 'Jetson', release['source_commit'])
  for asset in ('bundle', 'model'):
    print(asset, release[asset]['size'], release[asset]['sha256'])


if __name__ == '__main__':
  main()
