"""Rootless coverage for profile plans, teardown, and explicit capability rejection."""

import errno
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from acquisition import name_probes
from fs_profiles import MOUNT, PROFILES, UMOUNT, invoke, mounted_profile, within
from native_lab import git_profile_checkout, init_git
from manifest import inventory
from phase0 import Case
from profile_observations import reject_rich_fixture


class ProfileCLI(unittest.TestCase):
    def test_dry_run_creates_no_files_and_lists_bounded_commands(self):
        runner = Path(__file__).resolve().parents[1] / "run.py"
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder) / "unused root"
            for name, profile in PROFILES.items():
                with self.subTest(profile=name):
                    result = subprocess.run(
                        [sys.executable, str(runner), "--lab-root", str(root), "--fs-profile", name, "--dry-run"],
                        capture_output=True, text=True, check=True,
                    ).stdout
                    self.assertIn(f"truncate -s {profile.size_mib}M", result)
                    self.assertLessEqual(profile.size_mib, 512)
                    self.assertIn("--find --show --nooverlap", result)
                    self.assertIn("--detach", result)
                    self.assertIn(f"{MOUNT} -i --options-source disable -t {name}", result)
                    self.assertIn(f"{UMOUNT} -i", result)
                    self.assertIn("native-fidelity, filesystem", result)
                    self.assertFalse(root.exists())

    def test_commands_keep_terminal_session_in_a_separate_process_group(self):
        session, group = map(int, invoke([
            sys.executable, "-c", "import os; print(os.getsid(0), os.getpgrp())",
        ]).split())
        self.assertEqual(session, os.getsid(0))
        self.assertNotEqual(group, os.getpgrp())

    def test_paths_must_be_inside_the_runner_directory(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder).resolve() / "run"
            root.mkdir()
            target = root.parent / "outside"
            (root / "escape").symlink_to(target)
            for path in (root, target, root / "escape", root / ".." / "outside"):
                with self.subTest(path=path), self.assertRaises(ValueError):
                    within(root, path)


class ProfileLifecycle(unittest.TestCase):
    def setUp(self):
        self.calls = []
        self.image = None
        self.device = "/dev/" + "loop99"
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        self.enterContext(patch("fs_profiles.os.geteuid", return_value=1234))
        self.enterContext(patch("fs_profiles.invoke", side_effect=self.invoke))
        self.failed_command = None

    def invoke(self, argv):
        self.calls.append(argv)
        if self.failed_command and self.failed_command in argv:
            raise subprocess.CalledProcessError(1, argv)
        if "--show" in argv:
            self.image = argv[-1]
            return self.device + "\n"
        if "BACK-FILE" in argv:
            return json.dumps({"loopdevices": [{"back-file": self.image}]})
        return ""

    def test_case_error_unmounts_before_detaching_and_removes_image(self):
        with self.assertRaisesRegex(RuntimeError, "injected case error"):
            with mounted_profile("ext4", self.root) as mounted:
                self.assertEqual(mounted.profile, PROFILES["ext4"])
                self.assertTrue(mounted.lab.is_dir())
                raise RuntimeError("injected case error")
        self.assertIn(UMOUNT, self.calls[-3])
        self.assertEqual(self.calls[-1][-2:], ("--detach", self.device))
        self.assertEqual(list(self.root.iterdir()), [])

    def test_failed_mount_detaches_verified_loop_and_removes_image(self):
        self.failed_command = MOUNT
        with self.assertRaises(subprocess.CalledProcessError), mounted_profile("btrfs", self.root):
            self.fail("mount unexpectedly succeeded")
        self.assertEqual(self.calls[-1][-2:], ("--detach", self.device))
        self.assertEqual(list(self.root.iterdir()), [])

    def test_failed_unmount_keeps_backing_image(self):
        self.failed_command = UMOUNT
        with self.assertRaisesRegex(RuntimeError, "cleanup failed"):
            with mounted_profile("exfat", self.root):
                pass
        self.assertIn(UMOUNT, self.calls[-1])
        self.assertTrue(Path(self.image).is_file())
        with self.assertRaisesRegex(RuntimeError, "earlier profile directory"):
            with mounted_profile("ext4", self.root):
                self.fail("unexpectedly accepted stale profile image")


class ProfileObservations(unittest.TestCase):
    def test_exfat_invalid_byte_name_is_an_explicit_source_rejection(self):
        with tempfile.TemporaryDirectory() as folder:
            row = {"observations": []}
            case = Case(Path(folder), None, 1, row, "exfat")
            touch = Path.touch

            def reject_invalid(path, *args, **kwargs):
                if os.fsencode(path.name) == b"byte-\xff":
                    raise OSError(errno.EOVERFLOW, "synthetic exFAT name rejection")
                return touch(path, *args, **kwargs)

            with patch.object(Path, "touch", reject_invalid):
                name_probes(case, case.root)
            result = row["observations"][-1]
            self.assertEqual(result["property"], "arbitrary filename bytes")
            self.assertEqual(result["classification"], "unsupported source")
            self.assertFalse(result["observed"])

    def test_unsupported_metadata_rejects_rich_fixture(self):
        with tempfile.TemporaryDirectory() as folder:
            row = {"observations": [], "measurements": []}
            case = Case(Path(folder), lambda *args, **kwargs: SimpleNamespace(
                elapsed=0, user=0, system=0, rss=0, status=1,
            ), 1, row, "exfat")
            with patch("profile_observations.os.link", side_effect=OSError(errno.ENOTSUP, "synthetic")), \
                 patch("profile_observations.os.setxattr", side_effect=OSError(errno.ENOTSUP, "synthetic")):
                reject_rich_fixture(case)
            self.assertEqual(row["observations"][-1]["classification"], "safe rejection")
            self.assertTrue(row["observations"][-1]["observed"])

    def test_git_checkout_uses_a_worktree_and_preserves_raw_bytes(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            source = root / "source"
            source.mkdir()
            (source / "note.txt").write_bytes(b"line\r\n")
            (source / ".gitattributes").write_bytes(b"note.txt text eol=lf\n")
            (source / "sparse.dat").touch()

            def invoke(argv, **options):
                result = subprocess.run(
                    argv, capture_output=True, check=True, cwd=options.get("cwd"),
                    input=options.get("input_data"),
                    env={**os.environ, "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": os.devnull},
                )
                return SimpleNamespace(stdout=result.stdout.decode(), status=result.returncode,
                                       elapsed=0, user=0, system=0, rss=0)

            row = {"observations": [], "measurements": [], "limitations": []}
            case = Case(root, invoke, 1, row, "ext4")
            repo = root / "git"
            init_git(case, repo)
            git_profile_checkout(case, repo, source, inventory(source))
            self.assertTrue(row["git_verification"]["payload_equivalent"])
