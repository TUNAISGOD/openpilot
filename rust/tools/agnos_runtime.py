"""Runtime files omitted from the AGNOS 20.8 system partition."""
import ctypes as c
import hashlib
import os
from pathlib import Path
import sys
import tempfile

CODEC = "device-inputs/agnos20/libx264.so.164.xz"
PACKED = "ff4eeca44100ed561c5810ffa02883f8078bb048b3c0f42f0e6319d7fb14b89a"
RAW = "86f6821f969333395981f782145b102821462f635d9913903b4c7bd27850b491"


def codec_ok(directory):
    lib = directory / "lib"
    path = lib / "libx264.so.164"
    return (not lib.is_symlink() and not path.is_symlink() and path.is_file()
            and path.stat().st_size == 1379088 and hashlib.sha256(path.read_bytes()).hexdigest() == RAW)


def install_codec(directory, packed):
    if hashlib.sha256(packed).hexdigest() != PACKED:
        raise ValueError("invalid x264 archive")
    # Keep gzip package preparation usable without the optional Python module.
    # A retained codec must match the expected raw hash as well.
    if codec_ok(directory):
        return
    try:
        import lzma
    except ImportError as error:
        raise ValueError("XZ decoder required to install the x264 library") from error
    try:
        raw = lzma.decompress(packed)
    except lzma.LZMAError as error:
        raise ValueError("invalid x264 XZ stream") from error
    if hashlib.sha256(raw).hexdigest() != RAW:
        raise ValueError("invalid x264 library")
    lib = directory / "lib"
    if lib.is_symlink():
        raise ValueError("unexpected runtime library symlink")
    lib.mkdir(exist_ok=True)
    # The staged generation can share inodes with the active runtime.
    with tempfile.NamedTemporaryFile(dir=lib, delete=False) as tmp:
        try:
            tmp.write(raw)
            tmp.flush()
            os.fchmod(tmp.fileno(), 0o644)
            os.fsync(tmp.fileno())
            os.replace(tmp.name, lib / "libx264.so.164")
        finally:
            Path(tmp.name).unlink(missing_ok=True)


class Buffer(c.Structure):
    _fields_ = [("data", c.c_void_p), ("size", c.c_size_t), ("pos", c.c_size_t)]


def unzstd(source, sink):
    """Decode concatenated frames with bounded buffers when the CLI is absent."""
    z = c.CDLL("libzstd.so.1")
    ptr = c.c_void_p
    buf = c.POINTER(Buffer)
    z.ZSTD_createDStream.restype = ptr
    z.ZSTD_isError.argtypes = [c.c_size_t]
    z.ZSTD_isError.restype = c.c_uint
    for fn, args in ((z.ZSTD_initDStream, [ptr]), (z.ZSTD_freeDStream, [ptr]),
                     (z.ZSTD_decompressStream, [ptr, buf, buf])):
        fn.argtypes = args
        fn.restype = c.c_size_t
    stream = z.ZSTD_createDStream()
    if not stream:
        raise MemoryError("cannot allocate zstd decoder")
    try:
        if z.ZSTD_isError(z.ZSTD_initDStream(stream)):
            raise ValueError("cannot initialize zstd")
        src, dst = (c.create_string_buffer(256 * 1024) for _ in range(2))
        remaining = 1
        while size := source.readinto(src):
            inp = Buffer(c.addressof(src), size, 0)
            while True:
                out = Buffer(c.addressof(dst), len(dst), 0)
                remaining = z.ZSTD_decompressStream(stream, c.byref(out), c.byref(inp))
                if z.ZSTD_isError(remaining):
                    raise ValueError("invalid zstd data")
                sink.write(memoryview(dst)[:out.pos])
                if inp.pos == size and (not remaining or out.pos < len(dst)):
                    break
        if remaining:
            raise ValueError("incomplete zstd stream")
    finally:
        z.ZSTD_freeDStream(stream)


if __name__ == "__main__":
    if sys.argv[1:] == ["unzstd"]:
        unzstd(sys.stdin.buffer, sys.stdout.buffer)
    elif sys.argv[1:] == ["install-codec"]:
        directory = Path("rust/bin")
        if not codec_ok(directory):
            install_codec(directory, Path(CODEC).read_bytes())
    else:
        raise SystemExit("expected unzstd or install-codec")
