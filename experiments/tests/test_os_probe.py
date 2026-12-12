"""Rootless tests for probe classification, disclosure, and image teardown."""

import errno
import json
import os
from pathlib import Path, PureWindowsPath
import struct
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import MagicMock, patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

import apfs_probe
import os_probe


def winerror(code):
    error = OSError(errno.EINVAL, "synthetic error")
    error.winerror = code
    return error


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
        self.assertEqual(os_probe.classify(error)["classification"], os_probe.PATH_API)
        self.assertEqual(os_probe.classify(UnicodeError("private")), os_probe.finding(os_probe.UNSUPPORTED))

    def test_winerror_path_boundary_classification(self):
        for code in (3, 123, 206):
            with self.subTest(code=code):
                self.assertEqual(os_probe.classify(winerror(code), directory_length=True),
                                 os_probe.finding(os_probe.PATH_API, errno=errno.EINVAL, winerror=code))
        error = FileNotFoundError(errno.ENOENT, "synthetic missing path")
        error.winerror = 3
        self.assertEqual(os_probe.classify(error)["classification"], os_probe.OBSERVED)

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
                report | {"findings": {"probe": {"entry_spelling": "/fixture/private-location"}}},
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

    def test_boundary_returns_highest_success(self):
        self.assertEqual(os_probe.boundary(0, 513, lambda size: size <= 255), 255)
        self.assertEqual(os_probe.boundary(0, 513, lambda _: True), 512)

    def test_boundary_retains_the_rejection_without_repeating_the_call(self):
        checked = {8}
        failure = os_probe.finding(os_probe.PATH_API, winerror=123)

        def rejection(size):
            self.assertNotIn(size, checked)
            checked.add(size)
            return failure if size > 5 else None

        self.assertEqual(os_probe.length_boundary(8, rejection, failure), (5, failure))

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


class TimestampTests(unittest.TestCase):
    def test_darwin_birth_time_records_float_limit_and_native_nanoseconds(self):
        def getattrlist(path, attrs, response, size, options):
            self.assertIn(b"file-", path)
            self.assertEqual(struct.unpack("=HH5I", attrs), (5, 0, 0x200, 0, 0, 0, 0))
            self.assertEqual((size, options), (20, 0))
            response.raw = struct.pack("=Iqq", size, 1_700_000_000, 123_456_789)
            return 0

        kernel = SimpleNamespace(getattrlist=MagicMock(side_effect=getattrlist))
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            with patch.object(os_probe.sys, "platform", "darwin"), patch.object(
                os_probe.ctypes, "CDLL", return_value=kernel,
            ), patch.object(Path, "stat", return_value=SimpleNamespace(st_birthtime=1_700_000_000.123456789)):
                result = os_probe.birth_time(root)
        self.assertEqual(result["samples"], 32)
        self.assertEqual(result["max_observed_fraction_digits"], 9)
        self.assertEqual(result["getattrlist"], {"samples": 32, "max_observed_fraction_digits": 9})
        self.assertEqual(result["stat_float"], {"samples": 32, "max_observed_fraction_digits": 6,
                                               "max_float_ulp_ns": 239, "rounded_to_us": True})

    def test_integer_birth_time_takes_precedence_over_float(self):
        info = SimpleNamespace(st_birthtime=1_700_000_000.123, st_birthtime_ns=1_700_000_000_123_456_700)
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            with patch.object(os_probe.sys, "platform", "win32"), patch.object(Path, "stat", return_value=info):
                result = os_probe.birth_time(root)
        self.assertEqual(result["stat_ns"], {"samples": 32, "max_observed_fraction_digits": 7})
        self.assertNotIn("stat_float", result)

    def test_mtime_reports_samples_and_observed_fraction_digits(self):
        timestamps = SimpleNamespace()

        def utime(_path, *, ns):
            timestamps.st_mtime_ns = ns[1] // 100 * 100

        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            with patch.object(os_probe.os, "utime", side_effect=utime), patch.object(
                Path, "stat", return_value=timestamps,
            ):
                result = os_probe.mtime(root)
        self.assertEqual(result, os_probe.finding(os_probe.OBSERVED, samples=46, exact_samples=9,
                                                  smallest_observed_step_ns=100, max_observed_fraction_digits=7))


class WindowsPathTests(unittest.TestCase):
    def test_registry_flag_is_read_only(self):
        registry = MagicMock(HKEY_LOCAL_MACHINE=17, REG_DWORD=4)
        registry.QueryValueEx.return_value = (1, registry.REG_DWORD)
        with patch.dict(sys.modules, winreg=registry):
            result = os_probe.windows_long_paths()
        self.assertTrue(result["enabled"])
        registry.OpenKey.assert_called_once_with(17, r"SYSTEM\CurrentControlSet\Control\FileSystem")
        registry.QueryValueEx.assert_called_once_with(registry.OpenKey.return_value.__enter__.return_value,
                                                      "LongPathsEnabled")

    def test_plain_and_extended_limits_with_winerror_123(self):
        root = PureWindowsPath(r"C:\fixture")
        created = set()
        prefix = "\\\\?\\"

        def mkdir(path):
            extended = path.startswith(prefix)
            visible = path.removeprefix(prefix)
            component_limit = 255 if extended else 125
            path_limit = 600 if extended else 259
            if len(visible.rsplit("\\", 1)[-1]) > component_limit or len(visible) > path_limit:
                raise winerror(123)
            created.add(path)

        with patch.object(os_probe.os, "name", "nt"), patch.object(
            os_probe.os, "mkdir", side_effect=mkdir,
        ), patch.object(os_probe.os, "rmdir", side_effect=created.remove):
            components = os_probe.length_results(os_probe.component_length, root)
            paths = os_probe.length_results(os_probe.path_length, root)
        self.assertFalse(created)
        self.assertEqual(components["plain"]["ascii_component"], 125)
        self.assertEqual(components["extended"]["ascii_component"], 255)
        self.assertEqual(paths["plain"]["absolute_path_units"], 259)
        self.assertEqual(paths["extended"]["absolute_path_units"], 600)
        self.assertEqual(paths["plain"]["next_rejection"]["classification"], os_probe.PATH_API)

    def test_extended_paths_preserve_synthetic_trailing_characters(self):
        path = PureWindowsPath("C:/fixture/trail ")
        self.assertEqual(os_probe.extended_windows_path(path), "\\\\?\\C:\\fixture\\trail ")
        with self.assertRaises(ValueError):
            os_probe.extended_windows_path(PureWindowsPath("C:relative"))

    def test_extended_prefix_counts_toward_the_python_path_limit(self):
        plain = "C:\\" + "x" * (os_probe.WINDOWS_PATH_UNITS - 6) + "🧪"
        extended = os_probe.extended_windows_path(plain)
        self.assertEqual(os_probe.utf16_units(plain), os_probe.WINDOWS_PATH_UNITS - 1)
        with patch.object(os_probe.os, "name", "nt"), patch.object(os_probe.os, "mkdir") as mkdir:
            result = os_probe.directory_rejection(extended)
        mkdir.assert_not_called()
        self.assertEqual(result, os_probe.finding(os_probe.PATH_API, python_path_limit=True))

    def test_reserved_directory_listing_does_not_imply_plain_open(self):
        real_rmdir = os.rmdir

        def open_identity(path):
            if path.startswith("EXT:"):
                return 1, False, b"synthetic file identity"
            return 2, True, None

        def rmdir(path):
            if path.endswith("CON") and not path.startswith("EXT:"):
                raise winerror(5)
            real_rmdir(path.removeprefix("EXT:"))

        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            with patch.object(os_probe, "extended_windows_path", side_effect=lambda path: f"EXT:{path}"), patch.object(
                os_probe, "windows_open_identity", side_effect=open_identity,
            ), patch.object(os_probe.os, "rmdir", side_effect=rmdir):
                result = os_probe.windows_reserved_case(root, "CON")
        self.assertEqual(result["classification"], os_probe.OBSERVED)
        self.assertTrue(result["entry_exists"])
        self.assertEqual(result["entry_spelling"], "CON")
        self.assertTrue(result["plain_open"]["device"])
        self.assertFalse(result["plain_open"]["reaches_entry"])
        self.assertTrue(result["extended_open"]["reaches_entry"])
        self.assertFalse(result["plain_delete"]["removed"])
        self.assertTrue(result["extended_delete"]["removed"])
        self.assertNotIn("synthetic file identity", json.dumps(result))

    def test_reserved_names_use_neutral_parent_components(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            with patch.object(os_probe.os, "name", "nt"), patch.object(
                os_probe, "windows_reserved_case", return_value=os_probe.finding(os_probe.OBSERVED),
            ) as probe_case:
                result = os_probe.reserved_names(root)
            self.assertTrue(result["cases"]["slash"]["separator"])
            self.assertTrue(result["cases"]["backslash"]["separator"])
            probe_case.assert_any_call(root / "case-con", "CON")
            probe_case.assert_any_call(root / "case-nul", "NUL.txt")
            probe_case.assert_any_call(root / "case-aux", "AUX")

    def test_trailing_dot_and_space_record_sanitized_actual_spelling(self):
        real_mkdir, real_rmdir = os.mkdir, os.rmdir
        with tempfile.TemporaryDirectory() as folder:
            parent = Path(folder)
            for name in ("trail.", "trail "):
                with self.subTest(name=name):
                    root = parent / ("dot" if name.endswith(".") else "space")
                    root.mkdir()
                    with patch.object(os_probe, "extended_windows_path", side_effect=lambda path: f"EXT:{path}"), patch.object(
                        os_probe, "windows_open_identity", return_value=(1, False, b"synthetic identity"),
                    ), patch.object(os_probe.os, "mkdir", side_effect=lambda path, *args: real_mkdir(
                        str(path).rstrip(". "), *args,
                    )), patch.object(
                        os_probe.os, "rmdir", side_effect=lambda path: real_rmdir(path.removeprefix("EXT:").rstrip(". ")),
                    ):
                        result = os_probe.windows_reserved_case(root, name)
                    self.assertEqual(result["classification"], os_probe.OBSERVED)
                    self.assertEqual(result["requested_spelling"], name)
                    self.assertEqual(result["entry_spelling"], "trail")

    def test_git_short_alias_records_the_resolved_spelling(self):
        def collision(root, first, _requested):
            (root / first).mkdir()
            return os_probe.finding(os_probe.OBSERVED, distinct=False, first_spelling=True)

        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            with patch.object(os_probe.os, "name", "nt"), patch.object(
                os_probe, "pair", side_effect=collision,
            ), patch.object(os_probe, "extended_windows_path", side_effect=lambda path: f"EXT:{path}"), patch.object(
                os_probe, "windows_open_identity", return_value=(1, False, b"synthetic identity"),
            ):
                result = os_probe.git_name_pair(root, ".git", "git~1")
        self.assertEqual(result["requested_spelling"], "git~1")
        self.assertFalse(result["entry_exists"])
        self.assertTrue(result["extended_open"]["reaches_entry"])
        self.assertEqual(result["resolved_spelling"], ".git")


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
