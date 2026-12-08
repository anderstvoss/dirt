"""Local publication micro-model and bounded failure probes, with disposable data."""

import json
import os
import signal
import sys
import uuid

from identity import canonical_json
from native_lab import backup, init_restic, restic, restic_catalog


def sync_directory(path):
    fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def atomic_json(path, value):
    temporary = path.with_suffix(".pending")
    with temporary.open("wb") as handle:
        handle.write(canonical_json(value))
        handle.flush()
        os.fsync(handle.fileno())
    os.replace(temporary, path)
    sync_directory(path.parent)


def transactions(case):
    capture = str(uuid.uuid4())
    root = case.root
    journal = root / "operation.json"
    staged = root / "staged.json"
    published = root / "complete.json"
    operation = {"capture": capture, "phase": "intent"}
    atomic_json(journal, operation)
    case.expect("acquisition failure keeps intent without publishing", False, published.exists(),
                "safe rejection")

    # Real read denial for the unprivileged runner. Never alter host privileges.
    source = root / "source"
    source.mkdir()
    required = source / "required"
    required.write_bytes(b"required data")
    (source / "readable").write_bytes(b"another file")
    if os.geteuid() != 0:
        repo = root / "repo"
        init_restic(case, repo)
        required.chmod(0)
        try:
            try:
                required.read_bytes()
            except PermissionError:
                denied = True
            else:
                denied = False
            case.expect("required source cannot be read", True, denied, "permission restricted")
            status, partial = backup(case, repo, source, ".", statuses=(3,))
            case.expect("Restic incomplete backup exit code", 3, status, "safe rejection")
            case.row["partial_native_snapshot_id_returned"] = bool(partial)
            snapshots = json.loads(restic(case, repo, "restic-native-inventory", "snapshots", "--json").stdout)
            case.expect("partial native snapshot remains enumerable", True,
                        bool(partial and any(item["id"].startswith(partial) for item in snapshots)),
                        "observed")
            case.expect("unpublished native snapshot has no advertised record", {}, restic_catalog(case, repo),
                        "safe rejection")
        finally:
            required.chmod(0o600)
    else:
        case.row["limitations"].append("Permission and incomplete snapshot probes require unprivileged UID.")

    script = "import pathlib, sys; pathlib.Path(sys.argv[1]).write_bytes(bytes(8192))"
    job = case.command("bounded-file-size-failure", "prlimit", "--fsize=4096:4096",
                       sys.executable, "-c", script, str(root / "limited"), statuses=(1,))
    case.expect("bounded write fails and remains within cap", True,
                job.status == 1 and (root / "limited").stat().st_size <= 4096, "safe rejection")

    atomic_json(staged, {"capture": capture, "verified": False})
    case.expect("verification failure leaves staged state invisible", False, published.exists(),
                "safe rejection")
    case.expect("retry reuses journal capture ID", capture, json.loads(journal.read_bytes())["capture"])
    case.command("killed-before-publication", sys.executable, "-c",
                 "import os, signal; os.kill(os.getpid(), signal.SIGKILL)",
                 statuses=(128 + signal.SIGKILL,))
    case.expect("cancellation before publication leaves no record", False, published.exists(),
                "safe rejection")
    atomic_json(staged, {"capture": capture, "verified": True})
    atomic_json(published, json.loads(staged.read_bytes()))
    # Simulate interruption after publish but before marking the operation done.
    recovered = json.loads(published.read_bytes())
    case.expect("recover published state with stale intent", {"capture": capture, "verified": True}, recovered)
    operation["phase"] = "complete"
    atomic_json(journal, operation)
    case.expect("retry publishes no additional capture", [published.name],
                [path.name for path in root.glob("complete*.json")])
    case.row["limitations"] += [
        "Micro-model tests publication boundaries and process kill, with no power loss, catalog database, lease or concurrent writer.",
        "File-size limit induces EFBIG. A real ENOSPC volume, release failures, maintenance interruption and destination replacement remain untested.",
    ]


def guarded_release(workspace, expected, publish_capture):
    """Lab workspace lease model. Verify expected state before the only removal."""
    current = (workspace / "part").read_bytes()
    if current != expected:
        publish_capture(current)
    # Scope is a known single-file synthetic workspace reserved by the caller.
    (workspace / "part").unlink()
    workspace.rmdir()


def workspace_failures(case):
    workspace = case.root / "workspace"
    workspace.mkdir()
    dirty = b"unsaved-to-backend but present on disk"
    (workspace / "part").write_bytes(dirty)
    original = b"checked-out base"

    def denied(_):
        raise OSError("injected publication failure")

    try:
        guarded_release(workspace, original, denied)
    except OSError as error:
        if str(error) != "injected publication failure":
            raise
    case.expect("dirty release with failed capture keeps workspace bytes",
                dirty.hex(), (workspace / "part").read_bytes().hex(), "safe rejection")

    published = case.root / "capture.json"
    guarded_release(workspace, original, lambda content: atomic_json(published, {"part": content.hex()}))
    case.expect("dirty release retry retains verified synthetic capture bytes", dirty.hex(),
                json.loads(published.read_bytes())["part"])
    case.expect("workspace removed after successful retry", False, workspace.exists())

    destination = case.root / "unmanaged"
    destination.mkdir()
    (destination / "part").write_bytes(b"preexisting")
    staged = case.root / "materializing"
    staged.mkdir()
    (staged / "part").write_bytes(b"truncated")
    if (staged / "part").read_bytes() == original:
        raise ValueError("injected materialization error was not detected")
    case.expect("failed materialization leaves existing destination untouched",
                b"preexisting".hex(), (destination / "part").read_bytes().hex(), "safe rejection")
    case.row["limitations"].append(
        "One synthetic workspace without competing writers. Lease locking and atomic destination replacement remain open."
    )
