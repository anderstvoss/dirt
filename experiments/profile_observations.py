"""Extra profile observations for the native-fidelity and filesystem cases."""

import errno
import os
import stat

from fixtures import FIXED_MTIME

UNSUPPORTED = (errno.ENOTSUP, errno.ENOSYS)
RESTRICTED = (errno.EPERM, errno.EACCES)


def feature(case, name, attempt, verify, *, extra_errors=()):
    try:
        attempt()
        exact = verify()
    except OSError as error:
        if error.errno in RESTRICTED:
            case.record(name, True, False, "permission restricted")
            return False
        if error.errno not in UNSUPPORTED + extra_errors:
            raise
        exact = False
    case.record(name, True, exact, "exact" if exact else "unsupported source")
    return exact


def reject_rich_fixture(case):
    probe = case.root / "capability-probe"
    probe.write_bytes(b"required metadata")
    hardlink, symlink = case.root / "hardlink", case.root / "symlink"
    tests = [
        feature(case, "per-file mode", lambda: probe.chmod(0o751),
                lambda: stat.S_IMODE(probe.stat().st_mode) == 0o751),
        feature(case, "hardlink", lambda: os.link(probe, hardlink), lambda: probe.samefile(hardlink)),
        feature(case, "symlink", lambda: symlink.symlink_to(probe.name), symlink.is_symlink),
        feature(case, "user xattr", lambda: os.setxattr(probe, "user.dirt", b"required"),
                lambda: os.getxattr(probe, "user.dirt") == b"required"),
    ]
    acl = case.command("required-acl", "setfacl", "-m", f"u:{os.getuid()}:r", str(probe), statuses=(0, 1))
    case.record("POSIX ACL setter status", 0, acl.status, "observed")
    case.expect("reject rich metadata fixture before capture or materialization",
                True, not all(tests) or acl.status != 0, "safe rejection")


def extent_map(path):
    """Read the kernel-reported data ranges without inferring physical allocation."""
    ranges = []
    with path.open("rb") as stream:
        offset = 0
        size = path.stat().st_size
        while offset < size:
            try:
                start = os.lseek(stream.fileno(), offset, os.SEEK_DATA)
                offset = os.lseek(stream.fileno(), start, os.SEEK_HOLE)
            except OSError as error:
                if error.errno == errno.ENXIO:
                    break
                if error.errno in (*UNSUPPORTED, errno.EINVAL):
                    return None
                raise
            ranges.append([start, offset])
    return ranges


def compare_profile_metadata(case, backend, source, restored):
    birth = [
        case.command("birth-time", "stat", "--format=%w", str(root / "note.txt")).stdout.strip()
        for root in (source, restored)
    ]
    match = None if "-" in birth else birth[0] == birth[1]
    case.record(f"{backend} birth time match", True, match,
                "unsupported source" if match is None else "observed" if match else "backend loss")
    original = extent_map(source / "sparse.dat")
    actual = extent_map(restored / "sparse.dat")
    case.record(f"{backend} kernel-reported sparse data ranges", original, actual,
                "unsupported source" if original is None else "destination incompatible" if actual is None
                else "backend loss" if original != actual else "exact")


def check_source_metadata(case, expected):
    actual = expected["note.txt"]["mtime_ns"]
    case.record("source mtime precision", FIXED_MTIME, actual,
                "exact" if actual == FIXED_MTIME else "unsupported source")
    sparse = expected["sparse.dat"]["sparse"]
    case.record("source sparse allocation", True, sparse, "exact" if sparse else "unsupported source")
