"""Build or verify the release archive from PC-built AGNOS executables."""

import argparse
import gzip
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import socket
import stat
import struct
import subprocess
import sys
import tarfile
import tempfile
import time
import uuid

try:
    import lzma
except ImportError:  # The legacy gzip archive can still be installed.
    lzma = None


MANIFEST = "rust/tuna-c4-manifest.json"
ARCHIVE = "tuna-c4.tar.gz"
TARGET = "aarch64-unknown-linux-gnu"
DEVICE = "comma4-agnos"
AGNOS_VERSION = "20.8-carrot-bt1"
SOURCE_REPOSITORY = "https://github.com/TUNAISGOD/openpilot.git"
HOTSPOT_PROFILE = Path("/data/tailscale/iphone-hotspot/profile")
HOTSPOT_ADDRESS = ("172.20.10.1", 9876)
HOTSPOT_PROXY = f"socks5h://{HOTSPOT_ADDRESS[0]}:{HOTSPOT_ADDRESS[1]}"
BUILD_ARGS = "rust/ci/runtime/build-args.json"
INPUTS = "device-inputs/MANIFEST"
HELPER = "rust/tools/device_stage_update.sh"
SHA = re.compile(r"[0-9a-f]{40}")
SHA256 = re.compile(r"[0-9a-f]{64}")
BUFFER = 1024 * 1024
PART_FORMAT = "xz"
CHECKSUMS = "SHA256SUMS"


class PackageError(ValueError):
    pass


def hotspot_available():
    """Check the registered network before contacting the phone, on every transfer."""
    try:
        if not HOTSPOT_PROFILE.is_file():
            return False
        profile = HOTSPOT_PROFILE.read_text(encoding="ascii").strip()
        registered = str(uuid.UUID(profile))
        if registered != profile.lower():
            return False
        active = subprocess.run(
            ["/usr/bin/nmcli", "-w", "2", "-t", "-f", "UUID,DEVICE", "connection", "show", "--active"],
            check=True, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, timeout=3,
        )
        connections = active.stdout.decode("ascii").splitlines()
        if not any(name.lower() == registered and device == "wlan0"
                   for name, _, device in (line.partition(":") for line in connections)):
            return False
        with socket.create_connection(HOTSPOT_ADDRESS, timeout=0.5):
            return True
    except (OSError, ValueError, subprocess.SubprocessError):
        return False


def proxy_failed(stderr):
    for line in stderr.splitlines():
        if line.startswith(b"fatal: unable to access '"):
            reason = line.rpartition(b"': ")[2]
        elif line.startswith(b"error: RPC failed; "):
            reason = line[len(b"error: RPC failed; "):]
        else:
            continue
        if reason.lower().removeprefix(b"curl 97 ").startswith((
                b"failed to connect to ", b"connection to proxy closed", b"recv failure:", b"send failure:",
                b"curl 7 ", b"curl 56 ", b"failed to receive socks", b"cannot complete socks5",
                b"can't complete socks5", b"unable to receive initial socks5", b"proxy handshake error",
                b"received invalid version in initial socks5", b"socks5 proxy handshake failed", b"proxy handshake failed")):
            return True
    return False


def git(root, *args, check=True, timeout=None):
    cmd = ["git", "--no-replace-objects", "-C", str(root), *args]
    if args[0] != "fetch":
        return subprocess.run(cmd, stdout=subprocess.PIPE, check=check, timeout=timeout)
    if hotspot_available():
        # A URL-specific Git setting wins over http.proxy. Override both for
        # this child only, and keep the original fetch arguments on retry.
        proxied = ["git", "-c", f"http.proxy={HOTSPOT_PROXY}", "-c",
                   f"http.https://github.com.proxy={HOTSPOT_PROXY}", *cmd[1:]]
        start = time.monotonic()
        result = subprocess.run(proxied, env=dict(os.environ, NO_PROXY="", no_proxy=""),
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=timeout)
        if not result.returncode or not proxy_failed(result.stderr):
            if result.stderr:
                print(result.stderr.decode(errors="replace"), end="", file=sys.stderr)
            if check:
                result.check_returncode()
            return result
        if timeout is not None:
            timeout = max(0, timeout - (time.monotonic() - start))
    return subprocess.run(cmd, env=dict(os.environ, NO_PROXY="*", no_proxy="*"),
                          stdout=subprocess.PIPE, check=check, timeout=timeout)


def blob(root, commit, path):
    return git(root, "show", f"{commit}:{path}").stdout


def digest(data):
    return hashlib.sha256(data).hexdigest()


def copy_hash(src, dst=None, limit=None):
    hasher = hashlib.sha256()
    total = 0
    while chunk := src.read(BUFFER):
        total += len(chunk)
        if limit is not None and total > limit:
            raise PackageError("file exceeds its declared size")
        hasher.update(chunk)
        if dst is not None:
            dst.write(chunk)
    return {"size": total, "sha256": hasher.hexdigest()}


def describe(path):
    if not stat.S_ISREG(path.lstat().st_mode):
        raise PackageError(f"{path} must be a regular file")
    with path.open("rb") as file:
        return copy_hash(file)


def binary_names(args_data):
    args = json.loads(args_data)
    if args[args.index("--target") + 1] != TARGET or "--release" not in args:
        raise PackageError("the device build does not target ARM64 release")
    names = [args[i + 1] for i, arg in enumerate(args) if arg == "--bin"]
    names = [name for name in names if name != "openpilot-runtime-install"]
    if (
        len(names) != len(set(names))
        or "openpilot-launch" not in names
        or any(not re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9_-]*", name) for name in names)
    ):
        raise PackageError("invalid device binary list")
    return sorted(names)


def check_elf(path):
    with path.open("rb") as file:
        header = file.read(64)
        if len(header) != 64 or header[:7] != b"\x7fELF\x02\x01\x01":
            raise PackageError(f"{path.name}: expected little-endian ELF64")
        kind, machine, version, entry, phoff, _, _, ehsize, phsize, phnum, *_ = (
            struct.unpack_from("<HHIQQQIHHHHHH", header, 16)
        )
        size = path.stat().st_size
        library = path.name == "libcarrot_onroad.so"
        if (
            kind not in (2, 3) or machine != 183 or version != 1
            or (library and (kind != 3 or entry != 0)) or (not library and entry == 0)
            or ehsize != 64 or phsize != 56 or phnum == 0
            or phoff < ehsize or phoff + phsize * phnum > size
        ):
            raise PackageError(f"{path.name}: invalid ARM64 executable header")
        file.seek(phoff)
        entry_loaded = dynamic = False
        for _ in range(phnum):
            segment, flags, offset, address, _, length, memory, _ = struct.unpack(
                "<IIQQQQQQ", file.read(phsize)
            )
            if segment == 1:
                if offset + length > size or length > memory:
                    raise PackageError(f"{path.name}: truncated ELF segment")
                entry_loaded |= bool(flags & 1 and length and (library or address <= entry < address + memory))
            if segment == 2:
                dynamic = length > 0 and offset + length <= size
            if segment == 3:
                if library:
                    raise PackageError("onroad library has an executable interpreter")
                position = file.tell()
                file.seek(offset)
                loader = b"/lib/ld-linux-aarch64.so.1\0"
                if length != len(loader) or file.read(length) != loader:
                    raise PackageError(f"{path.name}: unexpected AGNOS ELF interpreter")
                file.seek(position)
        if not entry_loaded or (library and not dynamic):
            raise PackageError(f"{path.name}: no executable ELF entry segment")


# Released beside the 91-program archive so an installed schema-1 helper can
# still prefetch it. That helper accepts neither extra names nor shared objects.
UI_ARCHIVE = "tuna-c4-ui.tar.gz"
UI_LIBRARY = "libcarrot_onroad.so"
UI_PROGRAMS = (UI_LIBRARY, "carrot-web", "carrot-collector", "carrot-vision")
UI_CATALOG = "openpilot/selfdrive/carrot_settings.json"
UI_BUILD = "rust/tools/tuna_c4_ui.sh"
UI_STATIC = re.compile(r"static/(?:support/)?(?:assets/|licenses/)?[A-Za-z0-9_-][A-Za-z0-9._-]*")


def ui_required(root, source):
    return bool(git(root, "ls-tree", "--name-only", source, UI_BUILD).stdout)


def validate_ui(ui, catalog_sha):
    entries = ui["files"]
    if (ui["abi"] != 3 or ui["catalog_sha256"] != catalog_sha
            or not isinstance(entries, dict) or len(entries) > 512
            or not set(UI_PROGRAMS + ("static/index.html", "static/intro.html")).issubset(entries)
            or any(name not in UI_PROGRAMS and not UI_STATIC.fullmatch(name) for name in entries)):
        raise PackageError("invalid C4 UI inventory or settings contract")
    for prefix in ("carrot_replay-", "carrot_vision-"):
        if not any(name.startswith("static/assets/" + prefix) and name.endswith(".wasm") for name in entries):
            raise PackageError("missing drive WebAssembly module")
    for entry in [ui["archive"], *entries.values()]:
        if (type(entry["size"]) is not int or entry["size"] <= 0 or entry["size"] > 256 * BUFFER
                or not SHA256.fullmatch(entry["sha256"])):
            raise PackageError("invalid C4 UI member size or digest")
    if sum(e["size"] for e in entries.values()) > 256 * BUFFER:
        raise PackageError("C4 UI package too large")


def unpack_ui(archive, ui, destination):
    if describe(archive) != ui["archive"]:
        raise PackageError("C4 UI archive size or SHA-256 mismatch")
    # Always extract into a new empty tree, never through links in a previous generation.
    destination.mkdir()
    remaining = ui["files"].copy()
    with tarfile.open(archive, "r|gz") as tar:
        for member in tar:
            expected = remaining.pop(member.name, None)
            if member.type != tarfile.REGTYPE or expected is None or member.size != expected["size"]:
                raise PackageError(f"invalid C4 UI member {member.name!r}")
            path = destination / member.name
            path.parent.mkdir(parents=True, exist_ok=True)
            with tar.extractfile(member) as src, path.open("xb") as dst:
                if copy_hash(src, dst, member.size) != expected:
                    raise PackageError(f"{member.name}: C4 UI SHA-256 mismatch")
                os.fchmod(dst.fileno(), 0o755 if member.name in UI_PROGRAMS else 0o644)
                dst.flush()
                os.fsync(dst.fileno())
            if member.name in UI_PROGRAMS:
                check_elf(path)
    if remaining:
        raise PackageError("incomplete C4 UI package")


def pack_ui(folder, archive, catalog_sha):
    if (folder / "catalog.sha256").read_text().strip() != catalog_sha:
        raise PackageError("web pages were built for another catalog")
    names = [*UI_PROGRAMS, *sorted(str(p.relative_to(folder)) for p in (folder / "static").rglob("*") if p.is_file())]
    files = {}
    with archive.open("xb") as raw, gzip.GzipFile(filename="", mode="wb", fileobj=raw, mtime=0, compresslevel=6) as gz, \
            tarfile.open(fileobj=gz, mode="w|", format=tarfile.USTAR_FORMAT) as tar:
        for name in names:
            path = folder / name
            if path.is_symlink() or not path.is_file():
                raise PackageError(f"unexpected UI input: {name}")
            files[name] = describe(path)
            member = tarfile.TarInfo(name)
            member.mode = 0o755 if name in UI_PROGRAMS else 0o644
            member.size = files[name]["size"]
            with path.open("rb") as stream:
                tar.addfile(member, stream)
    ui = {"abi": 3, "catalog_sha256": catalog_sha, "archive": describe(archive), "files": files}
    validate_ui(ui, catalog_sha)
    with tempfile.TemporaryDirectory(dir=archive.parent) as verify:
        unpack_ui(archive, ui, Path(verify) / "ui")
    return ui


def metadata(root, commit):
    args = blob(root, commit, BUILD_ARGS)
    inputs = {
        "build_args_sha256": digest(args),
        "device_inputs_sha256": digest(blob(root, commit, INPUTS)),
    }
    # The installed helper may also stage a rollback to a pre-20.8 release.
    env = blob(root, commit, "launch_env.sh")
    if AGNOS_VERSION.encode() in env:
        inputs["agnos_version"] = AGNOS_VERSION
    elif b'export AGNOS_VERSION="19.8-carrot-bt1"' not in env:
        raise PackageError("unknown comma 4 AGNOS target")
    return inputs, binary_names(args)


def check_manifest(root, commit, data, fetch_source=False):
    manifest = json.loads(data)
    source = manifest["source_commit"]
    if (
        manifest["schema"] != 1 or not SHA.fullmatch(source)
        or manifest["target"] != TARGET or manifest["device"] != DEVICE
        or manifest["url"] != release_url(source)
    ):
        raise PackageError("manifest does not describe an AGNOS comma 4 release")
    raw = git(root, "cat-file", "commit", commit).stdout
    headers = raw.split(b"\n\n", 1)[0].splitlines()
    if [line for line in headers if line.startswith(b"parent ")] != [f"parent {source}".encode()]:
        raise PackageError("release manifest must accompany its immediate build source")
    shallow = git(root, "rev-parse", "--is-shallow-repository").stdout.strip() == b"true"
    if shallow and fetch_source and git(root, "cat-file", "-e", f"{source}^{{commit}}", check=False).returncode:
        # A depth-one branch switch may have only the manifest commit. The
        # original upstream can still be named origin on a TUNA installation.
        end = time.monotonic() + 48
        while True:
            try:
                git(root, "fetch", "--no-tags", "--no-write-fetch-head", "--depth=1",
                    SOURCE_REPOSITORY, source, timeout=60)
                break
            except (subprocess.CalledProcessError, subprocess.TimeoutExpired):
                if time.monotonic() >= end:
                    raise
                time.sleep(4)
    diff = git(root, "diff-tree", "--no-commit-id", "-r", "--name-only", "-z", source, commit).stdout
    if diff != MANIFEST.encode() + b"\0":
        raise PackageError("the release commit must change only the package manifest")
    source_metadata, names = metadata(root, source)
    if any(manifest.get(key) != value for key, value in source_metadata.items()):
        raise PackageError("the manifest build inputs differ from the source commit")
    if sorted(manifest["binaries"]) != names:
        raise PackageError("manifest must name every device binary exactly")
    for entry in [manifest["archive"], *manifest["binaries"].values()]:
        if type(entry["size"]) is not int or entry["size"] <= 0 or not SHA256.fullmatch(entry["sha256"]):
            raise PackageError("the manifest has an invalid file size or SHA-256")
    if ui_required(root, source):
        validate_ui(manifest["ui"], digest(blob(root, source, UI_CATALOG)))
    elif "ui" in manifest:
        raise PackageError("unexpected UI companion for a legacy runtime")
    return manifest


def release_url(commit):
    return f"https://github.com/TUNAISGOD/openpilot/releases/download/tuna-c4-{commit}/{ARCHIVE}"


def part_name(name):
    if not re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9_-]*", name):
        raise PackageError("invalid incremental binary name")
    return f"tuna-c4-{name}.xz"


def incremental_parts(manifest):
    # The optional index is never a source of paths, URLs or raw digests.
    # Keep the schema-1 binaries and archive entries byte-for-byte compatible.
    if lzma is None:
        raise PackageError("XZ decoder unavailable")
    index = manifest["incremental"]
    parts = index["parts"]
    if index["format"] != PART_FORMAT or not isinstance(parts, dict) or parts.keys() != manifest["binaries"].keys():
        raise PackageError("unsupported or incomplete incremental package")
    for name, raw in manifest["binaries"].items():
        part = parts[name]
        if (
            part["asset"] != part_name(name)
            or type(part["size"]) is not int or part["size"] <= 0
            or not SHA256.fullmatch(part["sha256"])
            or type(part["raw_size"]) is not int or part["raw_size"] != raw["size"]
            or part["raw_sha256"] != raw["sha256"]
        ):
            raise PackageError(f"{name}: invalid incremental descriptor")
    return parts


def unpack_part(path, part, expected, destination):
    if lzma is None:
        raise PackageError("XZ decoder unavailable")
    if describe(path) != {"size": part["size"], "sha256": part["sha256"]}:
        raise PackageError(f"{path.name}: compressed size or SHA-256 mismatch")
    # Preset 6 uses an 8 MiB dictionary. Bound both the decoder and output,
    # and require a single complete stream with no trailing data.
    try:
        decoder = lzma.LZMADecompressor(format=lzma.FORMAT_XZ, memlimit=32 * BUFFER)
        with path.open("rb") as src, destination.open("xb") as dst:
            hasher = hashlib.sha256()
            remaining = expected["size"]
            while not decoder.eof:
                chunk = src.read(BUFFER) if decoder.needs_input else b""
                if decoder.needs_input and not chunk:
                    raise PackageError(f"{path.name}: truncated XZ stream")
                data = decoder.decompress(chunk, max_length=min(BUFFER, remaining + 1))
                remaining -= len(data)
                if remaining < 0:
                    raise PackageError(f"{path.name}: oversized executable")
                hasher.update(data)
                dst.write(data)
            if decoder.unused_data or src.read(1) or remaining or hasher.hexdigest() != expected["sha256"]:
                raise PackageError(f"{path.name}: invalid XZ stream, raw size or SHA-256 mismatch")
            dst.flush()
            os.fsync(dst.fileno())
    except lzma.LZMAError as error:
        raise PackageError(f"{path.name}: invalid XZ stream") from error
    check_elf(destination)
    destination.chmod(0o755)


def verify_parts(directory, manifest):
    if "incremental" not in manifest:
        return
    with tempfile.TemporaryDirectory() as work:
        for name, part in incremental_parts(manifest).items():
            binary = Path(work) / name
            unpack_part(directory / part["asset"], part, manifest["binaries"][name], binary)
            binary.unlink()


def checksums(data, manifest):
    # Preserve the legacy two-file check even when the client has no parts.
    # The checked manifest covers every compressed and decompressed digest.
    entries = [(Path(MANIFEST).name, digest(data)), (ARCHIVE, manifest["archive"]["sha256"])]
    if "ui" in manifest:
        entries.append((UI_ARCHIVE, manifest["ui"]["archive"]["sha256"]))
    return "".join(f"{sha256}  {name}\n" for name, sha256 in entries).encode()


def unpack_package(archive, manifest, destination):
    if describe(archive) != manifest["archive"]:
        raise PackageError("release archive size or SHA-256 mismatch")
    remaining = manifest["binaries"].copy()
    with tarfile.open(archive, "r|gz") as tar:
        for member in tar:
            expected = remaining.pop(member.name, None)
            if member.type != tarfile.REGTYPE or expected is None or member.size != expected["size"]:
                raise PackageError(f"unexpected release archive member: {member.name!r}")
            path = destination / member.name
            with tar.extractfile(member) as src, path.open("xb") as dst:
                if copy_hash(src, dst, member.size) != expected:
                    raise PackageError(f"{member.name}: size or SHA-256 mismatch")
                dst.flush()
                os.fsync(dst.fileno())
            check_elf(path)
            path.chmod(0o755)
    if remaining:
        raise PackageError(f"missing release binaries: {', '.join(remaining)}")


def pack(root, source, bin_dir, output, ui_dir=None):
    if not SHA.fullmatch(source) or git(root, "rev-parse", f"{source}^{{commit}}").stdout.strip() != source.encode():
        raise PackageError("use the full SHA of the committed build source")
    inputs, names = metadata(root, source)
    if lzma is None or len(names) + 3 + int(ui_required(root, source)) > 1000:
        raise PackageError("packing needs Python lzma and at most 1,000 release assets")
    binaries = {}
    for name in names:
        path = bin_dir / name
        binaries[name] = describe(path)
        check_elf(path)
    output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output) as work:
        ui = None
        if ui_required(root, source):
            if ui_dir is None:
                raise PackageError("the C4 renderer and web require --ui-dir")
            ui = pack_ui(ui_dir, Path(work) / UI_ARCHIVE, digest(blob(root, source, UI_CATALOG)))
        archive = Path(work) / ARCHIVE
        with archive.open("wb") as raw, gzip.GzipFile(
            filename="", mode="wb", fileobj=raw, mtime=0, compresslevel=6
        ) as gz, tarfile.open(fileobj=gz, mode="w|", format=tarfile.USTAR_FORMAT) as tar:
            for name, descriptor in binaries.items():
                member = tarfile.TarInfo(name)
                member.size = descriptor["size"]
                member.mode = 0o755
                with (bin_dir / name).open("rb") as binary:
                    tar.addfile(member, binary)
        data = {
            "schema": 1, "source_commit": source, "target": TARGET, "device": DEVICE,
            "url": release_url(source), **inputs,
            "archive": describe(archive), "binaries": binaries,
        }
        if ui:
            data["ui"] = ui
        # Build every part from the verified archive, including binaries that
        # did not change in this release. No earlier release is needed on pull.
        parts = {}
        with tempfile.TemporaryDirectory(dir=work) as verified:
            unpack_package(archive, data, Path(verified))
            for name, raw in binaries.items():
                path = Path(work) / part_name(name)
                with (Path(verified) / name).open("rb") as src, lzma.open(path, "xb", preset=6) as dst:
                    shutil.copyfileobj(src, dst, BUFFER)
                parts[name] = {
                    "asset": path.name, **describe(path),
                    "raw_size": raw["size"], "raw_sha256": raw["sha256"],
                }
        data["incremental"] = {"format": PART_FORMAT, "parts": parts}
        verify_parts(Path(work), data)
        manifest = Path(work) / Path(MANIFEST).name
        manifest.write_bytes((json.dumps(data, indent=2, sort_keys=True) + "\n").encode())
        sums = Path(work) / CHECKSUMS
        sums.write_bytes(checksums(manifest.read_bytes(), data))
        for part in parts.values():
            path = Path(work) / part["asset"]
            path.replace(output / path.name)
        if ui:
            (Path(work) / UI_ARCHIVE).replace(output / UI_ARCHIVE)
        archive.replace(output / ARCHIVE)
        manifest.replace(output / manifest.name)
        sums.replace(output / CHECKSUMS)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)
    build = sub.add_parser("pack")
    build.add_argument("--root", type=Path, default=Path.cwd())
    build.add_argument("--source-commit", required=True)
    build.add_argument("--bin-dir", type=Path, required=True)
    build.add_argument("--ui-dir", type=Path)
    build.add_argument("--output-dir", type=Path, required=True)
    verify = sub.add_parser("verify")
    verify.add_argument("--root", type=Path, default=Path.cwd())
    verify.add_argument("--commit", default="HEAD")
    verify.add_argument("--archive", type=Path, required=True)
    args = parser.parse_args()
    if args.command == "pack":
        pack(args.root, args.source_commit, args.bin_dir, args.output_dir, args.ui_dir)
    else:
        commit = git(args.root, "rev-parse", "--verify", "--end-of-options", f"{args.commit}^{{commit}}").stdout.decode().strip()
        data = blob(args.root, commit, MANIFEST)
        manifest = check_manifest(args.root, commit, data)
        with tempfile.TemporaryDirectory() as directory:
            files = list(manifest["binaries"].values()) + list(manifest.get("ui", {}).get("files", {}).values())
            if shutil.disk_usage(directory).free < sum(entry["size"] for entry in files):
                raise PackageError("insufficient space to verify the executable files")
            unpack_package(args.archive, manifest, Path(directory))
            if "ui" in manifest:
                unpack_ui(args.archive.parent / UI_ARCHIVE, manifest["ui"], Path(directory) / "ui")
        verify_parts(args.archive.parent, manifest)
        if "incremental" in manifest:
            if (args.archive.parent / Path(MANIFEST).name).read_bytes() != data:
                raise PackageError("release manifest differs from the Git commit")
            if (args.archive.parent / CHECKSUMS).read_bytes() != checksums(data, manifest):
                raise PackageError("invalid release checksums")


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, KeyError, TypeError, IndexError, tarfile.TarError, subprocess.CalledProcessError) as error:
        print(f"TUNA C4 package: {error}", file=sys.stderr)
        sys.exit(1)
