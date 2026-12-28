"""Prepare and activate the precompiled comma 4 runtime on AGNOS."""

import argparse
import fcntl
import json
import os
from pathlib import Path, PurePosixPath
import re
import shutil
import stat
import subprocess
import sys
import tarfile
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
from agnos_runtime import CODEC, codec_ok, install_codec
from tuna_c4_package import (
    AGNOS_VERSION, ARCHIVE, HELPER, HOTSPOT_PROXY, INPUTS, MANIFEST, SHA, BUFFER, PackageError,
    blob, check_elf, check_manifest, copy_hash, describe, digest, git,
    hotspot_available, incremental_parts, unpack_package, unpack_part, UI_ARCHIVE, UI_PROGRAMS, unpack_ui,
)

BIN = "rust/bin"
STAMP = "rust/.device-built"
RECEIPT = ".tuna-c4-installed.json"
RECOG = "openpilot/selfdrive/carrot/xiaoge/assets/recog"
EXTERNAL = (
    "openpilot/selfdrive/carrot/web/assets",
    "openpilot/selfdrive/carrot/xiaoge/assets",
    "panda/board/obj",
)
INTERNAL = ("cheddar", "popv2", "nd", "dtr6", "scarab")


def sync_dir(path):
    fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def write_file(path, data, mode=0o644):
    temporary = path.with_name(path.name + ".new")
    with temporary.open("xb") as stream:
        stream.write(data)
        stream.flush()
        os.fchmod(stream.fileno(), mode)
        os.fsync(stream.fileno())
    temporary.replace(path)
    sync_dir(path.parent)


def write_json(path, record):
    write_file(path, json.dumps(record, sort_keys=True).encode() + b"\n")


def remove(path):
    if path.is_symlink() or path.is_file():
        path.unlink()
    elif path.is_dir():
        shutil.rmtree(path)


def exists(path):
    return path.exists() or path.is_symlink()


def checked_path(root, key):
    path = Path(key)
    if path.is_absolute() or not path.parts or ".." in path.parts or "\\" in key:
        raise PackageError(f"unsafe install path: {key!r}")
    parent = root
    for component in path.parts[:-1]:
        parent /= component
        if parent.is_symlink() or (parent.exists() and not parent.is_dir()):
            raise PackageError(f"unsafe install parent: {parent}")
    return root / path


def sync_move(src, dst):
    src.replace(dst)
    sync_dir(dst.parent)
    if src.parent != dst.parent:
        sync_dir(src.parent)


def valid_external(key):
    return any(key.startswith(prefix + "/") for prefix in EXTERNAL)


def recover(root, transaction):
    journal = transaction / "journal.json"
    if not journal.is_file():
        remove(transaction)
        return
    record = json.loads(journal.read_bytes())
    if not record["activated"]:
        for item in reversed(record["items"]):
            key = item["path"]
            if key not in (BIN, STAMP) and not valid_external(key):
                raise PackageError(f"invalid recovery path: {key}")
            target = checked_path(root, key)
            previous = checked_path(transaction / "backup", key)
            staged = checked_path(transaction / "new", key)
            if exists(previous):
                remove(target)
                sync_move(previous, target)
            elif not item["existed"] and not exists(staged):
                remove(target)
                sync_dir(target.parent)
    remove(transaction)
    sync_dir(transaction.parent)


def activate(root, transaction, keys):
    items = []
    for key in keys:
        target = checked_path(root, key)
        target.parent.mkdir(parents=True, exist_ok=True)
        previous = checked_path(transaction / "backup", key)
        previous.parent.mkdir(parents=True, exist_ok=True)
        items.append({"path": key, "existed": exists(target)})
    # Make the staged data and each parent directory durable before changing live paths.
    os.sync()
    journal = transaction / "journal.json"
    write_json(journal, {"activated": False, "items": items})
    for item in items:
        key = item["path"]
        target = checked_path(root, key)
        previous = checked_path(transaction / "backup", key)
        staged = checked_path(transaction / "new", key)
        if item["existed"]:
            sync_move(target, previous)
        sync_move(staged, target)
    write_json(journal, {"activated": True, "items": items})


def read_receipt(directory):
    try:
        record = json.loads((directory / RECEIPT).read_bytes())
        return record if isinstance(record, dict) else {}
    except (FileNotFoundError, ValueError, NotADirectoryError):
        return {}


def same_generation(directory, wanted, verify_hashes=False):
    if directory.is_symlink() or (directory / RECEIPT).is_symlink() or read_receipt(directory) != wanted:
        return False
    for name, entry in wanted["binaries"].items():
        path = directory / name
        try:
            info = path.lstat()
        except FileNotFoundError:
            return False
        if not stat.S_ISREG(info.st_mode) or info.st_size != entry["size"] or not info.st_mode & 0o111:
            return False
        if verify_hashes and describe(path) != entry:
            return False
    return True


def advance_clock(root, commit):
    floor = int(git(root, "show", "-s", "--format=%ct", commit).stdout)
    if time.time() < floor:  # noqa: TID251 - compare the wall clock with Git's Unix timestamp
        subprocess.run(["sudo", "-n", "date", "-u", "-s", f"@{floor + 1}"], check=True)


def install_record(commit, data, manifest):
    return {
        "commit": commit, "source_commit": manifest["source_commit"],
        "manifest_sha256": digest(data), "binaries": manifest["binaries"],
    }


def partial_size(archive, size):
    try:
        info = archive.lstat()
    except FileNotFoundError:
        return 0
    # Never let curl follow a link or append to an oversized/invalid file.
    if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1 or info.st_size > size:
        archive.unlink()
        return 0
    return info.st_size


def download_release(archive, size, url):
    # At boot Wi-Fi/DNS may still be coming up. Retry in Python so each new
    # curl resumes from the bytes actually on disk, even after a short read.
    deadline = time.monotonic() + 55
    retries = 12
    restarted = False
    retry_direct = False
    while True:
        existing = partial_size(archive, size)
        if existing == size:
            return  # unpack_package still checks the full digest.
        proxy = not retry_direct and hotspot_available()
        route = ["--proxy", HOTSPOT_PROXY, "--noproxy", ""] if proxy else ["--noproxy", "*"]
        cmd = [
            "curl", "-q", *route, "--fail", "--silent", "--show-error", "--location",
            "--proto", "=https", "--proto-redir", "=https",
            "--speed-time", "60", "--speed-limit", "10240",
            "--connect-timeout", "20", "--max-time", "600",
            "--max-filesize", str(size),
        ]
        if existing:
            cmd.extend(["-C", "-"])
        # --fail reports 22 for both a missing asset and a temporary HTTP error.
        cmd.extend(["--write-out", "%{http_code}", "--output", str(archive), url])
        result = subprocess.run(cmd, stdout=subprocess.PIPE, timeout=680)
        code = result.returncode
        if code == 0:
            return
        # Resume a broken proxy transfer directly, even if a long transfer
        # used up the initial Wi-Fi startup window. Still bound the retries.
        retry_direct = proxy and code in (5, 7, 97)
        if proxy and code in (18, 28, 52, 55, 56):
            # A short read or a slow origin need not mean the proxy stopped.
            retry_direct = not hotspot_available()
        if retry_direct and retries:
            retries -= 1
            continue
        if existing and code in (33, 36) and not restarted:
            archive.unlink(missing_ok=True)
            restarted = True
            continue
        if code not in (5, 6, 7, 16, 18, 28, 35, 52, 55, 56, 92, 97) or not retries or time.monotonic() + 4 > deadline:
            raise subprocess.CalledProcessError(code, cmd, output=result.stdout)
        retries -= 1
        time.sleep(4)


def check_os_transition(manifest, system=Path("/")):
    # A legacy checkout would start the 19.8 flasher on next boot.
    if (system / "AGNOS").is_file() and (system / "VERSION").read_text().strip() == AGNOS_VERSION:
        if manifest.get("agnos_version") != AGNOS_VERSION:
            raise PackageError("legacy runtime requires a separate AGNOS rollback")


def reuse_binary(directory_fd, stage, name, expected):
    # Copy through one no-follow descriptor so a changed live inode cannot
    # modify pending, or vice versa. Never chmod or write a live executable.
    try:
        fd = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=directory_fd)
    except FileNotFoundError:
        return False
    path = stage / name
    with os.fdopen(fd, "rb") as src:
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode):
            raise PackageError(f"{name}: unsafe local binary")
        if info.st_size != expected["size"]:
            return False
        with path.open("xb") as dst:
            matches = copy_hash(src, dst, expected["size"]) == expected
            if matches:
                dst.flush()
                os.fsync(dst.fileno())
    if not matches:
        path.unlink()
        return False
    check_elf(path)
    path.chmod(0o755)
    return True


def report_transfer(download, commit, completed, total, path, size):
    # The web server samples the active file between parts. Progress is
    # informational only and must never decide whether a package is valid.
    try:
        progress = download / "progress.json"
        progress.with_name("progress.json.new").unlink(missing_ok=True)
        write_json(progress, {
            "target": commit, "completed": completed, "total": total,
            "file": path.name, "size": size,
        })
    except OSError as error:
        print(f"TUNA C4: could not report progress: {error}", file=sys.stderr)


def prepare_incremental(root, download, stage, commit, manifest, full_remaining):
    live = checked_path(root, BIN)
    if ("incremental" not in manifest or not full_remaining
            or live.is_symlink() or not live.is_dir()):
        return False, 0
    completed = 0
    active = None
    try:
        parts = incremental_parts(manifest)
        stage.mkdir()
        directory = os.open(live, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
        try:
            if parts.keys().isdisjoint(os.listdir(directory)):
                return False, 0  # Empty runtime directory on a fresh installation.
            changed = [name for name, raw in manifest["binaries"].items()
                       if not reuse_binary(directory, stage, name, raw)]
        finally:
            os.close(directory)
        total = sum(parts[name]["size"] for name in changed)
        if total >= manifest["archive"]["size"]:
            return False, 0
        remaining = total - sum(partial_size(download / (parts[name]["sha256"] + ".part"), parts[name]["size"])
                                for name in changed)
        if remaining >= full_remaining:
            return False, 0
        needed = remaining + sum(manifest["binaries"][name]["size"] for name in changed)
        if shutil.disk_usage(download).free < needed:
            raise PackageError(f"insufficient space for incremental staging ({needed} bytes)")
        print(f"TUNA C4: {len(changed)}/{len(parts)} binaries, {total} compressed bytes", flush=True)
        for name in changed:
            part = parts[name]
            active = download / (part["sha256"] + ".part")
            url = manifest["url"].rsplit("/", 1)[0] + "/" + part["asset"]
            report_transfer(download, commit, completed, total, active, part["size"])
            download_release(active, part["size"], url)
            unpack_part(active, part, manifest["binaries"][name], stage / name)
            completed += part["size"]
            active = None
        return True, completed
    except (OSError, ValueError, TypeError, KeyError, EOFError, subprocess.SubprocessError) as error:
        if active is not None:
            # Keep verified parts and any short read across a network outage.
            # curl 22 is an HTTP error, 63 exceeds the declared asset size.
            code = error.returncode if isinstance(error, subprocess.CalledProcessError) else None
            if isinstance(error, (OSError, subprocess.SubprocessError)) and code not in (22, 63):
                raise
            try:
                info = active.lstat()
                if stat.S_ISREG(info.st_mode):
                    completed += min(info.st_size, part["size"])
            except OSError:
                pass
            if isinstance(error, PackageError) or code == 63 or (code == 22 and error.output == b"404"):
                remove(active)
        print(f"TUNA C4: incremental preparation failed, using full archive: {error}", flush=True)
        return False, completed


def prepare_ui(store, manifest):
    # The previous installed helper already prepared the core. Fetch only
    # this companion on the first boot, or prefetch both on subsequent pulls.
    ui = manifest.get("ui")
    if ui is None:
        return
    archive = store / UI_ARCHIVE
    expected = ui["archive"]
    marker = store / "ui.sha256"
    target = (expected["sha256"] + "\n").encode()
    if marker.is_symlink() or not marker.is_file() or marker.read_bytes() != target:
        remove(archive)
        write_file(marker, target)
    size = expected["size"]
    existing = partial_size(archive, size)
    if shutil.disk_usage(store).free < size - existing + sum(row["size"] for row in ui["files"].values()):
        raise PackageError("insufficient space for the C4 UI")
    if existing < size:
        url = manifest["url"].rsplit("/", 1)[0] + "/" + UI_ARCHIVE
        print(f"TUNA C4: preparing the onroad and web package ({size} bytes)", flush=True)
        download_release(archive, size, url)
    if describe(archive) != expected:
        remove(archive)
        raise PackageError("C4 UI archive size or SHA-256 mismatch")


def ui_installed(live, ui):
    if ui is None:
        return True
    for name, entry in ui["files"].items():
        try:
            info = checked_path(live, name).lstat()
        except (FileNotFoundError, NotADirectoryError):
            return False
        if not stat.S_ISREG(info.st_mode) or info.st_size != entry["size"]:
            return False
        if name in UI_PROGRAMS and not info.st_mode & 0o111:
            return False
    return True


def prepare(root, store, commit, data):
    advance_clock(root, commit)
    manifest = check_manifest(root, commit, data, fetch_source=True)
    check_os_transition(manifest)
    prepare_ui(store, manifest)
    pending = store / "pending"
    wanted = install_record(commit, data, manifest)
    download = store / "download"
    if same_generation(pending, wanted, verify_hashes=True):
        remove(download)
        return pending, wanted
    remove(pending)
    marker = download / "target.sha256"
    target = (manifest["archive"]["sha256"] + "\n").encode()
    if (download.is_symlink() or not download.is_dir() or marker.is_symlink()
            or not marker.is_file() or marker.read_bytes() != target):
        remove(download)
        download.mkdir()
        write_file(marker, target)
    stage = download / "bin"
    remove(stage)
    archive = download / ARCHIVE
    size = manifest["archive"]["size"]
    existing = partial_size(archive, size)
    raw_size = sum(entry["size"] for entry in manifest["binaries"].values())
    if shutil.disk_usage(store).free < raw_size:
        raise PackageError(f"insufficient space for the executables ({raw_size} bytes)")
    try:
        incremental, transferred = prepare_incremental(root, download, stage, commit, manifest, size - existing)
        if not incremental:
            remove(stage)
            # Retain usable parts until the fallback itself has succeeded.
            needed = size - existing + raw_size
            if shutil.disk_usage(store).free < needed:
                raise PackageError(f"insufficient space for the runtime archive and executables ({needed} bytes)")
            print(f"TUNA C4: downloading the release for {commit[:12]}", flush=True)
            report_transfer(download, commit, transferred, transferred + size, archive, size)
            download_release(archive, size, manifest["url"])
            print("TUNA C4: verifying the ARM64 package", flush=True)
            stage.mkdir()
            try:
                unpack_package(archive, manifest, stage)
            except (PackageError, tarfile.TarError, EOFError):
                # Discard corrupt content, but keep the archive on local I/O errors.
                remove(download)
                raise
        write_json(stage / RECEIPT, wanted)
        sync_move(stage, pending)
    finally:
        remove(stage)
    remove(download)
    return pending, wanted


def unpack_assets(root, inputs, name, destination):
    entries = []
    for line in inputs.splitlines(keepends=True):
        match = re.fullmatch(rb"([0-9a-f]{64})  (" + name.encode() + rb"\.tar\.zst\.[0-9]{3})\n?", line)
        if match:
            entries.append((match[1].decode(), match[2].decode(), line))
    if not entries:
        if name == "assets":
            raise PackageError("the source commit has no runtime asset bundle")
        return None
    names = [item[1] for item in entries]
    if names != [f"{name}.tar.zst.{i:03}" for i in range(len(names))]:
        raise PackageError(f"non-contiguous or unordered {name} asset parts")
    stamp = digest(b"".join(item[2] for item in entries))
    installed = destination / BIN
    if name in INTERNAL:
        prefix = f"{BIN}/driving-models-{name}"
        expected = (destination / prefix,)
    elif name == "recog":
        prefix = RECOG
        expected = tuple(root / prefix / model for model in ("carrot_lane_v2.onnx", "carrot_obst_v3.onnx"))
    else:
        prefix = BIN
        expected = tuple(installed / entry for entry in ("lib", "driving-models", "driver-models", "radarcan-dbc"))
    marker = installed / f".{name}"
    if not marker.is_symlink() and marker.is_file() and marker.read_text().strip() == stamp and all(path.exists() for path in expected):
        return None
    files = []
    for sha, filename, _ in entries:
        path = root / "device-inputs" / filename
        if describe(path)["sha256"] != sha:
            raise PackageError(f"asset part failed SHA-256 verification: {filename}")
        files.append(str(path))
    print(f"TUNA C4: preparing {name}", flush=True)
    payload = destination.parent / f"assets-{name}"
    payload.mkdir()
    with subprocess.Popen(["cat", "--", *files], stdout=subprocess.PIPE) as source:
        decoder = (["zstd", "-dc"] if shutil.which("zstd") else
                   [sys.executable, "-I", "-B", str(Path(__file__).with_name("agnos_runtime.py")), "unzstd"])
        with subprocess.Popen(decoder, stdin=source.stdout, stdout=subprocess.PIPE) as decoded:
            source.stdout.close()
            with tarfile.open(fileobj=decoded.stdout, mode="r|") as tar:
                extract_assets(tar, payload, prefix, name == "assets")
            # Read through the zstd checksum even when tar finishes before the stream.
            while decoded.stdout.read(BUFFER):
                pass
            if decoded.wait() or source.wait():
                raise PackageError(f"could not decode {name} assets")
    if name == "assets":
        libraries = payload / BIN / "lib"
        for path in libraries.iterdir():
            if path.is_symlink():
                target = libraries / os.readlink(path)
                if target.is_symlink() or not target.is_file():
                    raise PackageError(f"invalid runtime library alias: {path.name}")
    return payload, marker, stamp


def extract_assets(tar, destination, prefix, base):
    for member in tar:
        key = member.name.removeprefix("./").rstrip("/")
        if member.isdir() and (key == "." or prefix.startswith(key + "/") or base and any(
            external == key or external.startswith(key + "/") for external in EXTERNAL
        )):
            continue
        allowed = key == prefix or key.startswith(prefix + "/") or base and valid_external(key)
        if not allowed or PurePosixPath(key).as_posix() != key:
            raise PackageError(f"unexpected asset path: {member.name}")
        path = checked_path(destination, key)
        if member.isdir():
            path.mkdir(parents=True, exist_ok=True)
            continue
        path.parent.mkdir(parents=True, exist_ok=True)
        if member.isreg():
            with tar.extractfile(member) as src, path.open("xb") as dst:
                shutil.copyfileobj(src, dst, BUFFER)
                os.fchmod(dst.fileno(), 0o755 if member.mode & 0o111 else 0o644)
        elif (
            base and member.issym() and path.parent == destination / BIN / "lib"
            and re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9_.+-]*", member.linkname)
        ):
            path.symlink_to(member.linkname)
        else:
            raise PackageError(f"unsupported asset archive member: {member.name}")


def overlay(src, dst):
    if src.is_symlink() or not src.is_dir():
        src.replace(dst)
        return
    if dst.is_symlink() or (dst.exists() and not dst.is_dir()):
        raise PackageError(f"unsafe asset directory: {dst}")
    dst.mkdir(parents=True, exist_ok=True)
    for entry in src.iterdir():
        overlay(entry, dst / entry.name)


def check_launcher(directory):
    # Start the loader with the candidate libraries before changing the live runtime.
    env = {**os.environ, "LD_LIBRARY_PATH": str(directory / "lib")}
    subprocess.run([str(directory / "openpilot-launch"), "--help"], env=env, check=True, timeout=20)


def needs_asset(root, commit, stage_root, key):
    """Never downgrade tracked firmware. Only materialize exact Git LFS content."""
    target = checked_path(root, key)
    entry = git(root, "ls-tree", "-z", commit, "--", key).stdout
    if not entry:
        if key.startswith("panda/") and exists(target):
            return False
        return True
    oid = entry.split(b"\t", 1)[0].split()[2]
    source = blob(root, commit, key)
    if not source.startswith(b"version https://git-lfs.github.com/spec/v1\n"):
        # The assets archive includes older signed panda binaries. The
        # checkout is authoritative, even when the archive has a newer stamp.
        return False
    staged = checked_path(stage_root, key)
    incoming = describe(staged)
    expected = f'oid sha256:{incoming["sha256"]}\nsize {incoming["size"]}\n'.encode()
    if source.split(b"\n", 1)[1] != expected:
        raise PackageError(f"asset does not match the source LFS pointer: {key}")
    if exists(target):
        if describe(target) == incoming:
            return False
        if target.stat().st_size != len(source) or target.read_bytes() != source:
            raise PackageError(f"refusing to replace a locally changed asset: {key}")
    # git-lfs clean stats its path. A pointer in the old checkout is tiny
    # and can make it stop at the first 1024 bytes of an incoming model.
    if git(root, f"--work-tree={stage_root}", "hash-object", f"--path={key}", str(staged)).stdout.strip() != oid:
        raise PackageError(f"Git LFS clean filter unavailable for {key}")
    # Git can keep the tiny pointer's cached stat even after --refresh, so
    # status reports a phantom modification despite a clean content diff.
    # Invalidate just that stat by reusing the identical staged mode and oid.
    # Never stage a working file, touch user edits, or hide future changes.
    expected_entry = b"H 100644 " + oid + b" 0\t" + key.encode() + b"\0"
    if git(root, "ls-files", "-v", "--stage", "-z", "--", key).stdout != expected_entry:
        raise PackageError(f"unexpected index entry for LFS asset: {key}")
    git(root, "update-index", "--cacheinfo", f"100644,{oid.decode()},{key}")
    return True


def built_commit(root):
    try:
        return (root / STAMP).read_text().strip()
    except FileNotFoundError:
        return None


def install(root, store, transaction, commit, data):
    live = root / BIN
    release = json.loads(data)
    ui = release.get("ui")
    wanted = install_record(commit, data, release)
    if (
        built_commit(root) == commit and same_generation(live, wanted) and ui_installed(live, ui) and codec_ok(live)
        and os.access(live / "openpilot-runtime-install", os.X_OK)
    ):
        return
    pending, wanted = prepare(root, store, commit, data)
    new = transaction / "new"
    staged = new / BIN
    staged.parent.mkdir(parents=True)
    if live.is_symlink() or live.is_dir():
        # Older activations link bin through .runtime-active/rust/bin.
        resolved = live.resolve()
        if not resolved.is_relative_to(root / "rust"):
            raise PackageError("the existing runtime points outside rust/")
        if not resolved.is_dir() or staged.is_relative_to(resolved):
            raise PackageError("invalid existing runtime directory")
        shutil.copytree(resolved, staged, symlinks=True, copy_function=os.link)
    else:
        staged.mkdir()
    inputs = blob(root, commit, INPUTS)
    external = []
    for name in ("assets", *INTERNAL, "recog"):
        prepared = unpack_assets(root, inputs, name, new)
        if prepared is None:
            continue
        payload, marker, stamp = prepared
        if name in INTERNAL:
            remove(staged / f"driving-models-{name}")
        overlay(payload, new)
        write_file(marker, (stamp + "\n").encode())
    # Only the external files supplied by the bundle are replaced. Keep nearby source files.
    for prefix in EXTERNAL:
        subtree = new / prefix
        if subtree.is_dir():
            external.extend(
                str(path.relative_to(new)) for path in subtree.rglob("*")
                if path.is_file() and not path.is_relative_to(new / RECOG)
                and needs_asset(root, commit, new, str(path.relative_to(new)))
            )
    if (new / RECOG).is_dir():
        external.append(RECOG)
    descriptors = checked_path(staged, "usbgpu-assets/models")
    descriptors.mkdir(parents=True, exist_ok=True)
    if descriptors.is_symlink():
        raise PackageError("eGPU descriptor directory must not be a symlink")
    descriptors_data = git(root, "ls-tree", "-r", "-z", "--name-only", commit, "device-inputs/usbgpu-models").stdout
    for raw in descriptors_data.split(b"\0"):
        if raw:
            key = raw.decode()
            path = checked_path(descriptors, key.removeprefix("device-inputs/usbgpu-models/"))
            path.parent.mkdir(parents=True, exist_ok=True)
            write_file(path, blob(root, commit, key))
    dbc = checked_path(staged, "radarcan-dbc")
    if not dbc.is_dir() or dbc.is_symlink():
        raise PackageError("the runtime DBC directory is missing or unsafe")
    for raw in git(root, "ls-tree", "-z", "--name-only", f"{commit}:opendbc_repo/opendbc/dbc").stdout.split(b"\0"):
        if raw.endswith(b".dbc"):
            name = raw.decode()
            write_file(checked_path(dbc, name), blob(root, commit, f"opendbc_repo/opendbc/dbc/{name}"))
    for name in wanted["binaries"]:
        destination = staged / name
        if destination.is_symlink() or destination.is_file():
            destination.unlink()
        os.link(pending / name, destination)
    if ui:
        if digest((root / "openpilot/selfdrive/carrot_settings.json").read_bytes()) != ui["catalog_sha256"]:
            raise PackageError("checked out settings differ from the C4 UI")
        bundle = transaction / "ui"
        unpack_ui(store / UI_ARCHIVE, ui, bundle)
        for name in (*UI_PROGRAMS, "static"):
            remove(staged / name)
            (bundle / name).replace(staged / name)
    write_file(staged / "openpilot-runtime-install", blob(root, commit, HELPER), 0o755)
    # Keep the installed helper usable when another branch is checked out.
    tools = staged / ".tuna-tools"
    remove(tools)
    tools.mkdir()
    for name in ("tuna_c4_package.py", "tuna_c4_install.py", "agnos_runtime.py"):
        write_file(tools / name, blob(root, commit, f"rust/tools/{name}"))
    write_json(staged / RECEIPT, wanted)
    if not same_generation(staged, wanted) or not ui_installed(staged, ui):
        raise PackageError("staged runtime does not match its release manifest")
    install_codec(staged, blob(root, commit, CODEC))
    check_launcher(staged)
    # The native launcher reads this marker to identify the active runtime.
    write_file(new / STAMP, (commit + "\n").encode())
    if git(root, "rev-parse", "HEAD").stdout.strip() != commit.encode():
        raise PackageError("the checkout changed while preparing the runtime")
    activate(root, transaction, [*sorted(external), BIN, STAMP])
    recover(root, transaction)
    remove(pending)
    remove(store / UI_ARCHIVE)
    remove(store / "ui.sha256")
    git(root, "update-index", "-q", "--refresh", check=False)
    print(f"TUNA C4: installed the verified runtime for {commit[:12]}", flush=True)


def restore_source(root, failed):
    live = root / BIN
    installed = read_receipt(live).get("commit") or built_commit(root)
    if (
        not isinstance(installed, str) or not SHA.fullmatch(installed)
        or installed == failed or not os.access(live / "openpilot-launch", os.X_OK)
    ):
        return False
    if git(root, "rev-parse", "HEAD").stdout.strip() != failed.encode():
        return False
    if git(root, "symbolic-ref", "--quiet", "HEAD", check=False).returncode:
        return False
    if git(root, "merge-base", "--is-ancestor", installed, failed, check=False).returncode:
        return False
    # --keep refuses overlapping local changes and preserves the current branch and upstream.
    git(root, "reset", "--keep", installed)
    print(f"TUNA C4: restored the checkout for the installed runtime {installed[:12]}", flush=True)
    return True


ERRORS = (OSError, ValueError, TypeError, KeyError, IndexError, EOFError, tarfile.TarError, subprocess.SubprocessError)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=("prepare", "install"))
    parser.add_argument("--root", type=Path, required=True)
    parser.add_argument("--target", default="HEAD")
    args = parser.parse_args()
    root = args.root.resolve(strict=True)
    store = checked_path(root, "rust/.runtime-packages/tuna-c4")
    if store.is_symlink():
        raise PackageError("runtime package store must not be a symlink")
    store.mkdir(parents=True, exist_ok=True)
    transaction = store / "transaction"
    with (store / "lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        recover(root, transaction)
        commit = git(root, "rev-parse", "--verify", "--end-of-options", f"{args.target}^{{commit}}").stdout.decode().strip()
        if args.command == "prepare":
            prepare(root, store, commit, blob(root, commit, MANIFEST))
            return 0
        try:
            install(root, store, transaction, commit, blob(root, commit, MANIFEST))
        except ERRORS as error:
            print(f"TUNA C4 installation failed: {error}", file=sys.stderr)
            recover(root, transaction)
            if restore_source(root, commit):
                return 20
            raise
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except ERRORS as error:
        print(f"TUNA C4 runtime: {error}", file=sys.stderr)
        sys.exit(1)
