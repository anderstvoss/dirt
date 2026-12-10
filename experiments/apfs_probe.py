"""Probe two disposable APFS images on a macOS runner."""

import argparse
from pathlib import Path
import plistlib
import subprocess
import sys
import tempfile

import os_probe

DISKUTIL = "/usr/sbin/diskutil"
HDIUTIL = "/usr/bin/hdiutil"


class ImageError(Exception):
    """An image operation failed without a portable numeric errno."""


class CleanupError(Exception):
    """A detach could not be confirmed."""


def command(*args):
    # Tool errors and plist output can contain runner paths. Never log either.
    return subprocess.run(args, capture_output=True, check=False, timeout=75)


def eject(target):
    if command(DISKUTIL, "eject", target).returncode != 0:
        return command(HDIUTIL, "detach", "-force", target).returncode == 0
    return True


def same_path(value, expected):
    return isinstance(value, str) and Path(value).resolve() == expected


def detach_image(image, mount):
    if mount.is_mount():
        if not eject(mount):
            raise CleanupError("detach failed")
        return
    if not image.exists():
        return
    # Handle an attach that allocated a device without mounting a volume.
    # Select only entries associated with the exact runner-created image.
    listing = command(HDIUTIL, "info", "-plist")
    if listing.returncode != 0:
        raise CleanupError("could not confirm detach")
    for attached in plistlib.loads(listing.stdout).get("images", ()):
        if same_path(attached.get("image-path"), image):
            entities = attached.get("system-entities", ())
            devices = [item.get("dev-entry") for item in entities if item.get("dev-entry")]
            if not devices or not eject(devices[0]):
                raise CleanupError("detach failed")


def attach(image, mount, filesystem, modern):
    if modern:
        create = (DISKUTIL, "image", "create", "blank", "--format", "RAW", "--size", "512MiB",
                  "--volumeName", "dirt-probe", "-fs", filesystem, image)
        mount_command = (DISKUTIL, "image", "attach", "--mountPoint", mount, image)
    else:
        create = (HDIUTIL, "create", "-size", "512m", "-fs", filesystem, "-volname", "dirt-probe", image)
        mount_command = (HDIUTIL, "attach", "-nobrowse", "-mountpoint", mount, image)
    if command(*create).returncode != 0 or not image.is_file():
        raise ImageError("create failed")
    if command(*mount_command).returncode != 0 or not mount.is_mount():
        raise ImageError("mount failed")
    info = command(DISKUTIL, "info", "-plist", mount)
    volume = plistlib.loads(info.stdout) if info.returncode == 0 else {}
    size = volume.get("TotalSize", 0)
    if volume.get("FilesystemType") != "apfs" or not 0 < size <= 512 * 1024**2:
        raise ImageError("expected a bounded APFS volume")


def run_image(parent, profile, filesystem, modern):
    # Clean up only known paths. Never recursively remove a mount point.
    work = Path(tempfile.mkdtemp(dir=parent, prefix="dirt-apfs-")).resolve()
    image, mount = work / "probe.dmg", work / "mount"
    mount.mkdir()
    try:
        attach(image, mount, filesystem, modern)
        result = os_probe.probe(mount, profile)
        expected = profile == "apfs-sensitive"
        if result["findings"]["case_pair"].get("distinct") is not expected:
            raise ImageError("image case behavior did not match profile")
        return result
    finally:
        detach_image(image, mount)
        mount.rmdir()
        image.unlink(missing_ok=True)
        work.rmdir()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--scratch", type=Path, required=True)
    parser.add_argument("--output-dir", type=Path, required=True)
    args = parser.parse_args()
    if sys.platform != "darwin":
        parser.error("a macOS runner is required")
    args.output_dir.mkdir(parents=True, exist_ok=True)
    failed = False
    images = (("apfs-sensitive", "Case-sensitive APFS"), ("apfs-insensitive", "APFS"))
    for profile, filesystem in images:
        output = args.output_dir / f"{profile}.json"
        try:
            try:
                result = run_image(args.scratch, profile, filesystem, modern=True)
            except ImageError:
                result = run_image(args.scratch, profile, filesystem, modern=False)
        except (ImageError, CleanupError, OSError, ValueError, plistlib.InvalidFileException, subprocess.TimeoutExpired) as error:
            detail = os_probe.classify(error) if isinstance(error, OSError) else os_probe.finding(os_probe.OBSERVED)
            result = os_probe.report(profile, {"volume": detail | {"completed": False}})
            print(f"{profile} did not complete. See the sanitized artifact.", file=sys.stderr)
            failed = True
        os_probe.write_report(output, result)
    return int(failed)


if __name__ == "__main__":
    raise SystemExit(main())
