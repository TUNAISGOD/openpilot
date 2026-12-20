import ast
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory

from openpilot.system.manager.modem_config import app_owns_modem


class TestModemConfig(unittest.TestCase):
  def test_manager_modem_selection(self):
    # Exercise the actual manager gate without loading cereal or starting a process.
    source = Path(__file__).parents[1] / "process_config.py"
    tree = ast.parse(source.read_text(encoding="utf-8"))
    modem = next(node for node in ast.walk(tree) if isinstance(node, ast.Call) and isinstance(node.func, ast.Name)
                 and node.func.id == "PythonProcess" and node.args[0].value == "modem")
    enabled = next(arg.value for arg in modem.keywords if arg.arg == "enabled")
    gate = compile(ast.Expression(enabled), str(source), "eval")
    with TemporaryDirectory() as tmp:
      root = Path(tmp)
      model = root / "sys/firmware/devicetree/base/model"
      service = root / "usr/lib/systemd/system/modem.service"
      model.parent.mkdir(parents=True)
      service.parent.mkdir(parents=True)

      def selected(tici=True):
        return eval(gate, {"TICI": tici, "app_owns_modem": lambda: app_owns_modem(root)})

      self.assertFalse(selected())
      for os_modem in (False, True):
        if os_modem:
          service.touch()
        for name in ("comma tici", "C3", "unknown", "comma tizi", "C3X", "comma mici", "C4"):
          with self.subTest(model=name, os_modem=os_modem):
            model.write_bytes(f"{name}\0\n".encode())
            self.assertFalse(selected(False))
            self.assertEqual(selected(), not os_modem and name != "unknown")
