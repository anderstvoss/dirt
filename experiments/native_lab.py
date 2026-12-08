"""Additional native behavior and independent-capture representation probes."""

import hashlib
import json
import os
import uuid

from fixtures import fidelity
from fs_profiles import PROFILES
from identity import canonical_json, state_digest
from manifest import compare, inventory
from profile_observations import check_source_metadata, compare_profile_metadata, reject_rich_fixture


def git(case, repo, phase, *args, **options):
    return case.command(phase, "git", "--git-dir", str(repo), "-c", "gc.auto=0",
                        "-c", "maintenance.auto=false", *args, **options)


def init_git(case, repo):
    case.command("git-init", "git", "init", "--quiet", "--bare", "--object-format=sha1",
                 "--initial-branch=main", str(repo))


def restic(case, repo, phase, *args, **options):
    return case.command(phase, "restic", "--repo", str(repo), "--password-file",
                        str(case.root / "repository.access"), "--no-cache", *args, **options)


def init_restic(case, repo):
    password = case.root / "repository.access"
    if not password.exists():
        fd = os.open(password, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
        with os.fdopen(fd, "w") as output:
            output.write(uuid.uuid4().hex + "\n")
    restic(case, repo, "restic-init", "init", "--repository-version", "2")


def backup(case, repo, source, *paths, tags=(), statuses=(0,)):
    tag_args = [arg for tag in tags for arg in ("--tag", tag)]
    result = restic(case, repo, "restic-backup", "backup", "--force", "--json",
                    "--host", "dirt-lab", *tag_args, *paths, cwd=source, statuses=statuses)
    events = [json.loads(line) for line in result.stdout.splitlines()]
    return result.status, next((entry.get("snapshot_id") for entry in events
                                if entry.get("message_type") == "summary"), None)


def fixture(case, source):
    source.mkdir(parents=True)
    portable = case.profile and not PROFILES[case.profile].unix_metadata
    case.row["limitations"].extend(fidelity(source, {**os.environ, "LC_ALL": "C"}, portable=portable))
    for name, raw in {
        "fixture.step": b"ISO-10303-21;\r\nHEADER;\r\nENDSEC;\r\nEND-ISO-10303-21;\r\n",
        "mixed.txt": b"one\r\ntwo\nthree\r\nfour\r",
        "utf8.txt": b"\xef\xbb\xbfna\xc3\xafve\n",
        "utf16.txt": "assembly\r\n".encode("utf-16"),
        "opaque.dat": bytes(range(256)) * 16,
        "zero": b"",
        ".gitattributes": b"fixture.step text eol=lf\n",
    }.items():
        (source / name).write_bytes(raw)
    case.command("fixture-nested-init", "git", "init", "--quiet", "--initial-branch=main",
                 str(source / "embedded"))
    return inventory(source)


def new_blob(case, repo, raw):
    return git(case, repo, "git-hash-object", "hash-object", "-w", "--no-filters", "--stdin",
               input_data=raw).stdout.strip()


def tree(case, repo, entries):
    rows = [f"{mode} {kind} {oid}\t{name}\0" for name, mode, kind, oid in entries]
    return git(case, repo, "git-mktree", "mktree", "-z",
               input_data="".join(rows).encode("ascii")).stdout.strip()


def fingerprint(raw):
    return hashlib.sha256(raw).hexdigest()


def native_fidelity(case):
    source = case.root / "source"
    if case.profile and not PROFILES[case.profile].unix_metadata:
        reject_rich_fixture(case)
    expected = fixture(case, source)
    repo = case.root / "git"
    init_git(case, repo)
    # Isolate the attribute conversion from git-add's nested-repository handling.
    prefix = ("git", "--git-dir", str(repo), "--work-tree", str(source))
    filtered = case.command("git-filtered", *prefix, "hash-object", "-w", "--path=fixture.step",
                            "fixture.step", cwd=source).stdout.strip()
    direct = case.command("git-direct", *prefix, "hash-object", "-w", "--no-filters", "fixture.step",
                          cwd=source).stdout.strip()
    read = lambda oid: git(case, repo, "git-read", "cat-file", "blob", oid, binary=True).stdout
    case.expect("attributes convert STEP bytes", True, b"\r\n" not in read(filtered), "backend loss")
    case.expect("direct STEP input", expected["fixture.step"]["sha256"], fingerprint(read(direct)))

    literal = tree(case, repo, [(".git", "040000", "tree", tree(case, repo, []))])
    report = git(case, repo, "git-literal-fsck", "fsck", "--strict", literal, statuses=(0, 1, 2))
    case.expect("Git strict validation flags literal .git", True, "hasDotgit" in report.stderr,
                "safe rejection")
    if case.profile:
        check_source_metadata(case, expected)
        git_profile_checkout(case, repo, source, expected)

    store = case.root / "restic"
    init_restic(case, store)
    _, snapshot = backup(case, store, source, ".")
    restored = case.root / "restored"
    restic(case, store, "restic-restore", "restore", snapshot, "--sparse", "--target", str(restored))
    actual = inventory(restored)
    result = compare(expected, actual)
    case.expect("Restic file bytes and complete directory structure", True, result["tree_equivalent"])
    classify_metadata(case, "Restic", result)
    if case.profile:
        case.record("Restic empty directory", True, "empty" in actual, "exact")
        if "symlink" in expected:
            case.expect("Restic symlink target", expected["symlink"]["target"], actual["symlink"]["target"])
        compare_profile_metadata(case, "Restic", source, restored)
    case.row["verification"] = result
    case.row["source_digest"] = state_digest(expected, metadata=False)
    case.row["restored_digest"] = state_digest(actual, metadata=False)
    case.row["workload_bytes"] = sum(entry.get("size", 0) for entry in expected.values())
    case.row["regular_file_count"] = sum(entry["type"] == "file" for entry in expected.values())
    if not case.profile:
        case.row["limitations"] += ["Git probe uses plumbing and strict fsck; native checkout overlay is in E01 v1.",
                                    "Extent maps, birth time, root metadata and alternate streams are unverified."]
    else:
        case.row["limitations"] += [
            "Birth time equality is observational; matching values can occur at coarse timestamp precision.",
            "SEEK_DATA and SEEK_HOLE describe reported logical ranges. Root metadata and alternate streams are untested.",
        ]


def git_profile_checkout(case, repo, source, expected):
    # Native index paths exclude the nested Git directory after the strict fsck probe.
    data = {name: info for name, info in expected.items() if ".git" not in name.split("/")}
    entries = []
    for name, info in data.items():
        if info["type"] == "directory":
            continue
        if info["type"] == "symlink":
            mode, raw = "120000", os.fsencode(info["target"])
        else:
            mode = "100755" if info["mode"] & 0o100 else "100644"
            raw = (source / name).read_bytes()
        oid = new_blob(case, repo, raw)
        entries.append(os.fsencode(f"{mode} {oid}\t{name}\0"))
    target = case.root / "git-restored"
    target.mkdir()
    git(case, repo, "git-index", "--work-tree", str(source), "update-index", "-z", "--index-info",
        input_data=b"".join(entries), cwd=source)
    git(case, repo, "git-checkout", "--work-tree", str(target), "-c", "core.autocrlf=false",
        "-c", "core.symlinks=true", "checkout-index", "--all", cwd=target)
    result = compare(data, inventory(target))
    case.expect("Git direct blobs and checkout payload", True, result["payload_equivalent"])
    classify_metadata(case, "Git", result)
    case.row["git_verification"] = result
    compare_profile_metadata(case, "Git", source, target)
    case.row["limitations"].append("Git checkout excludes the rejected nested .git paths.")


def classify_metadata(case, backend, result):
    for prop in ("mode", "mtime_ns", "uid", "gid", "hardlinks", "xattrs", "acls", "sparse"):
        if case.profile and not PROFILES[case.profile].unix_metadata and prop in {
            "mode", "uid", "gid", "hardlinks", "xattrs", "acls"
        }:
            continue  # The rich fixture was explicitly rejected on this profile.
        differences = [name for name, fields in result["metadata"].items() if prop in fields]
        unknown = [name for name, fields in result["unverified"].items() if prop in fields]
        case.record(f"{backend} {prop}", [], differences + unknown,
                    "unsupported source" if unknown else "backend loss" if differences else "exact")
    if backend == "Git":
        case.record("Git missing directories", [], result["missing"],
                    "backend loss" if result["missing"] else "exact")


def allocation(path):
    """Allocated bytes including directories, without following symlinks."""
    return path.lstat().st_blocks * 512 + sum(
        entry.lstat().st_blocks * 512 for entry in path.rglob("*")
    )


def record(case, entries, dataset, parents=()):
    result = {
        "version": 1, "dataset": dataset, "capture": str(uuid.uuid4()), "parents": list(parents),
        "content": state_digest(entries, metadata=False), "state": state_digest(entries, metadata=True),
    }
    case.row.setdefault("capture_records", []).append(result)
    return result


def git_store(case, repo, source, entries, capture, layout):
    blobs = {}
    for name, info in entries.items():
        if info["type"] == "directory":
            continue
        item = source / name
        if info["type"] == "symlink":
            oid = new_blob(case, repo, os.fsencode(info["target"]))
        else:
            oid = git(case, repo, "git-direct-ingest", "hash-object", "-w", "--no-filters",
                      str(item)).stdout.strip()
        blobs[name] = oid

    if layout == "hash-keyed":
        content = tree(case, repo, [(oid, "100644", "blob", oid) for oid in sorted(set(blobs.values()))])
    else:
        children = {name: [] for name, entry in entries.items() if entry["type"] == "directory"}
        children[""] = []
        # Hex encode components to keep Git-reserved names reversible and safe.
        for name in sorted(entries, key=lambda item: (-item.count("/"), item)):
            parent, _, basename = name.rpartition("/")
            mode, kind, oid = ("040000", "tree", tree(case, repo, children[name])) if name in children else (
                "100644", "blob", blobs[name])
            children[parent].append((os.fsencode(basename).hex(), mode, kind, oid))
        content = tree(case, repo, children[""])
    metadata = new_blob(case, repo, canonical_json({
        "record": capture, "entries": entries, "blobs": blobs, "layout": layout,
    }))
    root = tree(case, repo, [
        ("record.json", "100644", "blob", metadata), ("objects", "040000", "tree", content),
    ])
    commit = git(case, repo, "git-parentless", "commit-tree", root, "-m",
                 "DIRT lab capture").stdout.strip()
    ref = "refs/dirt/" + capture["capture"]
    git(case, repo, "git-publish-ref", "update-ref", ref, commit)
    return ref


def git_catalog(case, repo):
    refs = git(case, repo, "git-enumerate", "for-each-ref", "--format=%(refname)", "refs/dirt/").stdout
    return {
        ref: json.loads(git(case, repo, "git-record", "show", f"{ref}:record.json").stdout)
        for ref in refs.splitlines()
    }


def object_path(layout, name, oid):
    if layout == "hash-keyed":
        return f"objects/{oid}"
    return "objects/" + "/".join(os.fsencode(part).hex() for part in name.split("/"))


def git_verify(case, repo, ref, envelope, expected, name):
    case.expect(name + " manifest", expected, envelope["entries"])
    native = git(case, repo, "git-independent-ancestry", "rev-list", "--count", ref).stdout.strip()
    case.expect(name + " native commit count", "1", native)
    destination = case.root / name
    destination.mkdir()
    for path, entry in expected.items():
        if entry["type"] == "directory":
            (destination / path).mkdir()
    verified = 0
    for path, entry in expected.items():
        if entry["type"] == "directory":
            continue
        locator = object_path(envelope["layout"], path, envelope["blobs"][path])
        raw = git(case, repo, "git-selective-read", "show", f"{ref}:{locator}", binary=True).stdout
        expected_hash = entry["sha256"] if entry["type"] == "file" else fingerprint(os.fsencode(entry["target"]))
        if fingerprint(raw) != expected_hash:
            raise ValueError("Git readback differs from source hash")
        target = destination / path
        if entry["type"] == "symlink":
            target.symlink_to(os.fsdecode(raw))
        else:
            existing = next((destination / peer for peer in entry["hardlinks"]
                             if (destination / peer).exists()), None)
            if existing is None:
                target.write_bytes(raw)
            else:
                target.hardlink_to(existing)
        verified += 1
    for path, entry in reversed(list(expected.items())):
        target = destination / path
        if entry["type"] != "symlink":
            target.chmod(entry["mode"])
        for field in ("xattrs", "acls"):
            for attribute, value in (entry[field] or {}).items():
                os.setxattr(target, attribute, bytes.fromhex(value), follow_symlinks=False)
        os.utime(target, ns=(entry["mtime_ns"], entry["mtime_ns"]), follow_symlinks=False)
    actual = inventory(destination)
    case.expect(name + " independently materialized content tree",
                envelope["record"]["content"], state_digest(actual, metadata=False))
    case.row.setdefault("verified_entries", {})[name] = verified
    case.row.setdefault("restore_comparisons", {})[name] = compare(expected, actual)


def git_layouts(case):
    source = case.root / "source"
    original = fixture(case, source)
    shared = case.root / "shared"
    stage = case.root / "persistent-stage"
    disposable = case.root / "disposable-stage"
    split = case.root / "split"
    for repo in (shared, stage, disposable, split):
        init_git(case, repo)
    first_dataset, second_dataset = str(uuid.uuid4()), str(uuid.uuid4())
    first = record(case, original, first_dataset)
    second = record(case, original, second_dataset)
    for capture, layout in [(first, "directory-shaped"), (second, "hash-keyed")]:
        ref = git_store(case, stage, source, original, capture, layout)
        before = allocation(shared)
        git(case, stage, "git-push", "push", shared.as_uri(), ref)
        case.row.setdefault("allocated_growth_bytes", {})[layout] = allocation(shared) - before
    (source / "mixed.txt").write_bytes(b"changed generation\r\n")
    changed = inventory(source)
    child = record(case, changed, first_dataset, [first["capture"]])
    child_ref = git_store(case, disposable, source, changed, child, "hash-keyed")
    case.expect("disposable stage has no predecessor", [child_ref], list(git_catalog(case, disposable)))
    git(case, disposable, "git-push", "push", split.as_uri(), child_ref)
    case.row["stage_allocated_bytes"] = {name: allocation(repo) for name, repo in
                                        [("persistent", stage), ("disposable", disposable)]}
    catalogs = git_catalog(case, shared), git_catalog(case, split)
    case.expect("recover two datasets and split history from native refs", [first, second, child],
                [catalogs[0]["refs/dirt/" + key["capture"]]["record"] for key in (first, second)]
                + [catalogs[1][child_ref]["record"]])
    first_ref, second_ref = ["refs/dirt/" + entry["capture"] for entry in (first, second)]
    case.expect("shared payload object reused across layouts",
                catalogs[0][first_ref]["blobs"], catalogs[0][second_ref]["blobs"])
    git_verify(case, shared, first_ref, catalogs[0][first_ref], original, "directory-shaped")
    git(case, split, "git-selective-fetch", "fetch", "--no-tags", shared.as_uri(),
        f"{second_ref}:{second_ref}")
    case.expect("fetch advertised only selected capture into split repository",
                sorted([second_ref, child_ref]), sorted(git_catalog(case, split)))
    git(case, shared, "git-remove-ref", "update-ref", "-d", first_ref)
    before = allocation(shared)
    git(case, shared, "git-gc", "gc", "--prune=now")
    case.row["maintenance_allocated_delta_bytes"] = allocation(shared) - before
    git(case, shared, "git-fsck", "fsck", "--strict", second_ref)
    git_verify(case, shared, second_ref, git_catalog(case, shared)[second_ref], original, "retained")
    git_verify(case, split, child_ref, git_catalog(case, split)[child_ref], changed, "child")
    git_verify(case, split, second_ref, git_catalog(case, split)[second_ref], original, "fetched")
    case.row["limitations"] += [
        "File-backed Git push/fetch exercises native transport and ref selection without network latency.",
        "Stage allocation counts retained repository blocks only; wire bytes and phase peaks are unmeasured.",
        "Materialization uses a manifest compared to trusted fixture data. General path validation is untested.",
        "No owner changes, exact hole recreation, atime or birth time application.",
    ]


def restic_catalog(case, repo):
    snapshots = json.loads(restic(case, repo, "restic-enumerate", "snapshots", "--json").stdout)
    catalog = {}
    for snapshot in snapshots:
        tags = dict(tag.split("=", 1) for tag in snapshot.get("tags", []) if "=" in tag)
        if "capture" not in tags:
            continue
        group = catalog.setdefault(tags["capture"], {})
        role = tags["role"]
        if role in group:
            raise ValueError("duplicate Restic snapshot role")
        group[role] = snapshot["id"]
    return catalog


def restic_put(case, repo, envelope, capture, combined):
    meta = envelope / "meta"
    meta.mkdir(exist_ok=True)
    (meta / "record.json").write_bytes(canonical_json(capture))
    tags = [f"dataset={capture['dataset']}", f"capture={capture['capture']}"]
    for role, paths in ([("complete", ["data", "meta"])] if combined
                        else [("data", ["data"]), ("meta", ["meta"])]):
        _, snapshot = backup(case, repo, envelope, *paths, tags=[*tags, f"role={role}"])
        if not snapshot:
            raise ValueError("snapshot ID missing after successful backup")


def restic_verify(case, repo, group, expected, capture, name):
    roles = set(group)
    if roles not in ({"complete"}, {"data", "meta"}):
        raise ValueError(f"incomplete snapshot group: {sorted(roles)}")
    meta = group.get("complete") or group["meta"]
    native = restic(case, repo, "restic-read-record", "dump", meta, "/meta/record.json").stdout
    case.expect(name + " record rebuilt from native snapshot", capture, json.loads(native))
    data = group.get("complete") or group["data"]
    selected = restic(case, repo, "restic-selective-read", "dump", data, "/data/mixed.txt",
                      binary=True).stdout
    case.expect(name + " selective file", expected["mixed.txt"]["sha256"], fingerprint(selected))
    destination = case.root / name
    for snapshot in group.values():
        restic(case, repo, "restic-independent-restore", "restore", snapshot,
               "--target", str(destination), "--sparse")
    restored = inventory(destination / "data")
    case.expect(name + " content tree", capture["content"], state_digest(restored, metadata=False))
    result = compare(expected, restored)
    case.row.setdefault("restore_comparisons", {})[name] = result


def restic_layouts(case):
    envelope = case.root / "source"
    original = fixture(case, envelope / "data")
    shared = case.root / "shared"
    split = case.root / "split"
    for repo in (shared, split):
        init_restic(case, repo)
    first_dataset, second_dataset = str(uuid.uuid4()), str(uuid.uuid4())
    first = record(case, original, first_dataset)
    second = record(case, original, second_dataset)
    for capture, combined in [(first, False), (second, True)]:
        before = allocation(shared)
        restic_put(case, shared, envelope, capture, combined)
        label = "combined" if combined else "paired"
        case.row.setdefault("allocated_growth_bytes", {})[label] = allocation(shared) - before
    catalog = restic_catalog(case, shared)
    restic_verify(case, shared, catalog[first["capture"]], original, first, "paired")
    (envelope / "data" / "mixed.txt").write_bytes(b"changed generation\r\n")
    changed = inventory(envelope / "data")
    child = record(case, changed, first_dataset, [first["capture"]])
    restic_put(case, split, envelope, child, True)
    case.expect("child created in repository without predecessor", [child["capture"]],
                list(restic_catalog(case, split)))
    restic(case, split, "restic-copy", "copy", "--from-repo", str(shared),
           "--from-password-file", str(case.root / "repository.access"),
           catalog[second["capture"]]["complete"])
    before = allocation(shared)
    restic(case, shared, "restic-forget", "forget", *catalog[first["capture"]].values())
    restic(case, shared, "restic-prune", "prune")
    case.row["maintenance_allocated_delta_bytes"] = allocation(shared) - before
    restic(case, shared, "restic-check", "check", "--read-data")
    retained = restic_catalog(case, shared)
    case.expect("only selected complete capture retained after prune", [second["capture"]], list(retained))
    restic_verify(case, shared, retained[second["capture"]], original, second, "retained")
    copied = restic_catalog(case, split)
    restic_verify(case, split, copied[second["capture"]], original, second, "copied")
    restic_verify(case, split, copied[child["capture"]], changed, child, "child")
    case.row["limitations"] += [
        "Paired backup needs a complete role group and validation before publication.",
        "Initial paired and subsequent combined growth are different repository states.",
        "Repository init selected independent chunker parameters; copy transfer bytes are unmeasured.",
    ]
