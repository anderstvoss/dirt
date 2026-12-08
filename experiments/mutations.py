"""Restic forced reads across deterministic size and path mutations."""

from fixtures import MIB, payload
from identity import state_digest
from manifest import inventory
from native_lab import allocation, backup, init_restic, restic


def mutate_snapshot(case):
    for compressible in (False, True):
        label = "repeated" if compressible else "random"
        root = case.root / label
        root.mkdir()
        source = root / "source"
        source.mkdir()
        payload(source, 8 * MIB, 1, 701, compressible)
        path = source / "file-0000"
        repo = root / "repository"
        init_restic(case, repo)
        phases = ("initial", "insert", "append", "truncate", "rename")
        for phase in phases:
            if phase == "insert":
                data = path.read_bytes()
                path.write_bytes(data[:MIB] + b"I" * 4096 + data[MIB:])
            elif phase == "append":
                with path.open("ab") as output:
                    output.write(b"A" * 4096)
            elif phase == "truncate":
                with path.open("r+b") as output:
                    output.truncate(path.stat().st_size - 8192)
            elif phase == "rename":
                path = path.rename(source / "renamed")
            original = inventory(source)
            before = allocation(repo)
            _, snapshot = backup(case, repo, source, ".")
            after = allocation(repo)
            restored = root / phase
            restic(case, repo, "mutation-restore", "restore", snapshot, "--target", str(restored))
            case.expect(f"{label} {phase} content tree", state_digest(original, metadata=False),
                        state_digest(inventory(restored), metadata=False))
            case.row.setdefault("incremental_storage", []).append({
                "phase": phase, "workload": label, "regular_file_count": 1,
                "logical_bytes": path.stat().st_size, "allocated_growth_bytes": after - before,
                "final_allocated_bytes": after,
            })
        restic(case, repo, "mutation-check", "check", "--read-data")
    case.row["limitations"] += [
        "Allocation deltas include metadata, directory blocks, compression and packing.",
        "Mutation chains intentionally run in order. Chunk boundary maps and peak transient allocation are unmeasured.",
    ]
