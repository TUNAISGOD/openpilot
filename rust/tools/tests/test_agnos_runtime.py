import io
import os
from pathlib import Path
import sys
import tempfile
import unittest

TOOLS = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(TOOLS))
import agnos_runtime as runtime  # noqa: E402


class RuntimeTests(unittest.TestCase):
    def test_frames(self):
        # One final, uncompressed block in a single-segment zstd frame.
        frame = bytes.fromhex("28 b5 2f fd 20 03 19 00 00") + b"abc"
        output = io.BytesIO()
        runtime.unzstd(io.BytesIO(frame * 2), output)
        self.assertEqual(output.getvalue(), b"abcabc")
        for bad in (b"", b"invalid", frame[:-1], frame + frame[:-1]):
            with self.assertRaises(ValueError):
                runtime.unzstd(io.BytesIO(bad), io.BytesIO())

    def test_atomic_codec(self):
        packed = (TOOLS.parents[1] / runtime.CODEC).read_bytes()
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            old = root / "active"
            old.write_bytes(b"previous")
            lib = root / "lib"
            lib.mkdir()
            os.link(old, lib / "libx264.so.164")
            self.assertFalse(runtime.codec_ok(root))
            with self.assertRaises(ValueError):
                runtime.install_codec(root, packed[:-1])
            runtime.install_codec(root, packed)
            self.assertTrue(runtime.codec_ok(root))
            self.assertEqual(old.read_bytes(), b"previous")
            lib.rename(root / "backup")
            lib.symlink_to(root / "backup")
            self.assertFalse(runtime.codec_ok(root))
            with self.assertRaises(ValueError):
                runtime.install_codec(root, packed)


if __name__ == "__main__":
    unittest.main()
