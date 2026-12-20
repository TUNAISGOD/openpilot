"""Jetson display sensors, with a synthetic sysfs tree and no device access."""
import sys
import threading
from types import SimpleNamespace as NS

import pytest

import host_sensors as sensors


def write(root, name, value):
  path = root / name
  path.parent.mkdir(exist_ok=True, parents=True)
  path.write_text(f'{value}\n')


def test_tegra_units_and_labeled_board_input(tmp_path):
  gpu = 'devices/platform/bus@0/17000000.gpu/load'
  write(tmp_path, gpu, 73)
  ina = tmp_path / 'class/hwmon/hwmon9'
  for key, value in {'name': 'ina3221', 'in1_label': 'VDD_CPU_GPU_CV', 'in1_input': 5000, 'curr1_input': 500,
                     'in2_label': 'VDD_IN', 'in2_input': 5000, 'curr2_input': 2450}.items():
    write(ina, key, value)
  assert sensors.sample(tmp_path) == {'gpu_percent': 7.3, 'power_w': 12.25}
  (ina / 'curr2_input').unlink()
  write(tmp_path, gpu, 1000)
  assert sensors.sample(tmp_path) == {'gpu_percent': 100}
  write(ina, 'curr2_input', 0)
  write(tmp_path, gpu, 0)
  assert sensors.sample(tmp_path) == {'gpu_percent': 0, 'power_w': 0}


@pytest.mark.parametrize('tach_first', [False, True])
@pytest.mark.parametrize('rpm', [0, 3012])
def test_dedicated_tach_wins_in_either_order(tmp_path, tach_first, rpm):
  paths = [tmp_path / f'class/hwmon/hwmon{i}' for i in (0, 1)]
  tach, fan = paths if tach_first else reversed(paths)
  write(tach, 'name', 'pwm_tach')
  write(tach, 'rpm', rpm)
  write(fan, 'name', 'pwmfan')
  write(fan, 'fan1_input', 0 if rpm else 2200)
  write(fan, 'pwm1', 190)
  assert sensors.sample(tmp_path) == {'fan_rpm': rpm}
  write(tach, 'rpm', 'unavailable')
  assert sensors.sample(tmp_path) == {'fan_rpm': 0 if rpm else 2200}
  (fan / 'fan1_input').unlink()
  assert sensors.sample(tmp_path) == {}


@pytest.mark.parametrize('bad', ['-1', 'nan', '2.2', '999999', ''])
def test_bad_channels_are_not_clamped_or_converted_to_zero(tmp_path, bad):
  write(tmp_path, 'devices/gpu.0/load', bad)
  hwmon = tmp_path / 'class/hwmon'
  write(hwmon, 'hwmon0/name', 'pwm_tach')
  write(hwmon, 'hwmon0/rpm', bad)
  write(hwmon, 'hwmon1/name', 'ina3221')
  write(hwmon, 'hwmon1/in1_label', 'VDD_IN')
  write(hwmon, 'hwmon1/in1_input', 5000)
  write(hwmon, 'hwmon1/curr1_input', bad)
  assert sensors.sample(tmp_path) == {}


def test_blocked_driver_never_holds_up_read_or_refreshes_old_data(monkeypatch):
  started, release = threading.Event(), threading.Event()
  now = 20.

  def blocked():
    started.set()
    release.wait(3)
    return {'gpu_percent': 80}

  def stop(_):
    raise StopIteration

  def once():
    with pytest.raises(StopIteration):
      cache.run()

  monkeypatch.setattr(sensors, 'sample', blocked)
  monkeypatch.setattr(sensors, 'time', NS(monotonic=lambda: now, sleep=stop))
  cache = sensors.SensorCache()
  assert cache.read() == {}
  cache.snapshot = (19., {'fan_rpm': 1000})
  worker = threading.Thread(target=once)
  worker.start()
  try:
    assert started.wait(2)
    assert cache.read() == {'fan_rpm': 1000, 'age_s': 1.}
    now = 22.
    assert cache.read() == {}
    now = 23.
  finally:
    release.set()
    worker.join(2)
  assert not worker.is_alive() and cache.read() == {}


def test_only_usb_jetson_attaches_and_keeps_original_fields(monkeypatch):
  class Usb:
    pass

  monkeypatch.setitem(sys.modules, 'jetlink.transport.usbbulk', NS(UsbBulkTransport=Usb))
  monkeypatch.setattr(sensors, 'sensor_worker', lambda: NS(read=lambda: {'gpu_percent': 0, 'age_s': 0.1}))
  original = NS(read=lambda: {'gpu_load_pct': 60, 'device_model': 'original'})
  display = NS(original=original, health=None)
  sensors.attach_sensors(display, Usb())
  assert display.original is original
  display.health = object()
  sensors.attach_sensors(display, object())
  assert display.original is original
  sensors.attach_sensors(display, Usb())
  assert display.original.read() == {**original.read(), 'carrot_sensors': {'gpu_percent': 0, 'age_s': 0.1}}
