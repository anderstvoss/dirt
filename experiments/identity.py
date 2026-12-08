"""Provisional deterministic Linux fixture encoding, independent of capture IDs."""

import hashlib
import json
import os

from fixtures import MIB, payload
from manifest import CONTENT_FIELDS, METADATA_FIELDS, inventory


def canonical_json(value):
    return json.dumps(value, ensure_ascii=True, sort_keys=True, separators=(",", ":"),
                      allow_nan=False).encode("ascii")


def state_digest(entries, *, metadata):
    fields = CONTENT_FIELDS + METADATA_FIELDS if metadata else CONTENT_FIELDS
    domain = "dirt-lab-fs-state-v1" if metadata else "dirt-lab-content-tree-v1"
    # On Linux, Python's filesystem encoding reversibly carries non-UTF-8 names.
    # Serialize path and symlink target bytes explicitly, alongside content hashes.
    records = []
    for path in sorted(entries, key=os.fsencode):
        entry = {field: entries[path][field] for field in fields if field in entries[path]}
        if "target" in entry:
            entry["target"] = os.fsencode(entry["target"]).hex()
        if "hardlinks" in entry:
            entry["hardlinks"] = sorted(os.fsencode(peer).hex() for peer in entry["hardlinks"])
        records.append([os.fsencode(path).hex(), entry])
    return hashlib.sha256(canonical_json([domain, records])).hexdigest()


def checksums(case):
    source = case.root / "source"
    source.mkdir()
    path = source / "file-0000"
    payload(source, 16 * MIB, 1, 701, False)
    original = inventory(source)
    expected = original[path.name]["sha256"]
    commands = [("sha256", ["sha256sum"]), ("blake3", ["b3sum", "--num-threads", "1"])]
    if case.repetition % 2 == 0:
        commands.reverse()
    for name, command in commands:
        observed = case.command(name, *command, str(path)).stdout.split()[0]
        if name == "sha256":
            case.expect("streaming SHA-256", expected, observed)
        else:
            case.expect("BLAKE3 CLI output size", 64, len(observed), "observed")
            case.row["blake3"] = observed
    first = state_digest(original, metadata=False)
    first_state = state_digest(original, metadata=True)
    path.chmod(original[path.name]["mode"] ^ 0o100)
    changed = inventory(source)
    case.expect("mode excluded from content digest", first, state_digest(changed, metadata=False))
    case.expect("mode included in state digest", True, first_state != state_digest(changed, metadata=True))
    case.row["content_sha256"] = first
    case.row["state_sha256"] = first_state
    case.row["limitations"] += [
        "Warm file after independent inventory. CLI process overhead included. Single BLAKE3 thread.",
        "Candidate digest covers descendant entries and selected metadata. Root metadata, exact extents, platform streams and cross-platform canonical conformance remain open.",
    ]
