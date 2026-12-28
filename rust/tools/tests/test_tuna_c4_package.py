"""로컬 임시 저장소에서 콤마4 패키지와 수동 업데이트를 검증한다."""

import hashlib
from http.server import BaseHTTPRequestHandler, HTTPServer
import io
import json
import lzma
import os
from pathlib import Path
import shutil
import ssl
import struct
import subprocess
import sys
import tarfile
import tempfile
import threading
import unittest  # noqa: TID251 - this offline suite runs with the standard library
from unittest import mock  # noqa: TID251

TOOLS = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(TOOLS))
import tuna_c4_install as installer
import tuna_c4_package as package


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


class UICompanionTest(unittest.TestCase):
    def setUp(self):
        workspace = tempfile.TemporaryDirectory()
        self.addCleanup(workspace.cleanup)
        self.root = Path(workspace.name)
        self.catalog = package.digest(b"settings")
        self.archive = self.root / package.UI_ARCHIVE
        self.stage = self.root / "stage"
        (self.stage / "static/assets").mkdir(parents=True)
        (self.stage / "catalog.sha256").write_text(self.catalog)
        for name in package.UI_PROGRAMS:
            (self.stage / name).write_bytes(minimal_elf(name.encode()))
        # A shared library has a dynamic segment and no process entry point.
        lib = bytearray(minimal_elf(bytes(128)))
        struct.pack_into("<Q", lib, 24, 0)
        struct.pack_into("<H", lib, 56, 2)
        struct.pack_into("<IIQQQQQQ", lib, 120, 2, 4, 176, 0, 0, 16, 16, 8)
        (self.stage / package.UI_LIBRARY).write_bytes(lib)
        for name in ("index.html", "intro.html", "assets/carrot_replay-a.wasm", "assets/carrot_vision-b.wasm"):
            (self.stage / "static" / name).write_text(name)

    def test_companion_is_verified_before_becoming_live(self):
        ui = package.pack_ui(self.stage, self.archive, self.catalog)
        live = self.root / "live"
        package.unpack_ui(self.archive, ui, live)
        self.assertTrue(installer.ui_installed(live, ui))
        self.assertFalse(os.access(live / "static/index.html", os.X_OK))
        (live / "carrot-collector").unlink()
        self.assertFalse(installer.ui_installed(live, ui))
        self.archive.write_bytes(b"broken")
        with self.assertRaises(package.PackageError):
            package.unpack_ui(self.archive, ui, self.root / "bad")

    def test_refuse_wrong_settings_incomplete_and_unsafe_inventory(self):
        with self.assertRaises(package.PackageError):
            package.pack_ui(self.stage, self.archive, package.digest(b"other"))
        ui = package.pack_ui(self.stage, self.archive, self.catalog)
        for name in (package.UI_LIBRARY, "carrot-web", "static/intro.html", "static/assets/carrot_vision-b.wasm"):
            with self.assertRaises(package.PackageError):
                package.validate_ui({**ui, "files": {k: v for k, v in ui["files"].items() if k != name}}, self.catalog)
        ui["files"]["static/../openpilot-launch"] = ui["files"]["carrot-web"]
        with self.assertRaises(package.PackageError):
            package.validate_ui(ui, self.catalog)

    def test_program_and_shared_library_cannot_be_interchanged(self):
        for program, imposter in (("carrot-web", package.UI_LIBRARY), (package.UI_LIBRARY, "carrot-vision")):
            other = self.root / program
            shutil.copyfile(self.stage / imposter, other)
            with self.assertRaises(package.PackageError):
                package.check_elf(other)


class HotspotTest(unittest.TestCase):
    profile = "abc11111-2222-4333-8444-555555555555"

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.path = self.root / "profile"
        patcher = mock.patch.object(package, "HOTSPOT_PROFILE", self.path)
        patcher.start()
        self.addCleanup(patcher.stop)

    def test_never_probe_without_the_registered_wlan0(self):
        with mock.patch.object(subprocess, "run") as nmcli, mock.patch.object(package.socket, "create_connection") as probe:
            self.assertFalse(package.hotspot_available())
            for value in (b"", b"bad-uuid", b"\xff", (self.profile + "\n" + self.profile).encode()):
                self.path.write_bytes(value)
                self.assertFalse(package.hotspot_available())
            nmcli.assert_not_called()
            self.path.write_text(self.profile + "\n")
            for active in ("", f"{self.profile}:eth0\n", f"{self.profile}:wlan0:extra\n",
                           f"{self.profile}:wlan1\n66666666-2222-4333-8444-555555555555:wlan0\n"):
                nmcli.return_value = subprocess.CompletedProcess([], 0, active.encode())
                self.assertFalse(package.hotspot_available())
            for error in (FileNotFoundError(), subprocess.TimeoutExpired("nmcli", 3), subprocess.CalledProcessError(1, [])):
                nmcli.side_effect = error
                self.assertFalse(package.hotspot_available())
            probe.assert_not_called()

    def test_probe_is_bounded_and_a_stopped_app_means_direct(self):
        self.path.write_text(self.profile.upper() + "\n")
        active = subprocess.CompletedProcess([], 0, f"other:eth0\n{self.profile}:wlan0\n".encode())
        with mock.patch.object(subprocess, "run", return_value=active) as nmcli, \
                mock.patch.object(package.socket, "create_connection") as probe:
            self.assertTrue(package.hotspot_available())
            self.assertEqual(nmcli.call_args.args[0], [
                "/usr/bin/nmcli", "-w", "2", "-t", "-f", "UUID,DEVICE", "connection", "show", "--active",
            ])
            self.assertEqual(nmcli.call_args.kwargs["timeout"], 3)
            probe.assert_called_once_with(("172.20.10.1", 9876), timeout=0.5)
            for error in (ConnectionRefusedError(), TimeoutError()):
                probe.side_effect = error
                self.assertFalse(package.hotspot_available())

        with mock.patch.object(subprocess, "run", return_value=subprocess.CompletedProcess([], 0)) as run:
            self.path.unlink()
            package.git(self.root, "fetch", "origin")
            self.assertNotIn("-c", run.call_args.args[0])
            self.assertEqual(run.call_args.kwargs["env"]["no_proxy"], "*")
            installer.download_release(self.root / "a", 3, "https://example.invalid/a")
            self.assertNotIn("--proxy", run.call_args.args[0])
            self.assertIn("*", run.call_args.args[0])

    def test_source_fetch_retries_proxy_errors_only_and_keeps_environment_local(self):
        failure = b"fatal: unable to access 'https://github.com/a/b': Failed to receive SOCKS response, proxy closed connection"
        args = ["fetch", "--no-tags", "--no-write-fetch-head", "--depth=1", package.SOURCE_REPOSITORY, "a"*40]
        with mock.patch.dict(os.environ, {"NO_PROXY": "*", "no_proxy": "github.com"}), \
                mock.patch.object(package, "hotspot_available", return_value=True) as available, \
                mock.patch.object(subprocess, "run", side_effect=[
                    subprocess.CompletedProcess([], 128, b"", failure), subprocess.CompletedProcess([], 0),
                ]) as run:
            package.git(self.root, *args, timeout=60)
            available.assert_called_once()
            proxied, direct = run.call_args_list
            self.assertEqual(proxied.args[0][1:5], [
                "-c", "http.proxy=socks5h://172.20.10.1:9876", "-c", f"http.https://github.com.proxy={package.HOTSPOT_PROXY}",
            ])
            self.assertEqual(proxied.args[0][5:], direct.args[0][1:])
            self.assertEqual(direct.args[0][-len(args):], args)
            self.assertNotIn("-c", direct.args[0])
            for key in ("NO_PROXY", "no_proxy"):
                self.assertEqual(proxied.kwargs["env"][key], "")
                self.assertEqual(direct.kwargs["env"][key], "*")
            self.assertEqual(os.environ["NO_PROXY"], "*")
            self.assertEqual(os.environ["no_proxy"], "github.com")
        for error in (b"fatal: Authentication failed", b"fatal: cannot lock ref 'SOCKS5'",
                      b"error: RPC failed; curl 97 User was rejected by the SOCKS5 server",
                      b"fatal: unable to access 'https://x/': SSL certificate problem: expired"):
            with mock.patch.object(package, "hotspot_available", return_value=True), \
                    mock.patch.object(subprocess, "run", return_value=subprocess.CompletedProcess([], 128, b"", error)) as run, \
                    mock.patch("sys.stderr", new=io.StringIO()), self.assertRaises(subprocess.CalledProcessError):
                package.git(self.root, *args)
            run.assert_called_once()

    def test_socks_failure_resumes_same_file_directly_with_size_and_https_bounds(self):
        for asset, code in ((package.ARCHIVE, 97), ("openpilot-card.xz", 7), ("part.xz", 18)):
            archive = self.root / asset
            url = "https://example.invalid/" + asset

            def transfer(cmd, **kwargs):
                self.assertEqual(cmd[0:2], ["curl", "-q"])
                self.assertEqual(cmd[-2:], [str(archive), url])
                for key, value in (("--max-filesize", "6"), ("--proto", "=https"), ("--proto-redir", "=https")):
                    self.assertEqual(cmd[cmd.index(key) + 1], value)
                if "--proxy" in cmd:
                    self.assertEqual(cmd[2:6], ["--proxy", "socks5h://172.20.10.1:9876", "--noproxy", ""])
                    archive.write_bytes(b"abc")
                    return subprocess.CompletedProcess(cmd, code)
                self.assertEqual(cmd[2:4], ["--noproxy", "*"])
                self.assertEqual(cmd[cmd.index("-C") + 1], "-")
                self.assertEqual(archive.read_bytes(), b"abc")
                archive.write_bytes(b"abcdef")
                return subprocess.CompletedProcess(cmd, 0)

            with mock.patch.object(installer, "hotspot_available", side_effect=[True, False]), \
                    mock.patch.object(subprocess, "run", side_effect=transfer) as run, mock.patch("time.sleep") as sleep:
                installer.download_release(archive, 6, url)
                self.assertEqual(run.call_count, 2)
                self.assertEqual(archive.read_bytes(), b"abcdef")
                sleep.assert_not_called()

    def test_short_read_keeps_a_reachable_proxy_and_complete_cache_skips_probe(self):
        archive = self.root / "delta.xz"
        archive.write_bytes(b"abc")
        with mock.patch.object(installer, "hotspot_available", return_value=True) as available, \
                mock.patch.object(subprocess, "run", side_effect=[
                    subprocess.CompletedProcess([], 18), subprocess.CompletedProcess([], 0),
                ]) as run, mock.patch("time.sleep"):
            installer.download_release(archive, 6, "https://example.invalid/delta.xz")
            self.assertEqual(run.call_count, 2)
            for call in run.call_args_list:
                self.assertIn(package.HOTSPOT_PROXY, call.args[0])
                self.assertIn("-C", call.args[0])
            available.reset_mock()
            archive.write_bytes(b"abcdef")
            installer.download_release(archive, 6, "https://example.invalid/delta.xz")
            available.assert_not_called()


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

    def next_release(self):
        self.commit("updated source")
        self.source = self.head()
        package.pack(self.root, self.source, self.build, self.output)
        self.data = (self.output / Path(package.MANIFEST).name).read_bytes()
        self.put(package.MANIFEST, self.data)
        self.commit("updated manifest")
        self.release = self.head()
        self.manifest = package.check_manifest(self.root, self.release, self.data)

    def runtime_fixture(self, count=2):
        args = (TOOLS.parents[1] / package.BUILD_ARGS).read_bytes()
        if count == 91:
            self.put(package.BUILD_ARGS, args)
        else:
            self.put("source-version", b"next")
        names = package.binary_names((self.root / package.BUILD_ARGS).read_bytes())
        self.assertEqual(len(names), count)
        for name in names:
            # Independent payloads keep small test archives above the XZ threshold.
            payload = hashlib.shake_256(name.encode()).digest(2048)
            (self.build / name).write_bytes(minimal_elf(payload))
        self.next_release()
        self.live.mkdir(parents=True)
        package.unpack_package(self.output / package.ARCHIVE, self.manifest, self.live)
        return names

    def prepare(self, data=None):
        return installer.prepare(self.root, self.store, self.release, data or self.data)

    def fetch(self, path, size, url):
        asset = url.rsplit("/", 1)[1]
        self.assertEqual(url, self.manifest["url"].rsplit("/", 1)[0] + "/" + asset)
        source = self.output / asset
        self.assertEqual(source.stat().st_size, size)
        shutil.copyfile(source, path)

    def check_pending(self, data=None):
        data = data or self.data
        wanted = installer.install_record(self.release, data, json.loads(data))
        pending = self.store / "pending"
        self.assertTrue(installer.same_generation(pending, wanted, verify_hashes=True))
        self.assertFalse((self.store / "download").exists())
        for name in wanted["binaries"]:
            self.assertEqual((pending / name).stat().st_mode & 0o7777, 0o755)
        installer.remove(pending)

    def test_one_and_nineteen_of_91_only_fetch_changed_or_missing_binaries(self):
        names = self.runtime_fixture(91)
        parts = package.incremental_parts(self.manifest)
        self.assertEqual(len(list(self.output.iterdir())), 94)
        subprocess.run(["sha256sum", "--check", "--quiet", package.CHECKSUMS], cwd=self.output, check=True)
        for count in (1, 19):
            changed = names[:count]
            for name in changed:
                raw = (self.build / name).read_bytes()
                (self.live / name).write_bytes(raw[:-1] + bytes([raw[-1] ^ 1]))
            if count > 1:
                (self.live / changed[-1]).unlink()
            progress = []

            def fetch(path, size, url, progress=progress):
                report = json.loads((path.parent / "progress.json").read_bytes())
                self.assertEqual((report["target"], report["file"], report["size"]), (self.release, path.name, size))
                progress.append((report["completed"], report["total"]))
                self.fetch(path, size, url)

            with mock.patch.object(installer, "download_release", side_effect=fetch) as download:
                pending, _ = self.prepare()
            self.assertEqual([call.args[2].split("/")[-1] for call in download.call_args_list],
                             [parts[name]["asset"] for name in changed])
            sizes = [parts[name]["size"] for name in changed]
            self.assertEqual(progress, [(sum(sizes[:i]), sum(sizes)) for i in range(count)])
            self.assertNotEqual((self.live / names[0]).read_bytes(), (pending / names[0]).read_bytes())
            self.assertFalse((self.live / names[-1]).samefile(pending / names[-1]))
            self.check_pending()

    def test_fresh_and_legacy_releases_use_only_the_full_archive(self):
        for kind in ("fresh", "empty", "legacy"):
            manifest = json.loads(self.data)
            if kind == "empty":
                self.live.mkdir(parents=True)
            if kind == "legacy":
                del manifest["incremental"]
                package.unpack_package(self.output / package.ARCHIVE, manifest, self.live)
            data = json.dumps(manifest).encode()
            with mock.patch.object(installer, "download_release", side_effect=self.fetch) as download:
                self.prepare(data)
            self.assertEqual([c.args[2] for c in download.call_args_list], [manifest["url"]])
            self.check_pending(data)

    def test_release_verifier_requires_all_parts_and_checksums(self):
        args = ["package", "verify", "--root", str(self.root), "--archive", str(self.output / package.ARCHIVE)]
        with mock.patch.object(sys, "argv", args):
            package.main()
            sums = self.output / package.CHECKSUMS
            original = sums.read_bytes()
            self.assertEqual(original, subprocess.check_output(
                ["sha256sum", Path(package.MANIFEST).name, package.ARCHIVE], cwd=self.output,
            ))
            sums.write_bytes(original[:-1])
            with self.assertRaisesRegex(package.PackageError, "checksums"):
                package.main()
            sums.write_bytes(original)
            (self.output / package.part_name("openpilot-card")).write_bytes(b"bad")
            with self.assertRaisesRegex(package.PackageError, "compressed size"):
                package.main()

    def test_skipped_release_missing_asset_falls_back_after_a_valid_part(self):
        names = self.runtime_fixture(91)
        # The live installation predates an intermediate release. Both files
        # must be sourced from the newest tag, without fetching the skipped one.
        for name in names[:2]:
            (self.live / name).unlink()
        parts = package.incremental_parts(self.manifest)
        calls = []

        def missing(path, size, url):
            calls.append(url.split("/")[-1])
            if len(calls) == 2:
                path.write_bytes(b"partial")
                raise subprocess.CalledProcessError(22, ["curl", url], output=b"404")
            if len(calls) == 3:
                self.assertFalse((path.parent / "bin").exists())
                self.assertEqual([p.name for p in path.parent.glob("*.part")], [parts[names[0]]["sha256"] + ".part"])
                progress = json.loads((path.parent / "progress.json").read_bytes())
                self.assertEqual(progress["completed"], parts[names[0]]["size"] + len(b"partial"))
                self.assertEqual(progress["total"], progress["completed"] + size)
            self.fetch(path, size, url)

        with mock.patch.object(installer, "download_release", side_effect=missing):
            self.prepare()
        self.assertEqual(calls, [parts[names[0]]["asset"], parts[names[1]]["asset"], package.ARCHIVE])
        self.check_pending()

    def test_transient_failure_retains_complete_and_partial_xz_for_retry(self):
        names = self.runtime_fixture(91)[:2]
        parts = package.incremental_parts(self.manifest)
        first, second = [parts[name] for name in names]
        for name in names:
            (self.live / name).unlink()
        payload = (self.output / second["asset"]).read_bytes()
        offset = len(payload) // 2
        cache = self.store / "download"
        partial = cache / (second["sha256"] + ".part")

        def disconnect(path, size, url):
            if path == partial:
                path.write_bytes(payload[:offset])
                raise subprocess.CalledProcessError(28, ["curl", url])
            self.fetch(path, size, url)

        with mock.patch.object(installer, "download_release", side_effect=disconnect) as download, \
                self.assertRaises(subprocess.CalledProcessError):
            self.prepare()
        self.assertEqual(download.call_count, 2)
        self.assertFalse((cache / "bin").exists())
        self.assertEqual((cache / (first["sha256"] + ".part")).read_bytes(), (self.output / first["asset"]).read_bytes())
        self.assertEqual(partial.read_bytes(), payload[:offset])
        original = subprocess.run
        requests = []

        def resume(cmd, **kwargs):
            if cmd[0] != "curl":
                return original(cmd, **kwargs)
            requests.append(cmd[-1].rsplit("/", 1)[1])
            self.assertEqual(cmd[cmd.index("-C") + 1], "-")
            self.assertEqual(Path(cmd[cmd.index("--output") + 1]), partial)
            with partial.open("ab") as stream:
                stream.write(payload[offset:])
            return subprocess.CompletedProcess(cmd, 0, stdout=b"206")

        with mock.patch.object(installer.subprocess, "run", side_effect=resume):
            self.prepare()
        self.assertEqual(requests, [second["asset"]])
        self.check_pending()

    def test_unavailable_xz_keeps_partial_when_full_fallback_is_interrupted(self):
        name, _ = self.runtime_fixture()
        (self.live / name).unlink()
        part = package.incremental_parts(self.manifest)[name]
        partial = self.store / "download" / (part["sha256"] + ".part")

        def unavailable(path, size, url):
            if path == partial:
                path.write_bytes(b"partial")
                raise subprocess.CalledProcessError(22, ["curl", url], output=b"503")
            self.assertEqual(url, self.manifest["url"])
            raise subprocess.TimeoutExpired("curl", 680)

        with mock.patch.object(installer, "download_release", side_effect=unavailable), \
                self.assertRaises(subprocess.TimeoutExpired):
            self.prepare()
        self.assertEqual(partial.read_bytes(), b"partial")
        self.assertFalse((self.store / "pending").exists())

    def test_threshold_missing_decoder_and_invalid_index_use_full_archive(self):
        name, _ = self.runtime_fixture()
        (self.live / name).unlink()
        for case in ("equal", "larger", "missing", "decoder", "format", "traversal", "raw"):
            with self.subTest(case=case):
                manifest = json.loads(self.data)
                index = manifest["incremental"]
                part = index["parts"][name]
                if case in ("equal", "larger"):
                    part["size"] = manifest["archive"]["size"] + int(case == "larger")
                elif case == "missing":
                    del index["parts"][name]
                elif case == "traversal":
                    part["asset"] = "../outside"
                elif case == "raw":
                    part["raw_sha256"] = "0" * 64
                elif case == "format":
                    index["format"] = "unavailable"
                data = json.dumps(manifest).encode()
                with mock.patch.object(package, "lzma", None if case == "decoder" else lzma), \
                        mock.patch.object(installer, "download_release", side_effect=self.fetch) as download:
                    self.prepare(data)
                self.assertEqual([c.args[2] for c in download.call_args_list], [manifest["url"]])
                self.check_pending(data)
        manifest["binaries"]["../outside"] = manifest["binaries"].pop(name)
        with mock.patch.object(installer, "download_release") as download, self.assertRaises(package.PackageError):
            self.prepare(json.dumps(manifest).encode())
        download.assert_not_called()

    def test_corrupt_compressed_raw_and_invalid_streams_cannot_reach_pending(self):
        name, _ = self.runtime_fixture()
        (self.live / name).unlink()
        raw = (self.build / name).read_bytes()
        original = (self.output / package.part_name(name)).read_bytes()
        for case, payload in [
            ("sha", b"!" + original[1:]), ("short", original[:-1]),
            ("xz", b"not an XZ stream"), ("truncated", original[:-1]),
            ("trailing", original + b"!"), ("raw", lzma.compress(b"!" + raw[1:])),
            ("long", lzma.compress(raw + b"!")), ("small", lzma.compress(raw[:-1])),
        ]:
            with self.subTest(case=case):
                manifest = json.loads(self.data)
                part = manifest["incremental"]["parts"][name]
                if case not in ("sha", "short"):
                    part.update(size=len(payload), sha256=package.digest(payload))
                data = json.dumps(manifest).encode()

                def corrupt(path, size, url, payload=payload):
                    if url == self.manifest["url"]:
                        return self.fetch(path, size, url)
                    path.write_bytes(payload)

                with mock.patch.object(installer, "download_release", side_effect=corrupt) as download:
                    self.prepare(data)
                self.assertEqual(download.call_count, 2)
                self.assertEqual(download.call_args.args[2], manifest["url"])
                self.check_pending(data)

    def test_refuses_local_links_fifos_and_unsafe_partial_files(self):
        name, _ = self.runtime_fixture()
        local = self.live / name
        outside = self.build / name
        original = outside.read_bytes()
        local.unlink()
        for kind in ("symlink", "fifo"):
            if kind == "symlink":
                local.symlink_to(outside)
            else:
                os.mkfifo(local)
            with mock.patch.object(installer, "download_release", side_effect=self.fetch) as download:
                self.prepare()
            self.assertEqual([c.args[2] for c in download.call_args_list], [self.manifest["url"]])
            self.check_pending()
            local.unlink()
        download = self.download_fixture(b"").parent
        part = package.incremental_parts(self.manifest)[name]
        partial = download / (part["sha256"] + ".part")
        partial.symlink_to(outside)
        self.assertEqual(installer.partial_size(partial, part["size"]), 0)
        self.assertFalse(partial.is_symlink())
        self.assertEqual(outside.read_bytes(), original)

    def test_083d1dc3f_installer_prepares_the_new_manifest_offline(self):
        base = "083d1dc3f4a7d25ee0e4f81846aeccc682ca0b63"
        tools = self.workspace / "legacy"
        tools.mkdir()
        repo = TOOLS.parents[1]
        if package.git(repo, "cat-file", "-e", base, check=False).returncode:
            self.skipTest("the historic installer is unavailable in this checkout")
        for filename in ("tuna_c4_package.py", "tuna_c4_install.py", "agnos_runtime.py"):
            (tools / filename).write_bytes(package.blob(repo, base, "rust/tools/" + filename))
        self.download_fixture((self.output / package.ARCHIVE).read_bytes())
        subprocess.run([sys.executable, "-I", "-B", str(tools / "tuna_c4_install.py"),
                        "prepare", "--root", str(self.root), "--target", self.release], check=True, timeout=15)
        with mock.patch.object(installer, "download_release", side_effect=AssertionError("unexpected fetch")):
            self.prepare()
        self.check_pending()

    @unittest.skipUnless(shutil.which("openssl") and shutil.which("curl"), "requires openssl and curl")
    def test_interrupted_incremental_part_resumes_with_real_https_206(self):
        name, _ = self.runtime_fixture()
        (self.live / name).unlink()
        part = package.incremental_parts(self.manifest)[name]
        payload = (self.output / part["asset"]).read_bytes()
        offset = len(payload) // 2

        def interrupt(path, size, url):
            self.assertEqual(path.name, part["sha256"] + ".part")
            path.write_bytes(payload[:offset])
            raise KeyboardInterrupt

        with mock.patch.object(installer, "download_release", side_effect=interrupt), self.assertRaises(KeyboardInterrupt):
            self.prepare()
        self.assertFalse((self.store / "pending").exists())
        self.assertFalse((self.store / "download/bin").exists())
        key, cert = self.workspace / "key", self.workspace / "cert"
        subprocess.run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
                        "-subj", "/CN=127.0.0.1", "-addext", "subjectAltName=IP:127.0.0.1",
                        "-keyout", key, "-out", cert], stderr=subprocess.PIPE, check=True)
        requests = []

        class RangeHandler(BaseHTTPRequestHandler):
            def do_GET(self):
                requests.append((self.path, self.headers.get("Range")))
                self.send_response(206)
                self.send_header("Content-Range", f"bytes {offset}-{len(payload) - 1}/{len(payload)}")
                self.send_header("Content-Length", str(len(payload) - offset))
                self.end_headers()
                self.wfile.write(payload[offset:])

        context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        context.load_cert_chain(cert, key)
        download = installer.download_release
        with HTTPServer(("127.0.0.1", 0), RangeHandler) as server:
            server.socket = context.wrap_socket(server.socket, server_side=True)
            worker = threading.Thread(target=server.serve_forever, daemon=True)
            worker.start()
            try:
                def loopback(path, size, url):
                    self.assertTrue(url.endswith("/" + part["asset"]))
                    download(path, size, f"https://127.0.0.1:{server.server_port}/{part['asset']}")

                with mock.patch.dict(os.environ, {"CURL_CA_BUNDLE": str(cert), "NO_PROXY": "127.0.0.1"}), \
                        mock.patch.object(installer, "download_release", side_effect=loopback):
                    self.prepare()
            finally:
                server.shutdown()
                worker.join()
        self.assertEqual(requests, [("/" + part["asset"], f"bytes={offset}-")])
        self.check_pending()

    def fixture_install(self):
        commands = self.workspace / "commands"
        commands.mkdir(exist_ok=True)
        zstd = commands / "zstd"
        zstd.write_text("#!/bin/sh\nexec cat\n")
        zstd.chmod(0o755)
        with mock.patch.dict(os.environ, {"PATH": f"{commands}:{os.environ['PATH']}"}), \
                mock.patch.object(installer.os, "sync"), mock.patch.object(installer, "check_launcher"), \
                mock.patch.object(sys, "argv", ["installer", "install", "--root", str(self.root)]):
            return installer.main()

    def test_zero_binary_changes_still_update_verified_nonbinary_assets(self):
        self.cached_release()
        self.assertEqual(self.fixture_install(), 0)
        model = "rust/bin/driving-models-cheddar/model"
        bundle = self.root / "device-inputs/cheddar.tar.zst.000"
        checksum = package.describe(bundle)["sha256"]
        write_bundle(bundle, {model: b"new model"})
        inputs = (self.root / package.INPUTS).read_text().replace(checksum, package.describe(bundle)["sha256"])
        self.put(package.INPUTS, inputs.encode())
        self.put("device-inputs/usbgpu-models/model/manifest.json", b'{"new":true}')
        self.next_release()
        with mock.patch.object(installer, "download_release", side_effect=AssertionError("unexpected download")):
            self.assertEqual(self.fixture_install(), 0)
        self.assertEqual((self.root / model).read_bytes(), b"new model")
        self.assertEqual((self.live / "usbgpu-assets/models/model/manifest.json").read_bytes(), b'{"new":true}')
        self.assertEqual(installer.built_commit(self.root), self.release)

    def test_no_python_lzma_at_import_uses_full_archive_and_only_a_verified_codec(self):
        self.cached_release()
        self.assertEqual(self.fixture_install(), 0)
        self.put("source-version", b"another source")
        self.next_release()
        self.download_fixture((self.output / package.ARCHIVE).read_bytes())
        script = """
import sys
sys.modules['lzma'] = None
sys.path.insert(0, sys.argv.pop(1))
import tuna_c4_install
sys.exit(tuna_c4_install.main())
"""
        subprocess.run([sys.executable, "-IB", "-c", script, str(TOOLS), "prepare", "--root", str(self.root)],
                       check=True, timeout=15)
        with mock.patch.dict(sys.modules, {"lzma": None}):
            self.assertEqual(self.fixture_install(), 0)
            self.assertTrue(installer.codec_ok(self.live))
            with self.assertRaisesRegex(ValueError, "XZ decoder required"):
                installer.install_codec(self.workspace / "empty", (self.root / installer.CODEC).read_bytes())

    def test_corrupt_incremental_and_full_or_interrupted_activation_restore_source_and_all_91(self):
        names = self.runtime_fixture(91)
        old = self.release
        original = self.manifest["binaries"]
        # Install a complete baseline, including the real transaction markers.
        with mock.patch.object(installer, "download_release", side_effect=AssertionError("unexpected fetch")):
            self.assertEqual(self.fixture_install(), 0)
        self.put("source-version", b"updated")
        (self.build / names[0]).write_bytes(minimal_elf(b"replacement"))
        self.next_release()
        target = self.release
        self.git("branch", "target", target)

        def check_restored():
            self.assertEqual(self.head(), old)
            self.assertEqual(installer.built_commit(self.root), old)
            self.assertEqual(installer.read_receipt(self.live)["commit"], old)
            self.assertFalse(self.transaction.exists())
            self.assertEqual({name: package.describe(self.live / name) for name in names}, original)

        def broken(path, size, url):
            path.write_bytes(b"!" * size)

        with mock.patch.object(installer, "download_release", side_effect=broken) as download:
            self.assertEqual(self.fixture_install(), 20)
        self.assertEqual(download.call_count, 2)
        self.assertEqual(download.call_args.args[2], self.manifest["url"])
        self.assertFalse((self.store / "pending").exists())
        check_restored()
        self.git("merge", "--ff-only", "target")
        move = installer.sync_move

        def interrupt(src, dst):
            move(src, dst)
            if dst == self.live and src == self.transaction / "new" / installer.BIN:
                raise OSError("interrupted after switching all binaries")

        with mock.patch.object(installer, "download_release", side_effect=self.fetch) as download, \
                mock.patch.object(installer, "sync_move", side_effect=interrupt):
            self.assertEqual(self.fixture_install(), 20)
        self.assertEqual([c.args[2].rsplit("/", 1)[1] for c in download.call_args_list], [package.part_name(names[0])])
        check_restored()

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
        config = checkout / ".git/config"
        before = config.read_bytes()
        with mock.patch.object(package, "hotspot_available", return_value=True) as available:
            self.assertEqual(package.check_manifest(checkout, self.release, self.data, fetch_source=True), self.manifest)
        available.assert_called_once()
        self.assertEqual(config.read_bytes(), before)
        self.assertEqual(package.git(checkout, "rev-parse", "HEAD").stdout.strip().decode(), self.release)
        self.assertEqual(package.git(checkout, "rev-parse", "--abbrev-ref", "@{upstream}").stdout.strip(), b"tuna/TUNA-RUST")

    def test_release_download_waits_for_early_network(self):
        archive = self.workspace / "sample"
        codes = iter([6, 7, 18, 28, 0])

        def attempt(cmd, timeout, stdout):
            self.assertEqual(stdout, subprocess.PIPE)
            self.assertEqual(cmd[cmd.index("--write-out") + 1], "%{http_code}")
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
        self.assertEqual(self.fixture_install(), 0)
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

    def test_upgrade_accepts_only_runtime_links_resolving_inside_rust(self):
        self.cached_release()
        generation = self.root / "rust/.runtime-packages/legacy/rust/bin"
        generation.mkdir(parents=True)
        (generation / "openpilot-launch").write_bytes(b"previous launcher")
        (generation / "preserved").write_bytes(b"legacy asset")
        active = self.root / "rust/.runtime-active"
        active.symlink_to(self.workspace)
        self.live.symlink_to(".runtime-active/rust/bin")
        (self.workspace / "rust/bin").mkdir(parents=True)
        with self.assertRaisesRegex(package.PackageError, "outside rust"):
            self.fixture_install()
        self.assertTrue(self.live.is_symlink())
        active.unlink()
        active.symlink_to(".runtime-packages/legacy")
        with mock.patch.object(installer, "download_release", side_effect=AssertionError("unexpected fetch")):
            self.assertEqual(self.fixture_install(), 0)
        self.assertFalse(self.live.is_symlink())
        self.assertEqual((self.live / "preserved").read_bytes(), b"legacy asset")
        self.assertEqual((generation / "openpilot-launch").read_bytes(), b"previous launcher")
        self.assertEqual((self.live / "openpilot-launch").read_bytes(), (self.build / "openpilot-launch").read_bytes())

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
