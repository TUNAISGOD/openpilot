from pathlib import Path


def app_owns_modem(root: Path = Path("/")) -> bool:
  # AGNOS 20.8 owns PPP even while its service restarts.
  if (root / "usr/lib/systemd/system/modem.service").is_file():
    return False
  try:
    model = (root / "sys/firmware/devicetree/base/model").read_text(encoding="utf-8")
  except (OSError, UnicodeError):
    return False
  return model.rstrip("\0\r\n").lower().removeprefix("comma ") in ("mici", "c4", "tizi", "c3x", "tici", "c3")
