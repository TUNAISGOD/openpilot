"""Offline overlay tests. No Jetson release files are installed or executed."""
import hashlib
import json
from pathlib import Path

import pytest

import prepare_sensors as prepare


def test_only_runtime_entry_and_sensor_module_are_staged(tmp_path, monkeypatch):
  root, output = tmp_path / 'source', tmp_path / 'overlay'
  sources = {
    'tools/jetlink/server.py': b'# CCNC\n',
    'tools/jetlink/ccnc_lane_aux.py': b'# auxiliary handler\n',
    prepare.MAIN: b'def serve(session, transport):\n    try:\n        session.serve_forever()\n    finally:\n        session.close()\n',
  }
  for name, data in sources.items():
    (root / name).parent.mkdir(parents=True, exist_ok=True)
    (root / name).write_bytes(data)
  with pytest.raises(ValueError, match='mismatch'):
    prepare.stage(root, output)
  assert not output.exists()
  pinned = {name: hashlib.sha256(data).hexdigest() for name, data in sources.items()}
  monkeypatch.setattr(prepare, 'PINNED', pinned)
  with pytest.raises(ValueError, match='outside'):
    prepare.stage(root, root / 'overlay')
  result = prepare.stage(root, output)
  assert result == json.loads((output / 'sensors-manifest.json').read_text())
  assert result['originals'] == pinned
  assert set(result['files']) == {prepare.MAIN, prepare.MODULE}
  for name, sha in result['files'].items():
    assert hashlib.sha256((output / name).read_bytes()).hexdigest() == sha
  module = Path(__file__).resolve().parents[1] / 'host_sensors.py'
  assert (output / prepare.MODULE).read_text() == module.read_text()
  patched = (output / prepare.MAIN).read_text()
  assert patched.index('attach_sensors(session.telemetry, transport)') < patched.index('session.serve_forever()') < patched.index('session.close()')
  assert all((root / name).read_bytes() == data for name, data in sources.items())
  with pytest.raises(ValueError, match='new output'):
    prepare.stage(root, output)
  (root / prepare.MODULE).touch()
  with pytest.raises(ValueError, match='already present'):
    prepare.stage(root, tmp_path / 'repeat')
