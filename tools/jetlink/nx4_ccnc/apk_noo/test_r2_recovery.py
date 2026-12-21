"""Exercise both endpoint recovery guards without any vehicle or USB access."""

import multiprocessing
import os
import signal
import sys
import unittest  # noqa: TID251 - standalone standard-library recovery tests
from dataclasses import replace
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch  # noqa: TID251 - simulate failures without device adapters

sys.path.insert(0, str(Path(__file__).resolve().parent))
from r2_recovery import (
    ARM_SECONDS,
    LEASE_SECONDS,
    Arm,
    Baseline,
    RecoveryError,
    RecoveryGuard,
)

SESSION = "1" * 32
PARALLAX = Baseline("parallax421", "1" * 64, "2" * 64)
JETSON = replace(PARALLAX, launch_sha256="3" * 64)
COMMA_ARM = Arm("comma4", SESSION, PARALLAX)
JETSON_ARM = Arm("jetson", SESSION, JETSON)


class Backend:
    def __init__(self, baseline=PARALLAX):
        self.current = baseline
        self.in_park = True
        self.fail_entry = False
        self.fail_restore = False
        self.entered = 0
        self.restored = []

    def parked(self):
        return self.in_park

    def snapshot(self):
        return self.current

    def enter(self):
        self.entered += 1
        self.current = None
        if self.fail_entry:
            raise RuntimeError("Entry failed after quiescing")

    def restore(self, baseline):
        self.restored.append(baseline)
        if self.fail_restore:
            return replace(baseline, profile="ls2", model_sha256="8" * 64)
        self.current = baseline
        return self.current


class DiskBackend(Backend):
    """Persist a stand-in service state outside the guardian process."""

    def __init__(self, baseline, path):
        super().__init__(baseline)
        self.path = path

    def enter(self):
        super().enter()
        self.path.write_text("diagnostic")

    def restore(self, baseline):
        result = super().restore(baseline)
        self.path.write_text(result.profile + ":" + result.launch_sha256)
        return result


def kill_guard_during_test(directory, state, ticket, peer):
    backend = DiskBackend(ticket.baseline, state)
    with RecoveryGuard(ticket.endpoint, directory, backend) as guard:
        assert guard.arm(ticket.session) == ticket
        guard.enter(peer)
        os.kill(os.getpid(), signal.SIGKILL)


def wait_in_worker(ready, stop):
    ready.set()
    stop.wait(5)


class RecoveryTest(unittest.TestCase):
    def setUp(self):
        scratch = TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.directory = Path(scratch.name)
        self.clock = 100.0
        self.comma_dir = self.directory / "comma"
        self.jetson_dir = self.directory / "jetson"
        self.comma_dir.mkdir(mode=0o700)
        self.jetson_dir.mkdir(mode=0o700)
        self.comma = Backend()
        self.jetson = Backend(JETSON)

    def guard(self, endpoint="comma4"):
        directory, backend = (self.comma_dir, self.comma) if endpoint == "comma4" else (self.jetson_dir, self.jetson)
        return RecoveryGuard(endpoint, directory, backend, clock=lambda: self.clock)

    def test_both_endpoints_restore_their_exact_launch_configuration(self):
        with self.guard() as comma, self.guard("jetson") as jetson:
            a, b = comma.arm(SESSION), jetson.arm(SESSION)
            comma.enter(b)
            jetson.enter(a)
            self.assertTrue(comma.renew(b, 0))
            self.assertTrue(jetson.renew(a, 0))
            self.assertIsNone(self.comma.current)
            self.assertIsNone(self.jetson.current)
        self.assertEqual(self.comma.restored, [PARALLAX])
        self.assertEqual(self.jetson.restored, [JETSON])
        self.assertFalse((self.comma_dir / "r2-recovery.json").exists())
        self.assertFalse((self.jetson_dir / "r2-recovery.json").exists())

    def test_no_entry_without_fresh_park_and_matching_peer(self):
        with self.guard() as guard:
            self.comma.in_park = False
            with self.assertRaises(RecoveryError):
                guard.arm(SESSION)
            self.comma.in_park = True
            guard.arm(SESSION)
            for peer in (COMMA_ARM, replace(JETSON_ARM, session="2" * 32),
                         replace(JETSON_ARM, baseline=replace(JETSON, profile="ls2"))):
                with self.assertRaises(RecoveryError):
                    guard.enter(peer)
        self.assertEqual(self.comma.entered, 0)
        self.assertEqual(self.comma.restored, [])

    def test_changed_model_before_entry_is_left_alone(self):
        with self.guard() as guard:
            guard.arm(SESSION)
            other = replace(PARALLAX, profile="ls2", model_sha256="8" * 64)
            self.comma.current = other
            with self.assertRaises(RecoveryError):
                guard.enter(JETSON_ARM)
        self.assertEqual(self.comma.current, other)
        self.assertEqual(self.comma.entered, 0)
        self.assertEqual(self.comma.restored, [])

    def test_active_lease_starts_after_entry(self):
        def slow_entry():
            self.comma.current = None
            self.clock += 1.0

        with self.guard() as guard, patch.object(self.comma, "enter", slow_entry):
            guard.arm(SESSION)
            guard.enter(JETSON_ARM)
            self.clock += LEASE_SECONDS / 2
            self.assertTrue(guard.tick())
            self.clock += LEASE_SECONDS / 2
            self.assertFalse(guard.tick())
            self.assertEqual(self.comma.current, PARALLAX)
        self.assertEqual(self.comma.restored, [PARALLAX])

    def test_entry_cannot_outlive_the_original_arm_window(self):
        def slow_entry():
            self.comma.current = None
            self.clock += 1.0

        with self.guard() as guard, patch.object(self.comma, "enter", slow_entry):
            guard.arm(SESSION)
            self.clock += ARM_SECONDS - 1.0
            with self.assertRaisesRegex(RecoveryError, "arm window"):
                guard.enter(JETSON_ARM)
            self.assertFalse(guard.renew(JETSON_ARM, 1))
            self.assertEqual(self.comma.current, PARALLAX)
        self.assertEqual(self.comma.restored, [PARALLAX])

    def test_late_park_check_cannot_renew_an_expired_lease(self):
        def slow_park_check():
            self.clock += LEASE_SECONDS
            return True

        with self.guard() as guard:
            guard.arm(SESSION)
            guard.enter(JETSON_ARM)
            with patch.object(self.comma, "parked", slow_park_check):
                self.assertFalse(guard.renew(JETSON_ARM, 1))
            self.assertEqual(self.comma.current, PARALLAX)

    def test_failed_park_check_triggers_recovery(self):
        with self.guard() as guard:
            guard.arm(SESSION)
            guard.enter(JETSON_ARM)
            with (
                patch.object(self.comma, "parked", side_effect=OSError("no fresh data")),
                self.assertRaisesRegex(OSError, "no fresh data"),
            ):
                guard.tick()
            self.assertFalse(guard.tick())
            self.assertEqual(self.comma.current, PARALLAX)

    def test_corrupt_journal_blocks_entry_and_preserves_evidence(self):
        journal = self.comma_dir / "r2-recovery.json"
        journal.touch(mode=0o600)
        journal.write_bytes(b'{"version":')
        with self.assertRaisesRegex(RecoveryError, "Invalid recovery journal"), self.guard():
            self.fail("Opened a guard with a corrupt journal")
        self.assertEqual(journal.read_bytes(), b'{"version":')
        self.assertEqual(self.comma.restored, [])

    def test_pair_restores_independently_when_link_is_lost(self):
        with self.guard() as comma, self.guard("jetson") as jetson:
            a, b = comma.arm(SESSION), jetson.arm(SESSION)
            comma.enter(b)
            jetson.enter(a)
            self.clock += 0.25
            self.assertTrue(jetson.renew(a, 1))
            self.clock += 0.25
            self.assertFalse(comma.tick())
            self.assertEqual(self.comma.current, PARALLAX)
            self.assertIsNone(self.jetson.current)
            self.clock += 0.25
            self.assertFalse(jetson.tick())
            self.assertEqual(self.jetson.current, JETSON)

    def test_park_loss_and_repeated_heartbeat_cannot_hold_diagnostics(self):
        with self.guard() as guard:
            guard.arm(SESSION)
            guard.enter(JETSON_ARM)
            self.assertTrue(guard.renew(JETSON_ARM, 1))
            self.clock += 0.25
            self.assertFalse(guard.renew(JETSON_ARM, 1))
            self.assertFalse(guard.renew(replace(JETSON_ARM, session="2" * 32), 2))
            self.clock += 0.25
            self.assertFalse(guard.tick())
            guard.arm(SESSION)
            guard.enter(JETSON_ARM)
            self.comma.in_park = False
            self.assertFalse(guard.renew(JETSON_ARM, 2))
        self.assertEqual(self.comma.restored, [PARALLAX, PARALLAX])

    def test_fresh_heartbeats_do_not_extend_the_hard_timeout(self):
        with self.guard() as guard:
            guard.arm(SESSION)
            guard.enter(JETSON_ARM)
            for i in range(1, 2640):
                self.clock = 100 + i / 4
                self.assertTrue(guard.renew(JETSON_ARM, i))
            self.clock = 760
            self.assertFalse(guard.renew(JETSON_ARM, 2640))
        self.assertEqual(self.comma.restored, [PARALLAX])

    def test_failed_entry_after_quiescing_recovers(self):
        with self.guard() as guard:
            guard.arm(SESSION)
            self.comma.fail_entry = True
            with self.assertRaisesRegex(RuntimeError, "Entry failed"):
                guard.enter(JETSON_ARM)
            self.assertEqual(self.comma.current, PARALLAX)
        self.assertEqual(self.comma.restored, [PARALLAX])

    def test_wrong_restore_keeps_journal_and_supervisor_can_retry(self):
        with self.assertRaisesRegex(RecoveryError, "original ready profile"), self.guard() as guard:
            guard.arm(SESSION)
            guard.enter(JETSON_ARM)
            self.comma.fail_restore = True
        self.assertTrue((self.comma_dir / "r2-recovery.json").is_file())
        self.comma.fail_restore = False
        with self.guard():
            self.assertEqual(self.comma.current, PARALLAX)
            self.assertFalse((self.comma_dir / "r2-recovery.json").exists())

    def test_both_replacement_supervisors_recover_after_sigkill(self):
        for directory, local, peer in ((self.comma_dir, COMMA_ARM, JETSON_ARM),
                                       (self.jetson_dir, JETSON_ARM, COMMA_ARM)):
            with self.subTest(endpoint=local.endpoint):
                path = directory / "fake-service-state"
                ctx = multiprocessing.get_context("fork")
                process = ctx.Process(target=kill_guard_during_test, args=(directory, path, local, peer))
                process.start()
                try:
                    process.join(5)
                    self.assertEqual(process.exitcode, -signal.SIGKILL)
                finally:
                    if process.is_alive():
                        process.kill()
                        process.join(5)
                    process.close()
                self.assertEqual(path.read_text(), "diagnostic")
                self.assertTrue((directory / "r2-recovery.json").is_file())
                with RecoveryGuard(local.endpoint, directory, DiskBackend(local.baseline, path)):
                    self.assertEqual(path.read_text(), local.baseline.profile + ":" + local.baseline.launch_sha256)
                    self.assertFalse((directory / "r2-recovery.json").exists())

    def test_guard_excludes_a_second_owner(self):
        with self.guard() as guard:
            with self.assertRaises(RecoveryError), guard:
                self.fail("Reentered")
            with self.assertRaises(BlockingIOError), self.guard():
                self.fail("Two supervisors own the same endpoint")

    def test_worker_cannot_keep_a_released_lock(self):
        ctx = multiprocessing.get_context("fork")
        ready, stop = ctx.Event(), ctx.Event()
        worker = ctx.Process(target=wait_in_worker, args=(ready, stop))
        try:
            with self.guard() as guard:
                self.assertFalse(os.get_inheritable(guard._lock))
                worker.start()
                self.assertTrue(ready.wait(5))
            with self.guard():
                self.assertTrue(worker.is_alive())
        finally:
            stop.set()
            if worker.pid is not None:
                worker.join(5)
                if worker.is_alive():
                    worker.kill()
                    worker.join(5)
            worker.close()


if __name__ == "__main__":
    unittest.main(verbosity=2)
