"""Collect portable filesystem observations from fresh, disposable fixtures."""

import argparse
import ctypes
import errno
import json
import os
import platform
from pathlib import Path
import re
import stat
import subprocess
import sys
import tempfile

EXACT = "exact"
OBSERVED = "observed"
UNSUPPORTED = "unsupported source"
RESTRICTED = "permission restricted"
STATUSES = (EXACT, OBSERVED, UNSUPPORTED, RESTRICTED)
PROFILES = ("local-smoke", "apfs-sensitive", "apfs-insensitive", "ntfs-system", "ntfs-vhdx", "refs-dev-drive")
MACHINES = {"AMD64": "x86_64", "x86_64": "x86_64", "ARM64": "arm64", "aarch64": "arm64", "arm64": "arm64"}
FIXTURE = b"dirt filesystem probe\n"


def finding(status, **observations):
    """Only numeric values, flags and nested fixed-key findings leave the probe."""
    if status not in STATUSES:
        raise ValueError("unknown classification")
    return {"classification": status, **observations}


def classify(error):
    """Discard exception text, filenames and subprocess arguments."""
    if isinstance(error, (UnicodeError, NotImplementedError)):
        return finding(UNSUPPORTED)
    values = {}
    if (code := error.errno) is not None:
        values["errno"] = code
    if (code := getattr(error, "winerror", None)) is not None:
        values["winerror"] = code
        if code in (5, 65, 1314):
            return finding(RESTRICTED, **values)
        if code in (1, 50, 123, 206):
            return finding(UNSUPPORTED, **values)
    if isinstance(error, PermissionError) or error.errno in (errno.EACCES, errno.EPERM, errno.EROFS):
        return finding(RESTRICTED, **values)
    if error.errno in (errno.ENOSYS, errno.ENOTSUP, errno.EINVAL, errno.EILSEQ, errno.ENAMETOOLONG):
        return finding(UNSUPPORTED, **values)
    return finding(OBSERVED, **values)


def invoke(command):
    return subprocess.run(command, capture_output=True, check=False, timeout=25)


def pair(root, first, second):
    (root / first).mkdir()
    try:
        (root / second).mkdir()
    except FileExistsError:
        return finding(OBSERVED, distinct=False, first_spelling=first in os.listdir(root))
    names = set(os.listdir(root))
    exact = first in names and second in names
    return finding(EXACT if exact else OBSERVED, distinct=True, exact_spellings=exact)


def byte_names(root):
    if os.name == "nt":
        # Never use the POSIX bytes API on Windows. Its native API takes UTF-16.
        name = "dirt-\ud800"
        (root / name).mkdir()
        exact = name in os.listdir(root)
    else:
        name = b"dirt-\xff"
        os.mkdir(os.path.join(os.fsencode(root), name))
        exact = name in os.listdir(os.fsencode(root))
    return finding(EXACT if exact else OBSERVED, round_trips=exact)


def reserved_names(root):
    # Use directory-only APIs for DOS device spellings, without opening a file.
    cases = {
        "con": "CON", "nul": "NUL.txt", "printer": "LPT1",
        "serial": "COM1", "aux": "AUX", "printer_console": "PRN",
        "superscript_device": "COM¹", "trailing_dot": "trail.",
        "trailing_space": "trail ", "colon": "a:b", "asterisk": "a*b",
        "question": "a?b", "quote": 'a"b', "less_than": "a<b",
        "greater_than": "a>b", "pipe": "a|b", "control": "a\x01b",
        "backslash": "a\\b",
    }
    results = {}
    for label, name in cases.items():
        # Slash is a separator on all platforms; backslash is a separator on
        # Windows. Neither is safe to put through a single-component Win32 test.
        if label == "backslash" and os.name == "nt":
            results[label] = finding(UNSUPPORTED, separator=True)
            continue
        directory = root / label
        directory.mkdir()
        try:
            # joinpath interprets a drive-relative component like 'a:b' on
            # Windows. An absolute prefix keeps it inside this directory.
            os.mkdir(os.fspath(directory) + os.sep + name)
            exact = name in os.listdir(directory)
            results[label] = finding(EXACT if exact else OBSERVED, exact_spelling=exact)
        except (OSError, UnicodeError) as error:
            results[label] = classify(error)
    results["slash"] = finding(UNSUPPORTED, separator=True)
    return finding(OBSERVED, cases=results)


def git_names(root):
    results = {}
    tests = {
        "case": (".git", ".GIT"),
        "trailing_dot": (".git", ".git."),
        "short_alias": (".git", "git~1"),
        "attributes": (".gitattributes", ".GITATTRIBUTES"),
        "ignore": (".gitignore", ".GITIGNORE"),
        "modules": (".gitmodules", ".GITMODULES"),
    }
    for label, names in tests.items():
        directory = root / label
        directory.mkdir()
        try:
            results[label] = pair(directory, *names)
        except (OSError, UnicodeError) as error:
            results[label] = classify(error)
    return finding(OBSERVED, cases=results)


def try_directory(path):
    try:
        path.mkdir()
    except OSError as error:
        # ERROR_PATH_NOT_FOUND can be the Win32 length result even with a known parent.
        if error.errno == errno.ENAMETOOLONG or getattr(error, "winerror", None) in (3, 206):
            return False
        raise
    path.rmdir()
    return True


def boundary(low, high, accepted):
    """Find the last admitted size in a bounded range of ASCII names."""
    while high - low > 1:
        candidate = (low + high) // 2
        if accepted(candidate):
            low = candidate
        else:
            high = candidate
    return low


def component_length(root):
    cap = 512
    length = boundary(0, cap + 1, lambda size: try_directory(root / ("x" * size)))
    return finding(OBSERVED, ascii_component=length, capped=length == cap)


def path_length(root):
    cap = 32767 if os.name == "nt" else 8192
    parents = []
    path = os.fspath(root)
    length = len(path.encode("utf-16-le", errors="surrogatepass")) // 2 if os.name == "nt" else len(os.fsencode(path))
    try:
        while length < cap:
            step = min(120, cap - length - 1)
            if step < 1:
                return finding(OBSERVED, absolute_path_units=length, capped=True)
            if not try_directory(root / ("p" * step)):
                last = boundary(0, step, lambda size: try_directory(root / ("p" * size)))
                return finding(OBSERVED, absolute_path_units=length + (last + 1 if last else 0), capped=False)
            root /= "p" * step
            root.mkdir()
            parents.append(root)
            length += step + 1
        return finding(OBSERVED, absolute_path_units=length, capped=True)
    finally:
        for directory in reversed(parents):
            directory.rmdir()


def hardlink(root):
    source, link = root / "source", root / "alias"
    source.write_bytes(FIXTURE)
    os.link(source, link)
    same_file = source.samefile(link)
    shared_update = False
    if same_file:
        source.write_bytes(FIXTURE[::-1])
        shared_update = link.read_bytes() == FIXTURE[::-1]
    return finding(EXACT if shared_update else OBSERVED, same_file=same_file, shared_update=shared_update)


def privilege_context():
    if os.name != "nt":
        return {"effective_root": os.geteuid() == 0}
    import winreg

    context = {"administrator_token": bool(ctypes.windll.shell32.IsUserAnAdmin())}
    try:
        with winreg.OpenKey(winreg.HKEY_LOCAL_MACHINE, r"SOFTWARE\Microsoft\Windows\CurrentVersion\AppModelUnlock") as key:
            context["developer_mode"] = winreg.QueryValueEx(key, "AllowDevelopmentWithoutDevLicense")[0] == 1
    except FileNotFoundError:
        context["developer_mode"] = False
    except OSError:
        pass
    try:
        privileges = invoke(["whoami.exe", "/priv", "/fo", "csv", "/nh"])
        if privileges.returncode == 0:
            context["token_lists_symlink_privilege"] = b"SeCreateSymbolicLinkPrivilege" in privileges.stdout
    except (OSError, subprocess.TimeoutExpired):
        pass
    return context


def symlink(root):
    link = root / "link"
    context = privilege_context()
    try:
        os.symlink("absent", link)
        exact = link.is_symlink() and os.readlink(link) == "absent"
    except (OSError, NotImplementedError) as error:
        return classify(error) | context
    return finding(EXACT if exact else OBSERVED, dangling_target_round_trips=exact, **context)


def mtime(root):
    path = root / "file"
    path.write_bytes(FIXTURE)
    base = 1_700_000_000_000_000_000
    offsets = (0, 1, 9, 10, 99, 100, 999, 1000, 10_000, 100_000, 1_000_000, 10_000_000, 1_000_000_000)
    observed = []
    for offset in offsets:
        requested = base + offset
        os.utime(path, ns=(base, requested))
        observed.append(path.stat().st_mtime_ns - base)
    steps = [b - a for a, b in zip(observed, observed[1:]) if b > a]
    exact = tuple(observed) == offsets
    return finding(EXACT if exact else OBSERVED, exact_samples=sum(a == b for a, b in zip(offsets, observed)),
                   samples=len(offsets), smallest_observed_step_ns=min(steps, default=0))


def birth_time(root):
    fraction_digits = []
    for i in range(4):
        path = root / f"file-{i}"
        path.write_bytes(FIXTURE)
        timestamp = getattr(path.stat(), "st_birthtime_ns", None)
        if timestamp is None and sys.platform == "linux":
            try:
                birth = invoke(["stat", "--printf=%w", "--", path])
            except FileNotFoundError:
                return finding(UNSUPPORTED)
            # GNU stat exposes statx birth time. Only retain the number of
            # observed fractional digits, never the timestamp itself.
            match = re.search(rb"\.([0-9]{9}) ", birth.stdout)
            if birth.returncode or match is None:
                return finding(UNSUPPORTED)
            fraction_digits.append(len(match[1].rstrip(b"0")))
        elif timestamp is None:
            return finding(UNSUPPORTED)
        else:
            fraction_digits.append(len(f"{timestamp % 1_000_000_000:09}".rstrip("0")))
    return finding(OBSERVED, samples=len(fraction_digits), max_observed_fraction_digits=max(fraction_digits))


def mode_bits(root):
    path = root / "file"
    path.write_bytes(FIXTURE)
    try:
        os.chmod(path, 0o400)
        read_only = stat.S_IMODE(path.stat().st_mode)
        os.chmod(path, 0o700)
        executable = stat.S_IMODE(path.stat().st_mode)
    finally:
        os.chmod(path, 0o600)
    exact = (read_only, executable) == (0o400, 0o700)
    return finding(EXACT if exact else OBSERVED, read_only_mode=read_only, executable_mode=executable)


def mac_xattrs(root):
    if sys.platform != "darwin":
        return finding(UNSUPPORTED)
    path = root / "file"
    path.write_bytes(FIXTURE)
    name = "com.dirt.probe"
    tool = "/usr/bin/xattr"
    written = invoke([tool, "-w", "-x", name, FIXTURE.hex(), path])
    if written.returncode:
        return finding(OBSERVED, tool_exit=written.returncode)
    read_back = invoke([tool, "-p", "-x", name, path])
    listing = invoke([tool, path])
    if read_back.returncode or listing.returncode:
        return finding(OBSERVED, tool_exit=read_back.returncode or listing.returncode)
    exact = (b"".join(read_back.stdout.split()).lower() == FIXTURE.hex().encode()
             and name.encode() in listing.stdout.splitlines())
    return finding(EXACT if exact else OBSERVED, round_trips=exact)


def windows_streams(root):
    if os.name != "nt":
        return finding(UNSUPPORTED)
    path = root / "file"
    path.write_bytes(b"base")
    stream = Path(f"{path}:dirt-probe")
    stream.write_bytes(FIXTURE)
    independent = path.read_bytes() == b"base" and stream.read_bytes() == FIXTURE
    return finding(EXACT if independent else OBSERVED, independent_stream=independent)


def windows_allocated(path):
    from ctypes import wintypes

    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    native = kernel.GetCompressedFileSizeW
    native.argtypes = (wintypes.LPCWSTR, ctypes.POINTER(wintypes.DWORD))
    native.restype = wintypes.DWORD
    high = wintypes.DWORD()
    ctypes.set_last_error(0)
    low = native(str(path), ctypes.byref(high))
    if low == 0xFFFFFFFF and ctypes.get_last_error():
        raise ctypes.WinError(ctypes.get_last_error())
    return (high.value << 32) | low


def sparse(root):
    path = root / "file"
    path.touch()
    if os.name == "nt":
        command = invoke(["fsutil.exe", "sparse", "setflag", path])
        if command.returncode:
            return finding(OBSERVED, tool_exit=command.returncode)
    with path.open("r+b") as handle:
        handle.seek(1024 * 1024)
        handle.write(FIXTURE)
        handle.flush()
        os.fsync(handle.fileno())
        handle.seek(0)
        zero_prefix = handle.read(64) == bytes(64)
    info = path.stat()
    allocated = windows_allocated(path) if os.name == "nt" else info.st_blocks * 512
    return finding(OBSERVED, logical_bytes=info.st_size, allocated_bytes=allocated,
                   reduced_allocation=allocated < info.st_size, zero_prefix=zero_prefix)


def probe(parent, profile):
    def run(test):
        try:
            with tempfile.TemporaryDirectory(dir=parent, prefix="dirt-probe-") as work:
                return test(Path(work))
        except (OSError, NotImplementedError, UnicodeError) as error:
            return classify(error)
        except subprocess.TimeoutExpired:
            return finding(OBSERVED, tool_timeout=True)

    tests = {
        "case_pair": lambda root: pair(root, "dirt-case", "DIRT-CASE"),
        "normalization_pair": lambda root: pair(root, "caf\u00e9", "cafe\u0301"),
        "invalid_utf16" if os.name == "nt" else "invalid_utf8": byte_names,
        "reserved_names": reserved_names, "git_names": git_names,
        "component_length": component_length, "path_length": path_length,
        "hardlink": hardlink, "symlink": symlink, "mtime": mtime, "birth_time": birth_time,
        "mode_bits": mode_bits, "mac_xattrs": mac_xattrs, "windows_streams": windows_streams, "sparse": sparse,
    }
    parent = Path(parent or tempfile.gettempdir()).absolute()
    # Use one private root so pair comparisons enumerate only synthetic entries.
    with tempfile.TemporaryDirectory(dir=parent, prefix="dirt-volume-") as work:
        parent = Path(work)
        return report(profile, {name: run(test) for name, test in tests.items()})


def report(profile, findings):
    operating_system = {"darwin": "macos", "win32": "windows", "linux": "linux"}.get(sys.platform, "other")
    version_text = platform.mac_ver()[0] if sys.platform == "darwin" else platform.release()
    version = re.match(r"[0-9]+(?:\.[0-9]+){0,3}", version_text)
    if sys.platform == "win32":
        version_parts = list(sys.getwindowsversion()[:3])
    else:
        version_parts = [int(part) for part in version.group().split(".")] if version else []
    return {
        "schema": 1, "profile": profile, "os": operating_system,
        "os_version": version_parts, "machine": MACHINES.get(platform.machine(), "other"),
        "python": list(sys.version_info[:3]), "findings": findings,
    }


def validate_observations(data):
    for key, value in data.items():
        if re.fullmatch(r"[a-z0-9_]+", key) is None:
            raise ValueError("unexpected evidence key")
        if isinstance(value, dict):
            validate_observations(value)
        elif isinstance(value, (int, bool)):
            continue
        elif key != "classification" or value not in STATUSES:
            raise ValueError("evidence details must contain only measurements and classifications")


def write_report(output, result):
    # Top-level metadata comes from a fixed vocabulary or numeric version tuples.
    if result.keys() != {"schema", "profile", "os", "os_version", "machine", "python", "findings"} or result["schema"] != 1:
        raise ValueError("unexpected report schema")
    if result["profile"] not in PROFILES or result["os"] not in ("macos", "windows", "linux", "other"):
        raise ValueError("unexpected profile or operating system")
    if result["machine"] not in (*MACHINES.values(), "other"):
        raise ValueError("unexpected architecture")
    if any(type(part) is not int for key in ("os_version", "python") for part in result[key]):
        raise ValueError("version fields must be numeric")
    validate_observations(result["findings"])
    output.write_text(json.dumps(result, indent=2, sort_keys=True, ensure_ascii=True) + "\n", encoding="utf-8")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mount", type=Path, help="parent for a newly created disposable directory")
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--profile", choices=PROFILES, default="local-smoke")
    parser.add_argument("--unavailable", choices=(RESTRICTED, UNSUPPORTED))
    args = parser.parse_args()
    try:
        if args.unavailable:
            result = report(args.profile, {"volume": finding(args.unavailable)})
        else:
            result = probe(args.mount, args.profile)
        write_report(args.output, result)
    except OSError as error:
        try:
            write_report(args.output, report(args.profile, {"volume": classify(error)}))
        except OSError:
            print("Could not write the sanitized probe report.", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
