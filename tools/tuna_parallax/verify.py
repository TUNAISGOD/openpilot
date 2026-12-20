"""Verify the signed Personal 3.10.4 inputs on a PC, without installing or extracting them."""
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
SPEC_SHA = '50f643820370cb61799f1c871b71ee3753ba517cc5e00a5813b1065a84cd2900'
# ajouatom/openpilot@a44c8c6b tools/jetlink/release-signing-public.pem, raw Ed25519.
PUBLIC_KEY = bytes.fromhex('121348f23e9558e9e3d3f2400fe09b34b4a7255654cc282a5a6139ed03bc60ec')


def canonical(value):
  return json.dumps(value, sort_keys=True, separators=(',', ':'), allow_nan=False).encode()


def verify_pins(release, spec):
  payload = {key: value for key, value in release.items() if key != 'signature'}
  signature = base64.b64decode(release['signature'], validate=True)
  Ed25519PublicKey.from_public_bytes(PUBLIC_KEY).verify(signature, canonical(payload))
  if (release['source_commit'] != SOURCE or release['format'] != 1 or release['storage_format'] != 1 or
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


def main():
  parser = argparse.ArgumentParser(description=__doc__)
  parser.add_argument('bundle', type=Path)
  parser.add_argument('onnx', type=Path)
  args = parser.parse_args()
  try:
    release = json.loads((DATA / 'parallax-release.json').read_bytes())
    spec = json.loads((DATA / 'parallax.json').read_bytes())
    verify_pins(release, spec)
    verify_asset(args.bundle, release['bundle'])
    verify_asset(args.onnx, release['model'])
    with tarfile.open(args.bundle, mode='r:gz') as archive:
      commit = archive.extractfile('SOURCE_COMMIT').read().decode().strip()
      graph = json.load(archive.extractfile('openpilot/selfdrive/modeld/jetlink/jetson_model.json'))
      if commit != SOURCE or graph != spec:
        raise ValueError('Bundled Jetson source or graph does not match the signed profile')
  except InvalidSignature:
    parser.error('Invalid Jetson release signature')
  except (KeyError, TypeError, OSError, ValueError, tarfile.TarError) as error:
    parser.error(str(error))
  print(f'Verified Personal 3.10.4, Jetson {SOURCE}')
  for asset in ('bundle', 'model'):
    print(asset, release[asset]['size'], release[asset]['sha256'])


if __name__ == '__main__':
  main()
