"""Collect portable filesystem observations from fresh, disposable fixtures."""

import argparse
import ctypes
import errno
import json
import math
import ntpath
import os
import platform
from pathlib import Path
import re
import stat
import struct
import subprocess
import sys
import tempfile

EXACT = "exact"
OBSERVED = "observed"
UNSUPPORTED = "unsupported source"
RESTRICTED = "permission restricted"
PATH_API = "path API rejection"
STATUSES = (EXACT, OBSERVED, UNSUPPORTED, RESTRICTED, PATH_API)
PROFILES = ("local-smoke", "apfs-sensitive", "apfs-insensitive", "ntfs-system", "ntfs-vhdx", "refs-dev-drive")
MACHINES = {"AMD64": "x86_64", "x86_64": "x86_64", "ARM64": "arm64", "aarch64": "arm64", "arm64": "arm64"}
FIXTURE = b"dirt filesystem probe\n"
NANOSECONDS = 1_000_000_000
TIMESTAMP_SAMPLES = 32
RESERVED_NAMES = {
    "con": "CON", "nul": "NUL.txt", "printer": "LPT1",
    "serial": "COM1", "aux": "AUX", "printer_console": "PRN",
    "superscript_device": "COM¹", "trailing_dot": "trail.",
    "trailing_space": "trail ", "colon": "a:b", "asterisk": "a*b",
    "question": "a?b", "quote": 'a"b', "less_than": "a<b",
    "greater_than": "a>b", "pipe": "a|b", "control": "a\x01b",
    "backslash": "a\\b", "slash": "/",
}
GIT_NAMES = {
    "case": (".git", ".GIT"),
    "trailing_dot": (".git", ".git."),
    "short_alias": (".git", "git~1"),
    "attributes": (".gitattributes", ".GITATTRIBUTES"),
    "ignore": (".gitignore", ".GITIGNORE"),
    "modules": (".gitmodules", ".GITMODULES"),
}
FIXTURE_SPELLINGS = {*RESERVED_NAMES.values(), "trail", *(name for pair in GIT_NAMES.values() for name in pair)}
SPELLING_FIELDS = ("requested_spelling", "entry_spelling", "resolved_spelling")
WINDOWS_PATH_ERRORS = (3, 123, 206)
WINDOWS_PATH_UNITS = 32767
EXTENDED_PREFIX = "\\\\?\\"


def finding(status, **observations):
    """Build a finding for the sanitized report."""
    if status not in STATUSES:
        raise ValueError("unknown classification")
    return {"classification": status, **observations}


def classify(error, *, directory_length=False):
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
        if code in (123, 206) or (directory_length and code == 3):
            return finding(PATH_API, **values)
        if code in (1, 50):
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


def extended_windows_path(path):
    path = os.fspath(path)
    drive, tail = ntpath.splitdrive(path)
    if not re.fullmatch(r"[A-Za-z]:", drive) or not tail.startswith("\\"):
        raise ValueError("probe requires an absolute drive-letter path")
    return EXTENDED_PREFIX + path


def windows_open_identity(path):
    """Open for metadata only. File IDs and volume serials stay in memory."""
    from ctypes import wintypes

    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    create = kernel.CreateFileW
    create.argtypes = (wintypes.LPCWSTR, wintypes.DWORD, wintypes.DWORD, ctypes.c_void_p,
                       wintypes.DWORD, wintypes.DWORD, wintypes.HANDLE)
    create.restype = wintypes.HANDLE
    get_type = kernel.GetFileType
    get_type.argtypes = (wintypes.HANDLE,)
    get_type.restype = wintypes.DWORD
    get_id = kernel.GetFileInformationByHandleEx
    get_id.argtypes = (wintypes.HANDLE, ctypes.c_int, ctypes.c_void_p, wintypes.DWORD)
    get_id.restype = wintypes.BOOL
    close = kernel.CloseHandle
    close.argtypes = (wintypes.HANDLE,)
    close.restype = wintypes.BOOL

    share_all = 7
    open_existing = 3
    directory_or_reparse = 0x02000000 | 0x00200000  # BACKUP_SEMANTICS | OPEN_REPARSE_POINT
    disk, character_device = 1, 2
    file_id_info = 18
    handle = create(path, 0, share_all, None, open_existing, directory_or_reparse, None)
    if handle == ctypes.c_void_p(-1).value:
        raise ctypes.WinError(ctypes.get_last_error())

    try:
        ctypes.set_last_error(0)
        kind = get_type(handle)
        if kind == 0 and ctypes.get_last_error():
            raise ctypes.WinError(ctypes.get_last_error())
        identity = None
        if kind == disk:
            # FILE_ID_INFO is a uint64 volume serial followed by a 16-byte ID.
            info = ctypes.create_string_buffer(24)
            if not get_id(handle, file_id_info, info, ctypes.sizeof(info)):
                raise ctypes.WinError(ctypes.get_last_error())
            identity = info.raw
        return kind, kind == character_device, identity
    finally:
        close(handle)


def windows_lookup(path, entry_identity):
    try:
        kind, device, identity = windows_open_identity(path)
    except OSError as error:
        return classify(error) | {"reaches_entry": False, "opened": False}
    reaches_entry = identity is not None and identity == entry_identity
    return finding(OBSERVED, opened=True, file_type=kind, device=device, reaches_entry=reaches_entry)


def fixture_entries(parent):
    with os.scandir(parent) as entries:
        return [entry.name for entry in entries if entry.is_dir(follow_symlinks=False)]


def spelling(field, name):
    if name in FIXTURE_SPELLINGS:
        return {field: name}
    return {"unexpected_spelling": True} if name is not None else {}


def create_reserved(parent, name):
    # Construct an absolute path explicitly: joining 'a:b' as a relative path
    # would use drive-relative semantics on Windows.
    plain = os.fspath(parent) + os.sep + name
    observations = {}
    for label, path in (("plain_create", plain), ("extended_create", extended_windows_path(plain))):
        try:
            os.mkdir(path)
        except OSError as error:
            observations[label] = classify(error) | {"created": False}
        else:
            observations[label] = finding(OBSERVED, created=True)
            break
    entries = fixture_entries(parent)
    return (entries[0] if len(entries) == 1 else None), observations


def delete_reserved(parent, name, entry, *, extended):
    if entry is None:
        return finding(OBSERVED, attempted=False)
    path = os.fspath(parent) + os.sep + name
    try:
        os.rmdir(extended_windows_path(path) if extended else path)
    except OSError as error:
        return classify(error) | {"attempted": True, "removed": False}
    return finding(OBSERVED, attempted=True, removed=entry not in fixture_entries(parent))


def windows_reserved_case(root, name):
    lookups = {}
    entry = None
    for label, extended in (("plain_delete", False), ("extended_delete", True)):
        parent = root / label
        parent.mkdir()
        actual, creation = create_reserved(parent, name)
        try:
            if not extended:
                entry = actual
                lookups.update(creation)
                identity = None
                if entry is not None:
                    try:
                        _, _, identity = windows_open_identity(extended_windows_path(parent / entry))
                    except OSError as error:
                        lookups["reference_open"] = classify(error)
                plain = os.fspath(parent) + os.sep + name
                lookups["plain_open"] = windows_lookup(plain, identity)
                lookups["extended_open"] = windows_lookup(extended_windows_path(plain), identity)
            if entry != actual:
                lookups[label] = finding(OBSERVED, attempted=False, different_fixture=True)
            else:
                lookups[label] = delete_reserved(parent, name, actual, extended=extended)
        finally:
            if actual is not None and actual in fixture_entries(parent):
                os.rmdir(extended_windows_path(parent / actual))
    exact = entry == name and all(lookups[key]["reaches_entry"] for key in ("plain_open", "extended_open"))
    return finding(EXACT if exact else OBSERVED, requested_spelling=name, entry_exists=entry is not None,
                   exact_spelling=entry == name, **spelling("entry_spelling", entry), **lookups)


def reserved_names(root):
    results = {}
    for label, name in RESERVED_NAMES.items():
        if label == "slash" or (label == "backslash" and os.name == "nt"):
            results[label] = finding(UNSUPPORTED, requested_spelling=name, separator=True)
            continue
        # Labels such as "con" and "nul" are themselves DOS device names.
        # Keep those spellings out of the parent path under test.
        directory = root / f"case-{label}"
        directory.mkdir()
        if os.name == "nt":
            results[label] = windows_reserved_case(directory, name)
            continue
        try:
            (directory / name).mkdir()
            entries = fixture_entries(directory)
            actual = entries[0] if len(entries) == 1 else None
            exact = actual == name
            results[label] = finding(EXACT if exact else OBSERVED, requested_spelling=name,
                                     exact_spelling=exact, **spelling("entry_spelling", actual))
        except (OSError, UnicodeError) as error:
            results[label] = classify(error) | {"requested_spelling": name}
    return finding(OBSERVED, cases=results)


def git_name_pair(root, first, requested):
    result = pair(root, first, requested)
    names = fixture_entries(root)
    result.update(requested_spelling=requested, entry_exists=requested in names)
    if requested in names:
        return result | {"entry_spelling": requested}
    if result["distinct"] or first not in names:
        return result
    if os.name != "nt":
        if os.path.samefile(root / requested, root / first):
            result["resolved_spelling"] = first
        return result
    try:
        _, _, identity = windows_open_identity(extended_windows_path(root / first))
    except OSError as error:
        result["reference_open"] = classify(error)
        identity = None
    plain = os.fspath(root / requested)
    result["plain_open"] = windows_lookup(plain, identity)
    result["extended_open"] = windows_lookup(extended_windows_path(plain), identity)
    if result["plain_open"]["reaches_entry"]:
        result["resolved_spelling"] = first
    return result


def git_names(root):
    results = {}
    for label, names in GIT_NAMES.items():
        directory = root / label
        directory.mkdir()
        try:
            results[label] = git_name_pair(directory, *names)
        except (OSError, UnicodeError) as error:
            results[label] = classify(error) | {"requested_spelling": names[1]}
    return finding(OBSERVED, cases=results)


def utf16_units(path):
    return len(path.encode("utf-16-le", errors="surrogatepass")) // 2


def directory_rejection(path):
    # CPython 3.13 raises ValueError before calling Win32 above this limit.
    # Count the extended prefix as part of the actual API argument.
    if os.name == "nt" and utf16_units(path) > WINDOWS_PATH_UNITS:
        return finding(PATH_API, python_path_limit=True)
    created = False
    try:
        os.mkdir(path)
        created = True
        os.rmdir(path)
    except OSError as error:
        if created and os.name == "nt" and not path.startswith(EXTENDED_PREFIX):
            os.rmdir(extended_windows_path(path))
        if getattr(error, "winerror", None) in WINDOWS_PATH_ERRORS:
            return classify(error, directory_length=True) | {"during_removal": created}
        if error.errno == errno.ENAMETOOLONG:
            return finding(OBSERVED, errno=error.errno, during_removal=created)
        raise
    return None


def boundary(low, high, accepted):
    """Find the last admitted size in a bounded range of ASCII names."""
    while high - low > 1:
        candidate = (low + high) // 2
        if accepted(candidate):
            low = candidate
        else:
            high = candidate
    return low


def length_boundary(high, rejection, upper_rejection=None):
    rejected = {}
    if upper_rejection is not None:
        rejected[high] = upper_rejection

    def accepted(size):
        error = rejection(size)
        if error is not None:
            rejected[size] = error
        return error is None

    last = boundary(0, high, accepted)
    return last, rejected.get(last + 1)


def component_length(root, path_form=os.fspath):
    cap = 512

    def rejection(size):
        return directory_rejection(path_form(root / ("x" * size)))

    length, rejected = length_boundary(cap + 1, rejection)
    result = finding(OBSERVED, ascii_component=length, capped=length == cap)
    if rejected is not None:
        result["next_rejection"] = rejected
    return result


def path_length(root, path_form=os.fspath):
    windows = os.name == "nt"
    cap = WINDOWS_PATH_UNITS if windows else 8192
    parents = []
    path = os.fspath(root)
    length = utf16_units(path) if windows else len(os.fsencode(path))

    def rejection(size):
        return directory_rejection(path_form(root / ("p" * size)))

    try:
        while length < cap:
            step = min(120, cap - length - 1)
            if step < 1:
                break
            if (upper_rejection := rejection(step)) is not None:
                last, rejected = length_boundary(step, rejection, upper_rejection)
                return finding(OBSERVED, absolute_path_units=length + (last + 1 if last else 0),
                               capped=False, next_rejection=rejected)
            root /= "p" * step
            path = path_form(root)
            os.mkdir(path)
            parents.append(path)
            length += step + 1
        return finding(OBSERVED, absolute_path_units=length, capped=True)
    finally:
        for directory in reversed(parents):
            os.rmdir(directory)


def length_results(test, root):
    if os.name != "nt":
        return test(root)
    results = {}
    for form, path_form in (("plain", os.fspath), ("extended", extended_windows_path)):
        try:
            results[form] = test(root, path_form)
        except OSError as error:
            results[form] = classify(error, directory_length=True)
    return finding(OBSERVED, **results)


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


def windows_long_paths():
    import winreg

    try:
        with winreg.OpenKey(winreg.HKEY_LOCAL_MACHINE, r"SYSTEM\CurrentControlSet\Control\FileSystem") as key:
            value, kind = winreg.QueryValueEx(key, "LongPathsEnabled")
    except FileNotFoundError:
        return finding(OBSERVED, enabled=False, value_missing=True)
    except OSError as error:
        return classify(error)
    return finding(OBSERVED, enabled=kind == winreg.REG_DWORD and value == 1, value_missing=False)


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
    offsets = sorted({*range(TIMESTAMP_SAMPLES), 99, 100, 101, 199, 200, 201, 999, 1000, 1001,
                      10_000, 100_000, 1_000_000, 10_000_000, NANOSECONDS})
    observed = []
    for offset in offsets:
        requested = base + offset
        os.utime(path, ns=(base, requested))
        observed.append(path.stat().st_mtime_ns - base)
    steps = [b - a for a, b in zip(observed, observed[1:]) if b > a]
    exact = observed == offsets
    return finding(EXACT if exact else OBSERVED, exact_samples=sum(a == b for a, b in zip(offsets, observed)),
                   samples=len(offsets), smallest_observed_step_ns=min(steps, default=0),
                   max_observed_fraction_digits=max(map(fraction_digits, observed)))


def fraction_digits(nanoseconds):
    return len(f"{nanoseconds % NANOSECONDS:09}".rstrip("0"))


def darwin_birth_time_ns(path):
    # Darwin attrlist: bitmapcount, reserved, then five uint32 attribute groups.
    attrs = struct.pack("=HH5I", 5, 0, 0x00000200, 0, 0, 0, 0)  # ATTR_CMN_CRTIME
    # Darwin LP64 packs returned attributes on four-byte boundaries:
    # a uint32 response length followed immediately by two 64-bit timespec fields.
    timespec = struct.Struct("=Iqq")
    response = ctypes.create_string_buffer(timespec.size)
    getattrlist = ctypes.CDLL(None, use_errno=True).getattrlist
    getattrlist.argtypes = (ctypes.c_char_p, ctypes.c_char_p, ctypes.c_void_p, ctypes.c_size_t, ctypes.c_ulong)
    getattrlist.restype = ctypes.c_int
    if getattrlist(os.fsencode(path), attrs, response, len(response), 0) != 0:
        raise OSError(ctypes.get_errno(), "getattrlist creation time")
    size, seconds, nanos = timespec.unpack(response.raw)
    if size != timespec.size or not 0 <= nanos < NANOSECONDS:
        raise OSError(errno.EIO, "invalid getattrlist creation time")
    return seconds * NANOSECONDS + nanos


def linux_birth_time_ns(path):
    try:
        birth = invoke(["stat", "--printf=%w", "--", path])
    except FileNotFoundError:
        return None
    match = re.search(rb"\.([0-9]{9}) ", birth.stdout)
    return int(match[1]) if not birth.returncode and match else None


def summarize_timestamps(values):
    return {"samples": len(values), "max_observed_fraction_digits": max(map(fraction_digits, values))}


def birth_time(root):
    stat_ns, stat_float, native_ns = [], [], []
    max_float_ulp_ns = 0
    native_error = None
    for i in range(TIMESTAMP_SAMPLES):
        path = root / f"file-{i}"
        path.write_bytes(FIXTURE)
        info = path.stat()
        if (timestamp := getattr(info, "st_birthtime_ns", None)) is not None:
            stat_ns.append(timestamp)
        elif (timestamp := getattr(info, "st_birthtime", None)) is not None:
            # Round the fractional part to microseconds so binary float noise
            # cannot look like genuine nanosecond digits.
            stat_float.append(round((timestamp % 1) * 1_000_000) * 1000)
            max_float_ulp_ns = max(max_float_ulp_ns, math.ceil(math.ulp(timestamp) * NANOSECONDS))
        if sys.platform == "darwin" and native_error is None:
            try:
                native_ns.append(darwin_birth_time_ns(path))
            except OSError as error:
                native_error = classify(error)
        if sys.platform == "linux" and not (stat_ns or stat_float):
            if (timestamp := linux_birth_time_ns(path)) is not None:
                native_ns.append(timestamp)

    methods = {}
    if stat_ns:
        methods["stat_ns"] = summarize_timestamps(stat_ns)
    if stat_float:
        methods["stat_float"] = summarize_timestamps(stat_float) | {
            "max_float_ulp_ns": max_float_ulp_ns, "rounded_to_us": True,
        }
    if native_ns:
        methods["getattrlist" if sys.platform == "darwin" else "gnu_stat"] = summarize_timestamps(native_ns)
    if native_error is not None:
        methods["getattrlist_error"] = native_error
    preferred = stat_ns or native_ns or stat_float
    if not preferred:
        return finding(UNSUPPORTED, **methods)
    return finding(OBSERVED, **summarize_timestamps(preferred), **methods)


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
        "component_length": lambda root: length_results(component_length, root),
        "path_length": lambda root: length_results(path_length, root),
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
        findings = findings | {"long_paths": windows_long_paths()}
    else:
        version_parts = [int(part) for part in version.group().split(".")] if version else []
    return {
        "schema": 2, "profile": profile, "os": operating_system,
        "os_version": version_parts, "machine": MACHINES.get(platform.machine(), "other"),
        "python": list(sys.version_info[:3]), "findings": findings,
    }


def validate_observations(data):
    for key, value in data.items():
        if re.fullmatch(r"[a-z0-9_]+", key) is None:
            raise ValueError("unexpected evidence key")
        if key == "classification":
            if value not in STATUSES:
                raise ValueError("unexpected evidence classification")
        elif key in SPELLING_FIELDS:
            if not isinstance(value, str) or value not in FIXTURE_SPELLINGS:
                raise ValueError("unexpected fixture spelling")
        elif isinstance(value, dict):
            validate_observations(value)
        elif isinstance(value, (int, bool)):
            continue
        else:
            raise ValueError("unexpected evidence value")


def write_report(output, result):
    # Top-level metadata comes from a fixed vocabulary or numeric version tuples.
    if result.keys() != {"schema", "profile", "os", "os_version", "machine", "python", "findings"} or result["schema"] != 2:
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
