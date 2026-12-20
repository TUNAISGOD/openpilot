"""Optional Jetson USB display metrics. Only the sampler thread touches sysfs."""
from functools import cache
from pathlib import Path
import threading
import time


def _text(path):
  try:
    return path.read_text(encoding='ascii').strip()
  except (OSError, TypeError, ValueError):
    return ''


def _number(path):
  text = _text(path)
  return int(text) if text.isdecimal() and len(text) <= 9 else None


def sample(root=Path('/sys')):
  values = {}
  for name in ('devices/platform/bus@0/17000000.gpu/load', 'class/devfreq/17000000.gpu/device/load',
               'class/devfreq/17000000.ga10b/device/load', 'devices/gpu.0/load'):
    load = _number(root / name)
    if load is not None and load <= 1000:
      values['gpu_percent'] = load / 10  # Tegra reports per mille, even below 10% load.
      break

  for hwmon in sorted((root / 'class/hwmon').glob('hwmon*')):
    name = _text(hwmon / 'name')
    if name == 'ina3221':
      for channel in (1, 2, 3):
        if _text(hwmon / f'in{channel}_label') != 'VDD_IN':
          continue
        mv = _number(hwmon / f'in{channel}_input')
        ma = _number(hwmon / f'curr{channel}_input')
        if mv and ma is not None and mv * ma <= 200_000_000:
          values['power_w'] = mv * ma / 1_000_000
    elif name == 'pwm_tach' or (name in ('pwmfan', 'pwm-fan', 'pwm_fan') and 'fan_rpm' not in values):
      # Prefer the dedicated tachometer even when a pwm-fan driver also
      # publishes fan1_input. hwmon numbering is dynamic across boots.
      for field in ('rpm', 'fan1_input'):  # pwm1 is duty cycle, never a tachometer.
        rpm = _number(hwmon / field)
        if rpm is not None and rpm <= 50_000:
          values['fan_rpm'] = rpm
          break
  return values


class SensorCache:
  def __init__(self):
    self.snapshot = (float('-inf'), {})
    self.active_until = time.monotonic() + 3

  def read(self):
    started, values = self.snapshot
    now = time.monotonic()
    self.active_until = now + 3
    age = now - started
    return {**values, 'age_s': age} if 0 <= age < 3 else {}

  def run(self):
    while True:
      started = time.monotonic()
      if started < self.active_until:
        try:
          # Replace the entire sample, including omissions. Time spent blocked
          # in a driver counts against freshness and never delays a frame.
          self.snapshot = (started, sample())
        except OSError:
          self.snapshot = (started, {})
      time.sleep(1)


@cache
def sensor_worker():
  # The server handles one connection at a time. Reuse even a stuck worker on
  # reconnect, and stop polling sysfs when USB state requests cease.
  sensors = SensorCache()
  try:
    threading.Thread(target=sensors.run, name='jetson-sensors', daemon=True).start()
  except RuntimeError:
    pass  # Display metrics are optional.
  return sensors


class UsbTelemetry:
  def __init__(self, original):
    self.original = original
    self.sensors = sensor_worker()

  def read(self):
    return {**self.original.read(), 'carrot_sensors': self.sensors.read()}


def attach_sensors(display, transport):
  # Both the NX4 and standard DisplayTelemetry create health only on Jetson.
  if getattr(display, 'health', None) is None:
    return
  from jetlink.transport.usbbulk import UsbBulkTransport
  if isinstance(transport, UsbBulkTransport):
    display.original = UsbTelemetry(display.original)
