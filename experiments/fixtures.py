"""Fixtures use fixed names, deterministic contents and a disposable destination."""

import errno
import os
import random
import subprocess

MIB = 1024**2
MUTATION_BYTES = 4096
FIXED_MTIME = 1_700_000_000_123_456_789


def payload(root, size, count, seed, compressible):
    rng = random.Random(seed)  # noqa: S311 -- reproducible synthetic data
    for number in range(count):
        remaining = size // count
        with (root / f"file-{number:04d}").open("wb") as output:
            while remaining:
                length = min(remaining, MIB)
                output.write(b"A" * length if compressible else rng.randbytes(length))
                remaining -= length


def fidelity(root, env, *, portable=False):
    (root / "empty").mkdir()
    (root / "folder").mkdir()
    (root / "folder" / "old-name.txt").write_text("rename fixture\n", encoding="utf-8")
    (root / "remove.txt").write_text("deletion fixture\n", encoding="utf-8")
    note = root / "note.txt"
    note.write_text("synthetic content\n", encoding="utf-8")
    executable = root / "run.sh"
    executable.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
    if not portable:
        note.chmod(0o640)
        executable.chmod(0o751)
        os.link(note, root / "linked-note.txt")
        (root / "symlink").symlink_to("note.txt")
    with (root / "sparse.dat").open("wb") as output:
        output.write(b"start")
        output.seek(MIB - 3)
        output.write(b"end")
    if portable:
        stamp(root)
        return ["Portable byte control omits required mode, links, ACLs and xattrs after capability rejection."]
    unsupported = []
    try:
        os.setxattr(note, "user.dirt", b"synthetic metadata")
    except OSError as error:
        if error.errno != errno.ENOTSUP:
            raise
        unsupported.append("user xattrs unavailable on fixture filesystem")
    acl = subprocess.run(
        ["setfacl", "-m", f"u:{os.getuid()}:r", str(note)], env=env,
        capture_output=True, text=True, check=False,
    )
    if acl.returncode:
        unsupported.append(f"ACL fixture unavailable: {acl.stderr.strip()}")
    if (root / "sparse.dat").stat().st_blocks * 512 >= MIB:
        unsupported.append("source filesystem did not create a sparse fixture")
    if any(path.stat().st_uid != os.getuid() for path in (note, executable)):
        unsupported.append("source ownership does not match runner UID")
    unsupported.append("foreign user and group ownership were not exercised")
    stamp(root)
    return unsupported


def stamp(root):
    for path in sorted(root.rglob("*"), reverse=True):
        os.utime(path, ns=(FIXED_MTIME, FIXED_MTIME), follow_symlinks=False)


def mutate(root, case):
    if case["experiment"] == "E01":
        (root / "remove.txt").unlink()
        (root / "folder" / "old-name.txt").rename(root / "folder" / "new-name.txt")
        stamp(root)
        return
    # Force every edited byte to differ, including the pseudorandom workload.
    chunks = 64 if case["mutation"] == "dispersed" else 1
    length = MUTATION_BYTES // chunks
    with (root / "file-0000").open("r+b") as output:
        stride = (output.seek(0, os.SEEK_END) - length) // chunks
        for index in range(chunks):
            offset = index * stride
            output.seek(offset)
            changed = bytes(value ^ 0xFF for value in output.read(length))
            output.seek(offset)
            output.write(changed)
