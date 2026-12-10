"""Rootless tests for probe classification, disclosure, and image teardown."""

import errno
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

import apfs_probe
import os_probe


class ClassificationTests(unittest.TestCase):
    def test_posix_errno_and_permission(self):
        self.assertEqual(os_probe.classify(PermissionError(errno.EACCES, "private"))["classification"],
                         os_probe.RESTRICTED)
        self.assertEqual(os_probe.classify(OSError(errno.ENOTSUP, "private"))["classification"],
                         os_probe.UNSUPPORTED)
        self.assertEqual(os_probe.classify(FileExistsError(errno.EEXIST, "private"))["classification"],
                         os_probe.OBSERVED)

    def test_winerror_and_unicode(self):
        error = OSError(errno.EINVAL, "private")
        error.winerror = 1314
        self.assertEqual(os_probe.classify(error)["classification"], os_probe.RESTRICTED)
        error.winerror = 206
        self.assertEqual(os_probe.classify(error)["classification"], os_probe.UNSUPPORTED)
        self.assertEqual(os_probe.classify(UnicodeError("private")), os_probe.finding(os_probe.UNSUPPORTED))

    def test_error_disclosure_has_numeric_codes_only(self):
        error = PermissionError(errno.EPERM, "synthetic-runner-name", "/fixture/private-location")
        error.winerror = 5
        self.assertEqual(os_probe.classify(error), os_probe.finding(os_probe.RESTRICTED, errno=errno.EPERM,
                                                                   winerror=5))

    def test_writer_rejects_freeform_values_and_metadata(self):
        with tempfile.TemporaryDirectory() as folder:
            output = Path(folder) / "report.json"
            report = os_probe.report("local-smoke", {"probe": os_probe.finding(os_probe.OBSERVED)})
            for report_with_extra in (
                report | {"hostname": "synthetic-runner"},
                report | {"profile": "/fixture/private-location"},
                report | {"machine": "synthetic-machine"},
                report | {"findings": {"probe": {"message": "/fixture/private-location"}}},
                report | {"findings": {"probe": {"classification": "unrecognized"}}},
            ):
                with self.subTest(report=report_with_extra), self.assertRaises(ValueError):
                    os_probe.write_report(output, report_with_extra)
            self.assertFalse(output.exists())

    def test_output_contains_only_sanitized_os_and_versions(self):
        with tempfile.TemporaryDirectory() as folder:
            output = Path(folder) / "report.json"
            with patch.object(os_probe.platform, "release", return_value="6.12.71-synthetic-host"), patch.object(
                os_probe.platform, "machine", return_value="synthetic-host"
            ):
                report = os_probe.report("local-smoke", {"probe": os_probe.finding(os_probe.EXACT, matching=True)})
            os_probe.write_report(output, report)
            data = output.read_text(encoding="utf-8")
            self.assertNotIn("synthetic-host", data)
            self.assertNotIn(folder, data)
            self.assertEqual(json.loads(data)["findings"]["probe"]["classification"], "exact")

    def test_no_following_reserved_device_names(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            with patch.object(os_probe.os, "name", "nt"), patch.object(
                os_probe.os, "mkdir", wraps=os.mkdir
            ) as mkdir:
                observations = os_probe.reserved_names(root)
            self.assertTrue(observations["cases"]["backslash"]["separator"])
            self.assertTrue(observations["cases"]["slash"]["separator"])
            self.assertTrue(any(str(call.args[0]).endswith(os.sep + "CON") for call in mkdir.call_args_list))

    def test_boundary_returns_highest_success(self):
        self.assertEqual(os_probe.boundary(0, 513, lambda size: size <= 255), 255)
        self.assertEqual(os_probe.boundary(0, 513, lambda _: True), 512)

    def test_probe_uses_only_disposable_directories(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            sentinel = root / "enduring-fixture"
            sentinel.write_bytes(b"leave in place")
            with patch.object(
                os_probe, "hardlink", side_effect=subprocess.TimeoutExpired(["path-from-host"], 1)
            ):
                report = os_probe.probe(root, "local-smoke")
            self.assertEqual(report["findings"]["hardlink"], os_probe.finding(os_probe.OBSERVED, tool_timeout=True))
            self.assertEqual(list(root.iterdir()), [sentinel])
            self.assertEqual(sentinel.read_bytes(), b"leave in place")


class ImageCleanupTests(unittest.TestCase):
    def test_cleanup_runs_after_probe_failure(self):
        with tempfile.TemporaryDirectory() as folder:
            parent = Path(folder)
            attached = set()

            def attach(image, mount, *_):
                image.touch()
                attached.add((image, mount))

            def detach(image, mount):
                self.assertTrue(image.is_file())
                self.assertTrue(mount.is_dir())
                attached.remove((image, mount))

            with patch.object(apfs_probe, "attach", side_effect=attach), patch.object(
                apfs_probe, "detach_image", side_effect=detach
            ), patch.object(os_probe, "probe", side_effect=PermissionError), self.assertRaises(PermissionError):
                apfs_probe.run_image(parent, "apfs-sensitive", "Case-sensitive APFS", modern=False)
            self.assertFalse(attached)
            self.assertEqual(list(parent.iterdir()), [])

    def test_detach_failure_preserves_associated_image(self):
        with tempfile.TemporaryDirectory() as folder:
            parent = Path(folder)

            def attach(image, *_):
                image.touch()

            result = os_probe.report("apfs-insensitive", {"case_pair": os_probe.finding(os_probe.OBSERVED, distinct=False)})
            with patch.object(apfs_probe, "attach", side_effect=attach), patch.object(
                apfs_probe, "detach_image", side_effect=apfs_probe.CleanupError
            ), patch.object(os_probe, "probe", return_value=result), self.assertRaises(apfs_probe.CleanupError):
                apfs_probe.run_image(parent, "apfs-insensitive", "APFS", modern=True)
            self.assertEqual(len(list(parent.glob("*/probe.dmg"))), 1)
