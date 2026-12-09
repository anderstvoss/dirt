"""Bounded acquisition and filesystem probes using synthetic views."""

import errno
import fcntl
import mmap
import os
import threading

from fixtures import MIB, payload
from fs_profiles import PROFILES
from profile_observations import feature
from identity import state_digest
from manifest import inventory


def assemble(root):
    root.mkdir()
    for name in ("assembly", "part"):
        (root / name).write_bytes(b"generation-0")


def observe_changes(case, name, change):
    root = case.root / name
    assemble(root)
    initial = state_digest(inventory(root), metadata=True)
    change(root)
    case.expect(f"{name}: before/after inventory detects change", True,
                initial != state_digest(inventory(root), metadata=True), "safe rejection")


def mmap_write(path):
    with path.open("r+b") as handle, mmap.mmap(handle.fileno(), 0) as mapping:
        timestamp = path.stat()
        mapping[-1:] = b"1"
        mapping.flush()
        os.utime(path, ns=(timestamp.st_atime_ns, timestamp.st_mtime_ns))


def live(case):
    observe_changes(case, "same-size-same-mtime", lambda root: mmap_write(root / "part"))
    observe_changes(case, "rename", lambda root: (root / "part").rename(root / "renamed"))
    observe_changes(case, "deletion", lambda root: (root / "part").unlink())
    observe_changes(case, "creation", lambda root: (root / "new").write_bytes(b"new"))

    root = case.root / "nested"
    assemble(root)
    nested = root / "embedded"
    case.command("active-nested-git-init", "git", "init", "--quiet", "--initial-branch=main", str(nested))
    before = inventory(root)
    (nested / "tracked").write_bytes(b"generation-1")
    case.command("active-nested-git-add", "git", "-C", str(nested), "add", "tracked")
    after = inventory(root)
    case.expect("nested Git operation changes acquired tree", True,
                ".git/index" in {name.removeprefix("embedded/") for name in after.keys() - before.keys()},
                "safe rejection")

    held = case.root / "held"
    assemble(held)
    part = held / "part"
    with part.open("rb") as handle:
        case.expect("open unchanged file is readable", b"generation-0".hex(), part.read_bytes().hex())
        fcntl.flock(handle, fcntl.LOCK_EX)
        lock = case.command("exclusive-advisory-lock", "flock", "-n", str(part), "true", statuses=(1,))
        case.expect("cooperating process sees advisory lock", 1, lock.status, "observed")
        case.expect("ordinary read bypasses advisory lock", b"generation-0".hex(), part.read_bytes().hex())
    assembly, part = held / "assembly", held / "part"
    seen_first = threading.Event()
    committed = threading.Event()

    def write_generation():
        if seen_first.wait(timeout=5):
            assembly.write_bytes(b"generation-1")
            part.write_bytes(b"generation-1")
            committed.set()

    writer = threading.Thread(target=write_generation)
    writer.start()
    try:
        first_read = assembly.read_bytes()
        seen_first.set()
        if not committed.wait(timeout=5):
            raise RuntimeError("synthetic writer did not commit")
        second_read = part.read_bytes()
    finally:
        writer.join(timeout=5)
    case.expect("ordered reads can span a writer's generation boundary", True,
                first_read != second_read, "observed")
    case.expect("readback rejects torn staged generation", True,
                (first_read, second_read) != (assembly.read_bytes(), part.read_bytes()),
                "safe rejection")

    part.write_bytes(b"generation-0")
    first, second = inventory(held), inventory(held)
    case.expect("repeatable inventory can see a mixed generation", True,
                first == second and first["assembly"]["sha256"] != first["part"]["sha256"], "observed")
    case.row["limitations"] += [
        "Writer actions occur at deterministic checkpoints; live reads can miss transients or span generations.",
        "Linux flock is advisory. Mandatory sharing locks, unsaved memory and real application hooks were untested.",
    ]


def staging(case):
    root = case.root / "source"
    root.mkdir()
    payload(root, 16 * MIB, 1, 701, False)
    source = root / "file-0000"
    targets = {name: case.root / name for name in ("linked", "hardlink", "full", "reflink")}
    allocations = {}
    commands = [
        ("linked", ["ln", "-s"]), ("hardlink", ["ln"]),
        ("full", ["cp", "--reflink=never"]), ("reflink", ["cp", "--reflink=always"]),
    ]
    if case.repetition % 2 == 0:
        commands.reverse()
    for name, command in commands:
        target = targets[name]
        job = case.command("stage-" + name, *command, str(source), str(target),
                           statuses=(0, 1) if name == "reflink" else (0,))
        if job.status and name == "reflink":
            case.row["observations"].append({
                "property": "explicit reflink clone", "expected": 0, "observed": job.status,
                "classification": "unsupported source",
            })
            case.row["limitations"].append("Reflink failed on this mount; no fallback was used.")
            continue
        allocations[name] = target.lstat().st_blocks * 512
    expected = source.read_bytes()[:16]
    with source.open("r+b") as handle:
        handle.write(bytes(value ^ 0xff for value in expected))
    for name, target in targets.items():
        if name not in allocations:
            continue
        with target.open("rb") as handle:
            first = handle.read(16)
        case.expect(name + " isolates a later overwrite", name in ("full", "reflink"),
                    first == expected, "observed")
    case.row["allocated_bytes_by_path"] = allocations
    case.row["limitations"] += [
        "Per-path blocks double-count hardlinked and possibly shared extents.",
        "Single regular file. Copy isolation applies after the copy; concurrent copying is not a snapshot.",
        "No native snapshot, multi-volume orchestration or application quiescence was run.",
    ]


def name_probes(case, root, label=""):
    for first, second, property_name in [
        ("Case", "case", "case pairs"),
        ("café", "cafe\u0301", "NFC/NFD pairs"),
    ]:
        (root / first).touch()
        try:
            (root / second).touch(exist_ok=False)
        except FileExistsError:
            distinct = False
        else:
            distinct = True
        case.row["observations"].append({
            "property": label + property_name, "expected": "record host behavior", "observed": distinct,
            "classification": "observed",
        })
    raw = os.fsdecode(b"byte-\xff")
    if case.profile:
        invalid_name = (errno.EINVAL, errno.EILSEQ)
        if case.profile == "exfat":
            invalid_name += (errno.EOVERFLOW,)
        feature(case, label + "arbitrary filename bytes", lambda: (root / raw).touch(),
                lambda: raw in inventory(root), extra_errors=invalid_name)
        return
    (root / raw).touch()
    case.expect("arbitrary filename bytes survive enumeration", True, raw in inventory(root))


def filesystem(case):
    root = case.root / "names"
    root.mkdir()
    name_probes(case, root)
    if case.profile:
        profile = PROFILES[case.profile]
        if profile.casefold:
            folded = case.root / "casefold"
            folded.mkdir()
            case.command("enable-casefold", "chattr", "+F", str(folded))
            name_probes(case, folded, "casefold directory: ")
        source = case.root / "original"
        source.write_bytes(b"clone fixture")
        clone = case.root / "clone"
        job = case.command("reflink", "cp", "--reflink=always", str(source), str(clone), statuses=(0, 1))
        case.record("explicit reflink", profile.reflink, job.status == 0,
                    "unsupported source" if job.status else "observed")
        if job.status == 0:
            source.write_bytes(b"changed bytes")
            case.expect("reflink isolates overwrite", b"clone fixture".hex(), clone.read_bytes().hex())
        if profile.subvolumes:
            subvolume = case.root / "subvolume"
            snapshot = case.root / "snapshot"
            case.command("subvolume-create", "btrfs", "subvolume", "create", str(subvolume))
            (subvolume / "file").write_bytes(b"before")
            case.command("subvolume-snapshot", "btrfs", "subvolume", "snapshot", "-r",
                         str(subvolume), str(snapshot))
            (subvolume / "file").write_bytes(b"after")
            case.expect("read-only subvolume snapshot preserves earlier bytes",
                        b"before".hex(), (snapshot / "file").read_bytes().hex())
    case.row["limitations"].append(
        "Linux probe only. Alternate streams, resource forks, birth time and foreign-UID application untested."
    )
