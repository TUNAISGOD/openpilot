"""Build the small NX4 selector archive on a PC without copying engine or model data."""
import argparse
import hashlib
import io
from pathlib import Path
import tarfile

ROOT = Path(__file__).resolve().parent
FILES = ('install.py', 'nx4_px_link.py', 'prepare_engine.py', 'frame_timing.py', 'host_sensors.py', 'README.md')


def build(dest, *, overrides=None):
  files = {}
  for name in FILES:
    folder = ROOT.parent if name == 'host_sensors.py' else ROOT if name == 'frame_timing.py' else ROOT / 'px_link'
    data = overrides[name] if overrides and name in overrides else (folder / name).read_bytes().replace(b'\r\n', b'\n')
    if name.endswith('.py'):
      compile(data, name, 'exec')
    files[name] = data
  files['SHA256SUMS'] = ''.join(f'{hashlib.sha256(data).hexdigest()}  {name}\n'
                                for name, data in files.items()).encode()
  with tarfile.open(dest, 'x', format=tarfile.USTAR_FORMAT) as archive:
    for name, data in files.items():
      info = tarfile.TarInfo('grid8-timing/' + name)
      info.size = len(data)
      info.mode = 0o644
      archive.addfile(info, io.BytesIO(data))
  print(hashlib.sha256(dest.read_bytes()).hexdigest(), dest.name, sep='  ')


if __name__ == '__main__':
  parser = argparse.ArgumentParser(description=__doc__)
  parser.add_argument('archive', type=Path)
  build(parser.parse_args().archive)
