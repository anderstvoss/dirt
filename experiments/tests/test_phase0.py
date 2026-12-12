"""Regression checks for the extended runner's binary and identity boundaries."""

import os
import signal
import sys
import tempfile
import unittest
from pathlib import Path
from shutil import which

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from identity import state_digest
from manifest import inventory
from recovery import guarded_release
from run import measure


def require_or_skip(test, available, requirement, reason):
    if not available:
        if requirement in os.environ.get("DIRT_TEST_REQUIRE", "").split(","):
            test.fail(f"required {requirement}: {reason}")
        test.skipTest(reason)


class StateDigest(unittest.TestCase):
    def test_canonical_order_and_allocation_are_independent(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            (root / "a").write_bytes(b"one")
            (root / "b").write_bytes(b"two")
            original = inventory(root)
            changed = dict(reversed(list(original.items())))
            changed["a"] = {**changed["a"], "allocated_bytes": 901}
            self.assertEqual(state_digest(original, metadata=True), state_digest(changed, metadata=True))
            changed["a"]["mode"] ^= 0o100
            self.assertEqual(state_digest(original, metadata=False), state_digest(changed, metadata=False))
            self.assertNotEqual(state_digest(original, metadata=True), state_digest(changed, metadata=True))

    def test_invalid_utf8_filename_is_distinct(self):
        require_or_skip(self, sys.platform == "linux", "linux", "uses Linux byte filenames and xattrs")
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            raw = root / os.fsdecode(b"\xff")
            raw.write_bytes(b"")
            digest = state_digest(inventory(root), metadata=False)
            raw.rename(root / "\ufffd")
            self.assertNotEqual(digest, state_digest(inventory(root), metadata=False))


class CommandMeasurement(unittest.TestCase):
    def setUp(self):
        require_or_skip(self, sys.platform == "linux", "linux", "requires Linux and GNU Time")
        require_or_skip(self, which("time"), "gnu-time", "requires Linux and GNU Time")

    def test_binary_input_and_nonzero_status(self):
        with tempfile.TemporaryDirectory() as temp:
            env = {"DIRT_LAB_TIME": which("time"), "LC_ALL": "C"}
            timer = Path(temp) / "time.txt"
            raw = bytes(range(256))
            job = measure(env, timer, [sys.executable, "-c",
                          "import sys; sys.stdout.buffer.write(sys.stdin.buffer.read()); sys.exit(3)"],
                          binary=True, input_data=raw, statuses=(3,))
            self.assertEqual((job.stdout, job.status), (raw, 3))

    def test_signal_status(self):
        with tempfile.TemporaryDirectory() as temp:
            job = measure({"DIRT_LAB_TIME": which("time"), "LC_ALL": "C"}, Path(temp) / "time.txt", [
                sys.executable, "-c", "import os, signal; os.kill(os.getpid(), signal.SIGKILL)",
            ], statuses=(128 + signal.SIGKILL,))
            self.assertEqual(job.status, 128 + signal.SIGKILL)


class WorkspaceRelease(unittest.TestCase):
    def test_failed_dirty_capture_preserves_workspace(self):
        with tempfile.TemporaryDirectory() as temp:
            workspace = Path(temp) / "workspace"
            workspace.mkdir()
            part = workspace / "part"
            part.write_bytes(b"dirty")

            def failed_capture(_):
                raise OSError("injected failure")

            with self.assertRaisesRegex(OSError, "injected failure"):
                guarded_release(workspace, b"base", failed_capture)
            self.assertEqual(part.read_bytes(), b"dirty")
