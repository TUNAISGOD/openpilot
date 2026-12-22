"""로컬 임시 저장소에서 콤마4 패키지와 수동 업데이트를 검증한다."""

import io
import json
import os
from pathlib import Path
import shutil
import struct
import subprocess
import sys
import tarfile
import tempfile
import unittest
from unittest import mock

TOOLS = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(TOOLS))
import tuna_c4_install as installer  # noqa: E402
import tuna_c4_package as package  # noqa: E402


def minimal_elf(payload):
    header = b"\x7fELF\x02\x01\x01" + b"\0" * 9 + struct.pack(
        "<HHIQQQIHHHHHH", 3, 183, 1, 120, 64, 0, 0, 64, 56, 1, 0, 0, 0,
    )
    size = 120 + len(payload)
    return header + struct.pack("<IIQQQQQQ", 1, 5, 0, 0, 0, size, size, 4096) + payload


def write_bundle(path, entries):
    # 여기서는 zstd 앞단을 통과시키고 실제 tar 경로 및 설치를 검사한다.
    with tarfile.open(path, "w") as archive:
        for name, payload in entries.items():
            entry = tarfile.TarInfo(name)
            if isinstance(payload, str):
                entry.type = tarfile.SYMTYPE
                entry.linkname = payload
                archive.addfile(entry)
            else:
                entry.size = len(payload)
                archive.addfile(entry, io.BytesIO(payload))


@unittest.skipUnless(os.name == "posix", "Linux fixture")
class TUNAReleaseTest(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.workspace = Path(temporary.name)
        self.root = self.workspace / "source"
        self.root.mkdir()
        self.output = self.workspace / "archive"
        self.build = self.workspace / "build"
        self.store = self.root / "rust/.runtime-packages/tuna-c4"
        self.transaction = self.store / "transaction"
        self.live = self.root / installer.BIN
        self.git("init", "-q", "-b", "TUNA-RUST")
        self.git("config", "user.name", "Fixture")
        self.git("config", "user.email", "fixture@example.invalid")
        self.git("config", "commit.gpgsign", "false")
        self.put(".gitignore", b"/rust/bin/\n/rust/.device-built\n/rust/.runtime-packages/\n")
        self.put("launch_openpilot.sh", b"legacy launcher\n")
        self.commit("legacy")
        self.legacy = self.head()
        self.put("launch_openpilot.sh", b"packaged launcher\n")
        self.put("launch_env.sh", (TOOLS.parents[1] / "launch_env.sh").read_bytes())
        self.put(package.HELPER, (TOOLS / "device_stage_update.sh").read_bytes())
        self.put(installer.CODEC, (TOOLS.parents[1] / installer.CODEC).read_bytes())
        for name in ("tuna_c4_package.py", "tuna_c4_install.py", "agnos_runtime.py"):
            self.put(f"rust/tools/{name}", (TOOLS / name).read_bytes())
        self.put("panda/board/obj/panda.bin.signed", b"checkout firmware")
        self.put(package.BUILD_ARGS, json.dumps([
            "build", "--release", "--target", package.TARGET, "--bin",
            "openpilot-launch", "--bin", "openpilot-runtime-install", "--bin", "openpilot-card",
        ]).encode())
        self.put("opendbc_repo/opendbc/dbc/vehicle.dbc", b"checkout DBC")
        self.put("device-inputs/usbgpu-models/model/manifest.json", b'{"test":true}')
        runtime = {
            "rust/bin/lib/libfixture.so.1": b"runtime library",
            "rust/bin/lib/libfixture.so": "libfixture.so.1",
            "rust/bin/driving-models/default": b"default model",
            "rust/bin/driver-models/default": b"default driver model",
            "rust/bin/radarcan-dbc/vehicle.dbc": b"bundled DBC",
            "panda/board/obj/panda.bin.signed": b"firmware",
            "openpilot/selfdrive/carrot/xiaoge/assets/lane.onnx": b"materialized model",
        }
        bundles = {
            "assets": runtime,
            "cheddar": {"rust/bin/driving-models-cheddar/model": b"optional model"},
            "recog": {
                f"{installer.RECOG}/carrot_lane_v2.onnx": b"recognizer lane model",
                f"{installer.RECOG}/carrot_obst_v3.onnx": b"recognizer obstacle model",
            },
        }
        lines = []
        for name, members in bundles.items():
            filename = f"{name}.tar.zst.000"
            bundle = self.root / "device-inputs" / filename
            write_bundle(bundle, members)
            lines.append(f'{package.describe(bundle)["sha256"]}  {filename}\n')
        self.put(package.INPUTS, "".join(lines).encode())
        self.commit("package source")
        self.source = self.head()
        self.build.mkdir()
        (self.build / "openpilot-launch").write_bytes(minimal_elf(b"launch"))
        (self.build / "openpilot-card").write_bytes(minimal_elf(b"card"))
        package.pack(self.root, self.source, self.build, self.output)
        self.data = (self.output / Path(package.MANIFEST).name).read_bytes()
        self.put(package.MANIFEST, self.data)
        self.commit("manifest")
        self.release = self.head()
        self.manifest = package.check_manifest(self.root, self.release, self.data)
        self.store.mkdir(parents=True)

    def git(self, *args):
        return subprocess.check_output(
            ["git", "-C", str(self.root), *args], stderr=subprocess.PIPE,
        ).strip()

    def put(self, path, data):
        target = self.root / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(data)

    def commit(self, message):
        self.git("add", "-A")
        self.git("commit", "-qm", message)

    def head(self):
        return self.git("rev-parse", "HEAD").decode()

    def cached_release(self):
        cache = self.store / "pending"
        cache.mkdir()
        package.unpack_package(self.output / package.ARCHIVE, self.manifest, cache)
        installer.write_json(cache / installer.RECEIPT, installer.install_record(self.release, self.data, self.manifest))

    def test_legacy_pull_after_os_upgrade(self):
        self.put("AGNOS", b"")
        self.put("VERSION", b"19.8-carrot-bt1")
        installer.check_os_transition({}, self.root)
        installer.check_os_transition(self.manifest, self.root)
        self.put("VERSION", b"20.8-carrot-bt1\n")
        installer.check_os_transition(self.manifest, self.root)
        with self.assertRaises(package.PackageError):
            installer.check_os_transition({}, self.root)

    def test_release_must_target_the_c4_agnos_version(self):
        self.assertEqual(self.manifest["agnos_version"], "20.8-carrot-bt1")
        stale = dict(self.manifest, agnos_version="19.8-carrot-bt1")
        with self.assertRaises(package.PackageError):
            package.check_manifest(self.root, self.release, json.dumps(stale))

    def test_depth_one_release_when_origin_is_not_tuna(self):
        checkout = self.workspace / "shallow"
        subprocess.run(["git", "clone", "-q", "--depth=1", "--origin", "tuna",
                        self.root.as_uri(), str(checkout)], check=True)
        package.git(checkout, "remote", "add", "origin", (self.workspace / "unrelated").as_uri())
        package.git(checkout, "config", f"url.{self.root.as_uri()}.insteadOf", package.SOURCE_REPOSITORY)
        self.assertNotEqual(package.git(checkout, "cat-file", "-e", self.source, check=False).returncode, 0)
        self.assertEqual(package.check_manifest(checkout, self.release, self.data, fetch_source=True), self.manifest)
        self.assertEqual(package.git(checkout, "rev-parse", "HEAD").stdout.strip().decode(), self.release)
        self.assertEqual(package.git(checkout, "rev-parse", "--abbrev-ref", "@{upstream}").stdout.strip(), b"tuna/TUNA-RUST")

    def test_release_download_waits_for_early_network(self):
        archive = self.workspace / "sample"
        codes = iter([6, 7, 18, 28, 0])

        def attempt(cmd, timeout):
            self.assertLess(timeout, 900)
            self.assertNotIn("--retry", cmd)
            self.assertEqual(cmd[cmd.index("--proto-redir") + 1], "=https")
            code = next(codes)
            self.assertEqual("-C" in cmd, code in (28, 0))
            if code == 18:
                archive.write_bytes(b"partial")
            return subprocess.CompletedProcess(cmd, code)

        with mock.patch.object(installer.subprocess, "run", side_effect=attempt), mock.patch("time.sleep") as sleep:
            installer.download_release(archive, 123, self.manifest["url"])
        self.assertEqual(sleep.call_count, 4)
        self.assertEqual(archive.read_bytes(), b"partial")
        with mock.patch.object(installer.subprocess, "run", return_value=subprocess.CompletedProcess([], 6)) as run, \
                mock.patch("time.monotonic", side_effect=[0, 54]), self.assertRaises(subprocess.CalledProcessError):
            installer.download_release(archive, 123, self.manifest["url"])
        run.assert_called_once()

    def test_resume_restarts_only_after_range_failure(self):
        archive = self.workspace / "sample"
        for code in (33, 36, 22, 23):
            archive.write_bytes(b"part")
            with mock.patch.object(installer.subprocess, "run", side_effect=[
                subprocess.CompletedProcess([], code), subprocess.CompletedProcess([], 0),
            ]) as run:
                if code in (33, 36):
                    installer.download_release(archive, 123, self.manifest["url"])
                    self.assertFalse(archive.exists())
                    self.assertNotIn("-C", run.call_args_list[1].args[0])
                else:
                    with self.assertRaises(subprocess.CalledProcessError):
                        installer.download_release(archive, 123, self.manifest["url"])
                    self.assertEqual(archive.read_bytes(), b"part")
                    run.assert_called_once()
                args = run.call_args_list[0].args[0]
                self.assertEqual(args[args.index("-C") + 1], "-")

    def download_fixture(self, data):
        download = self.store / "download"
        download.mkdir()
        (download / "target.sha256").write_text(self.manifest["archive"]["sha256"] + "\n")
        path = download / package.ARCHIVE
        path.write_bytes(data)
        return path

    def test_main_resumes_partial_with_exact_space_and_reuses_pending(self):
        content = (self.output / package.ARCHIVE).read_bytes()
        archive = self.download_fixture(content[:20])
        required = len(content) - 20 + sum(e["size"] for e in self.manifest["binaries"].values())
        argv = ["helper", "prepare", "--root", str(self.root)]
        with mock.patch.object(sys, "argv", argv), mock.patch.object(shutil, "disk_usage") as usage:
            usage.return_value.free = required - 1
            with self.assertRaisesRegex(package.PackageError, "insufficient space"):
                installer.main()
            usage.return_value.free = required
            def resume(path, size, url):
                self.assertEqual(path.read_bytes(), content[:20])
                self.assertEqual(size, len(content))
                with path.open("ab") as f:
                    f.write(content[20:])
            with mock.patch.object(installer, "download_release", side_effect=resume) as download:
                self.assertEqual(installer.main(), 0)
                self.assertFalse(archive.parent.exists())
                self.download_fixture(b"leftover")
                self.assertEqual(installer.main(), 0)
                self.assertFalse(archive.parent.exists())
                download.assert_called_once()

    def test_full_download_checks_digest_and_survives_local_staging_failure(self):
        content = (self.output / package.ARCHIVE).read_bytes()
        archive = self.download_fixture(b"!" + content[1:])
        def prepare():
            return installer.prepare(self.root, self.store, self.release, self.data)
        with self.assertRaisesRegex(package.PackageError, "SHA-256"):
            prepare()
        self.assertFalse(archive.parent.exists())
        self.download_fixture(content)
        with mock.patch.object(installer, "unpack_package", side_effect=OSError("disk full")), self.assertRaises(OSError):
            prepare()
        self.assertEqual(archive.read_bytes(), content)
        with mock.patch.object(installer, "sync_move", side_effect=OSError("I/O")), self.assertRaises(OSError):
            prepare()
        self.assertEqual(archive.read_bytes(), content)
        self.assertFalse((archive.parent / "bin").exists())
        prepare()
        self.assertFalse(archive.parent.exists())

    def test_changed_target_and_unsafe_or_oversized_cache_never_resume(self):
        external = self.workspace / "external"
        external.write_bytes(b"untouched")
        archive = self.download_fixture(b"old")
        marker = archive.parent / "target.sha256"
        def check_empty(path, size, url):
            self.assertFalse(installer.exists(path))
            raise OSError("offline")
        with mock.patch.object(installer, "download_release", side_effect=check_empty):
            for kind in ("target", "marker", "archive", "oversized"):
                if kind == "target":
                    marker.write_text("0" * 64 + "\n")
                elif kind == "marker":
                    marker.unlink()
                    marker.symlink_to(external)
                elif kind == "archive":
                    archive.symlink_to(external)
                else:
                    archive.write_bytes(b"!" * (self.manifest["archive"]["size"] + 1))
                with self.assertRaisesRegex(OSError, "offline"):
                    installer.prepare(self.root, self.store, self.release, self.data)
                self.assertEqual(external.read_bytes(), b"untouched")
                self.assertFalse(marker.is_symlink())
                self.assertEqual(marker.read_text().strip(), self.manifest["archive"]["sha256"])

    def test_unrelated_assets_cannot_replace_a_tracked_lfs_pointer(self):
        key = "openpilot/selfdrive/carrot/web/assets/test.svg"
        self.put(key, b"version https://git-lfs.github.com/spec/v1\noid sha256:" + b"a"*64 + b"\nsize 3\n")
        self.commit("tracked LFS pointer")
        candidate = self.workspace / "candidate" / key
        candidate.parent.mkdir(parents=True)
        candidate.write_bytes(b"bad")
        with self.assertRaisesRegex(package.PackageError, "LFS pointer"):
            installer.needs_asset(self.root, self.head(), self.workspace / "candidate", key)

    @unittest.skipUnless(shutil.which("git-lfs"), "requires git-lfs")
    def test_large_lfs_asset_is_checked_against_its_staged_length(self):
        key = "openpilot/selfdrive/carrot/xiaoge/assets/test.onnx"
        body = b"model" * 16384
        pointer = f"version https://git-lfs.github.com/spec/v1\noid sha256:{package.digest(body)}\nsize {len(body)}\n"
        self.git("lfs", "install", "--local", "--skip-repo")
        self.put(".gitattributes", b"*.onnx filter=lfs -text\n")
        self.put(key, pointer.encode())
        self.commit("tracked model pointer")
        new = self.workspace / "new"
        (new / key).parent.mkdir(parents=True)
        (new / key).write_bytes(body)
        before = self.git("write-tree")
        self.assertTrue(installer.needs_asset(self.root, self.head(), new, key))
        self.assertEqual((self.root / key).read_text(), pointer)
        self.put(key, body)
        self.git("update-index", "-q", "--refresh")
        self.assertEqual(self.git("status", "--porcelain", "--", key), b"")
        self.assertEqual(self.git("write-tree"), before)
        self.put(key, b"local model")
        with self.assertRaisesRegex(package.PackageError, "locally changed"):
            installer.needs_asset(self.root, self.head(), new, key)
        self.git("add", "--", key)
        saved = self.git("write-tree")
        self.put(key, pointer.encode())
        with self.assertRaisesRegex(package.PackageError, "index entry"):
            installer.needs_asset(self.root, self.head(), new, key)
        self.assertEqual(self.git("write-tree"), saved)

    def test_reproducible_and_exact_package(self):
        repeat = self.workspace / "repeat"
        package.pack(self.root, self.source, self.build, repeat)
        for file in self.output.iterdir():
            self.assertEqual(file.read_bytes(), (repeat / file.name).read_bytes())
        self.assertEqual(sorted(self.manifest["binaries"]), ["openpilot-card", "openpilot-launch"])
        self.put("launch_openpilot.sh", b"different sources\n")
        self.commit("unrelated to package")
        with self.assertRaisesRegex(package.PackageError, "immediate build source"):
            package.check_manifest(self.root, self.head(), self.data)

    def test_reject_archive_links_traversal_and_wrong_signature(self):
        archive = self.workspace / "invalid.tar.gz"
        target = self.workspace / "extracted"
        target.mkdir()
        for name, kind in (("../evil", tarfile.REGTYPE), ("openpilot-launch", tarfile.SYMTYPE)):
            with tarfile.open(archive, "w:gz") as tar:
                member = tarfile.TarInfo(name)
                member.type = kind
                member.linkname = "../evil"
                tar.addfile(member)
            with self.assertRaisesRegex(package.PackageError, "size or SHA-256"):
                package.unpack_package(archive, self.manifest, target)
            explicit = {**self.manifest, "archive": package.describe(archive)}
            with self.assertRaisesRegex(package.PackageError, "unexpected release archive member"):
                package.unpack_package(archive, explicit, target)
        self.assertFalse((self.workspace / "evil").exists())
        executable = self.build / "openpilot-card"
        bad = bytearray(executable.read_bytes())
        bad[18:20] = b"\x3e\0"  # x86_64
        executable.write_bytes(bad)
        with self.assertRaisesRegex(package.PackageError, "ARM64"):
            package.pack(self.root, self.source, self.build, self.workspace / "bad")

    def test_first_use_installs_assets_and_warm_boot_is_offline(self):
        self.cached_release()
        commands = self.workspace / "commands"
        commands.mkdir()
        zstd = commands / "zstd"
        zstd.write_text("#!/bin/sh\nexec cat\n")
        zstd.chmod(0o755)
        with mock.patch.dict(os.environ, {"PATH": f"{commands}:{os.environ['PATH']}"}):
            with mock.patch.object(installer.os, "sync"), mock.patch.object(installer, "check_launcher"):
                installer.install(self.root, self.store, self.transaction, self.release, self.data)
        self.assertEqual((self.live / "radarcan-dbc/vehicle.dbc").read_bytes(), b"checkout DBC")
        self.assertEqual((self.live / "driving-models-cheddar/model").read_bytes(), b"optional model")
        self.assertEqual((self.live / "lib/libfixture.so").read_bytes(), b"runtime library")
        self.assertEqual((self.live / "usbgpu-assets/models/model/manifest.json").read_bytes(), b'{"test":true}')
        self.assertEqual((self.root / "panda/board/obj/panda.bin.signed").read_bytes(), b"checkout firmware")
        self.assertEqual((self.live / ".tuna-tools/tuna_c4_install.py").read_bytes(),
                         (TOOLS / "tuna_c4_install.py").read_bytes())
        self.assertEqual((self.root / installer.RECOG / "carrot_lane_v2.onnx").read_bytes(), b"recognizer lane model")
        self.assertTrue(os.access(self.live / "openpilot-runtime-install", os.X_OK))
        self.assertTrue(installer.codec_ok(self.live))
        self.assertEqual(installer.built_commit(self.root), self.release)
        with mock.patch.object(installer, "prepare", side_effect=AssertionError("unexpected download")):
            installer.install(self.root, self.store, self.transaction, self.release, self.data)

    def test_interruption_restores_old_bin_and_external_asset(self):
        self.put("rust/bin/openpilot-launch", b"old launcher")
        self.put("panda/board/obj/panda.bin.signed", b"old firmware")
        self.put(str(self.transaction.relative_to(self.root) / "new/rust/bin/openpilot-launch"), b"new launcher")
        self.put(str(self.transaction.relative_to(self.root) / "new/panda/board/obj/panda.bin.signed"), b"new firmware")
        launch = self.live / "openpilot-launch"
        firmware = self.root / "panda/board/obj/panda.bin.signed"
        original = installer.sync_move

        def interrupt(src, dst):
            original(src, dst)
            if src == self.live:
                raise KeyboardInterrupt

        with mock.patch.object(installer, "sync_move", side_effect=interrupt):
            with mock.patch.object(installer.os, "sync"), self.assertRaises(KeyboardInterrupt):
                installer.activate(self.root, self.transaction, [str(firmware.relative_to(self.root)), installer.BIN])
        self.assertFalse(launch.exists())
        self.assertEqual(firmware.read_bytes(), b"new firmware")
        installer.recover(self.root, self.transaction)
        self.assertEqual(launch.read_bytes(), b"old launcher")
        self.assertEqual(firmware.read_bytes(), b"old firmware")

    def test_legacy_manual_pull_keeps_local_files_and_recovers_source(self):
        self.git("branch", "published", self.release)
        self.git("reset", "--keep", self.legacy)
        self.put("rust/.device-built", self.legacy.encode() + b"\n")
        self.put("rust/bin/openpilot-launch", b"old launcher")
        (self.live / "openpilot-launch").chmod(0o755)
        self.put("local-configuration", b"user data")
        command = [
            "bash", str(TOOLS / "device_stage_update.sh"), "--stage-update",
            "--root", str(self.root), "--target", "published", "--ff-only",
        ]
        subprocess.run(command, check=True, capture_output=True)
        self.assertEqual(self.head(), self.release)
        with mock.patch.object(installer, "prepare", side_effect=package.PackageError("corrupt release")):
            with mock.patch.object(sys, "argv", ["installer", "install", "--root", str(self.root)]):
                self.assertEqual(installer.main(), 20)
        self.assertEqual(self.head(), self.legacy)
        self.assertEqual(self.git("branch", "--show-current"), b"TUNA-RUST")
        self.assertEqual((self.root / "local-configuration").read_bytes(), b"user data")
        self.assertEqual((self.live / "openpilot-launch").read_bytes(), b"old launcher")
        subprocess.run(command, check=True, capture_output=True)
        self.assertEqual(self.head(), self.release)
        self.put("launch_openpilot.sh", b"local experiment\n")
        with self.assertRaises(subprocess.CalledProcessError):
            installer.restore_source(self.root, self.release)
        self.assertEqual(self.head(), self.release)
        self.assertEqual((self.root / "launch_openpilot.sh").read_bytes(), b"local experiment\n")


if __name__ == "__main__":
    unittest.main()
