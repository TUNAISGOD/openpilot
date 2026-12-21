"""Endpoint-local recovery for an isolated USB bench.

A device supervisor must run each endpoint independently of the coordinator.
This module has no vehicle, USB, service, or model-selection adapter.
"""

import fcntl
import json
import os
import re
import stat
import tempfile
from dataclasses import asdict, dataclass
from pathlib import Path
from time import monotonic
from typing import Protocol
from weakref import WeakSet

LEASE_SECONDS = 0.5
ARM_SECONDS = 3.0
MAX_SESSION_SECONDS = 660.0
ENDPOINTS = frozenset(("comma4", "jetson"))
_OPEN_GUARDS = WeakSet()


def _drop_inherited_locks():
    # CLOEXEC only covers exec. A fork-only worker must not keep its parent's
    # flock alive or run recovery on the parent's behalf.
    for guard in list(_OPEN_GUARDS):
        guard._close_lock()


os.register_at_fork(after_in_child=_drop_inherited_locks)


class RecoveryError(RuntimeError):
    pass


@dataclass(frozen=True)
class Baseline:
    """The running model and local launch configuration before the test."""

    profile: str
    model_sha256: str
    launch_sha256: str

    def __post_init__(self):
        if not isinstance(self.profile, str) or not re.fullmatch(r"[A-Za-z0-9_.-]{1,80}", self.profile):
            raise ValueError("Invalid baseline profile")
        for value in (self.model_sha256, self.launch_sha256):
            if not isinstance(value, str) or not re.fullmatch(r"[0-9a-f]{64}", value):
                raise ValueError("Invalid baseline digest")


@dataclass(frozen=True)
class Arm:
    endpoint: str
    session: str
    baseline: Baseline

    def __post_init__(self):
        if not isinstance(self.endpoint, str) or self.endpoint not in ENDPOINTS:
            raise ValueError("Unknown endpoint")
        if not isinstance(self.session, str) or not re.fullmatch(r"[0-9a-f]{32}", self.session):
            raise ValueError("Invalid session")
        if not isinstance(self.baseline, Baseline):
            raise TypeError("Invalid baseline")


class Backend(Protocol):
    """Trusted endpoint callbacks with bounded execution time.

    parked() must check fresh local P, standstill, and disengagement data
    (authenticated fresh peer confirmation for Jetson). enter() must acquire
    a non-actuating diagnostic endpoint. restore() must stop diagnostics and
    return the independently observed ready baseline; it must be idempotent.
    """

    def parked(self) -> bool: ...
    def snapshot(self) -> Baseline: ...
    def enter(self) -> None: ...
    def restore(self, baseline: Baseline) -> Baseline: ...


class RecoveryGuard:
    """Keep intent on local disk until the original endpoint is verified.

    The supervisor calls tick at least every 100 ms, including after USB or
    coordinator loss. A separately supervised replacement opens this same
    directory to restore a stale intent after a guardian crash or reboot.

    Entry must finish within the original arm window. The heartbeat lease
    starts after entry and a fresh park check. These synchronous checks cannot
    interrupt a blocked callback; the supervisor must bound callback times.
    """

    def __init__(self, endpoint: str, directory: Path, backend: Backend, *, clock=monotonic):
        if endpoint not in ENDPOINTS:
            raise ValueError("Unknown endpoint")
        self.endpoint = endpoint
        self.directory = Path(directory)
        self.backend = backend
        self.clock = clock
        self.path = self.directory / "r2-recovery.json"
        self._lock = None
        self._armed = None
        self._started = False
        self._deadline = 0.0
        self._limit = 0.0
        self._peer = None
        self._peer_sequence = -1

    def __enter__(self):
        if self._lock is not None:
            raise RecoveryError("Recovery guard is already open")
        info = self.directory.lstat()
        if not stat.S_ISDIR(info.st_mode) or info.st_uid != os.geteuid() or info.st_mode & 0o077:
            raise RecoveryError("Recovery directory must be endpoint-owned and private")
        flags = os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC
        lock = os.open(self.directory / "r2-recovery.lock", flags, 0o600)
        self._lock = lock
        try:
            _OPEN_GUARDS.add(self)
            info = os.fstat(lock)
            if not stat.S_ISREG(info.st_mode) or info.st_uid != os.geteuid() or info.st_mode & 0o077:
                raise RecoveryError("Recovery lock is not a private file")
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            self.recover()
        except BaseException:
            self._close_lock()
            raise
        return self

    def _close_lock(self):
        _OPEN_GUARDS.discard(self)
        os.close(self._lock)
        self._lock = None

    def __exit__(self, *_):
        if self._lock is None:
            return
        try:
            self.recover()
        finally:
            self._close_lock()

    def _require_lock(self):
        if self._lock is None:
            raise RecoveryError("Recovery guard is not open")

    def _sync(self):
        fd = os.open(self.directory, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)

    def _persist(self, armed: Arm, *, entered: bool):
        record = {"version": 1, "arm": asdict(armed), "entered": entered}
        path = None
        try:
            with tempfile.NamedTemporaryFile(mode="wb", prefix=".r2-recovery-", dir=self.directory, delete=False) as f:
                path = Path(f.name)
                f.write(json.dumps(record).encode())
                f.flush()
                os.fsync(f.fileno())
            path.replace(self.path)
            self._sync()
        finally:
            if path is not None:
                path.unlink(missing_ok=True)

    def _load(self):
        try:
            fd = os.open(self.path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
        except FileNotFoundError:
            return None
        with os.fdopen(fd, "rb") as f:
            info = os.fstat(f.fileno())
            if not stat.S_ISREG(info.st_mode) or info.st_uid != os.geteuid() or info.st_mode & 0o077:
                raise RecoveryError("Recovery journal is not a private file")
            contents = f.read(4097)
        try:
            if len(contents) > 4096:
                raise ValueError("Journal too large")
            record = json.loads(contents)
            if (set(record) != {"version", "arm", "entered"} or type(record["version"]) is not int
                    or record["version"] != 1 or type(record["entered"]) is not bool):
                raise ValueError("Wrong journal version")
            entry = record["arm"]
            armed = Arm(entry["endpoint"], entry["session"], Baseline(**entry["baseline"]))
            if set(entry) != {"endpoint", "session", "baseline"} or armed.endpoint != self.endpoint:
                raise ValueError("Wrong recovery endpoint")
        except (KeyError, TypeError, ValueError) as exc:
            raise RecoveryError("Invalid recovery journal") from exc
        return armed, record["entered"]

    def recover(self):
        self._require_lock()
        # Always stop permitting test work before attempting recovery. Keep the
        # journal for the replacement supervisor if the adapter cannot restore.
        self._started = False
        self._armed = None
        self._peer = None
        self._peer_sequence = -1
        record = self._load()
        if record is None:
            return
        armed, entered = record
        if entered and self.backend.restore(armed.baseline) != armed.baseline:
            raise RecoveryError("Recovery did not return the original ready profile")
        self.path.unlink()
        self._sync()

    def arm(self, session: str) -> Arm:
        self._require_lock()
        if self._load() is not None:
            raise RecoveryError("Previous test has not recovered")
        if self.backend.parked() is not True:
            raise RecoveryError("Fresh parked confirmation required")
        armed = Arm(self.endpoint, session, self.backend.snapshot())
        self._persist(armed, entered=False)
        self._armed = armed
        self._deadline = self.clock() + ARM_SECONDS
        return armed

    def enter(self, peer: Arm):
        if not self.tick():
            raise RecoveryError("Arm expired")
        local = self._armed
        if (self._started or not isinstance(peer, Arm) or peer.endpoint == self.endpoint
                or peer.session != local.session or peer.baseline.profile != local.baseline.profile
                or peer.baseline.model_sha256 != local.baseline.model_sha256):
            raise RecoveryError("Peer has not armed the same test and running model")
        if self.backend.snapshot() != local.baseline:
            self.recover()
            raise RecoveryError("The running baseline changed after arming")
        try:
            # Mark any possible service mutation before invoking the adapter.
            # An armed-only journal can be dropped without touching services.
            self._persist(local, entered=True)
            if not self.tick():
                raise RecoveryError("Test entry lost its arm window or parked confirmation")
            self._limit = self.clock() + MAX_SESSION_SECONDS
            self.backend.enter()
            if not self.tick():
                raise RecoveryError("Test entry lost its arm window or parked confirmation")
            self._peer = peer
            self._started = True
            self._deadline = self.clock() + LEASE_SECONDS
        except BaseException:
            self.recover()
            raise

    def renew(self, peer: Arm, sequence: int) -> bool:
        if not self.tick() or not self._started:
            return False
        # The supervising adapter authenticates its peer and supplies a fresh
        # monotonically advancing heartbeat; old or foreign acks buy no time.
        if peer != self._peer or type(sequence) is not int or sequence < 0 or sequence <= self._peer_sequence:
            return False
        self._peer_sequence = sequence
        self._deadline = self.clock() + LEASE_SECONDS
        return True

    def _expired(self) -> bool:
        now = self.clock()
        return now >= self._deadline or (self._started and now >= self._limit)

    def tick(self) -> bool:
        self._require_lock()
        if self._armed is None:
            return False
        if self._expired():
            self.recover()
            return False
        # The lease clock is local. Callers must not substitute a stale park
        # flag or skip this check just because the diagnostic link went down.
        try:
            parked = self.backend.parked()
        except Exception:
            self.recover()
            raise
        if parked is not True or self._expired():
            self.recover()
            return False
        return True
