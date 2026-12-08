"""Recover generated repository and instance IDs after local catalog loss."""

import json
import uuid

from native_lab import backup, git, init_git, init_restic, new_blob, restic, tree
from recovery import atomic_json


def repository_identity(case):
    root = case.root
    instance_file = root / "instance.json"
    instance = {"version": 1, "instance": str(uuid.uuid4())}
    atomic_json(instance_file, instance)

    git_id = {"version": 1, "repository": str(uuid.uuid4())}
    git_repo = root / "git"
    init_git(case, git_repo)
    blob = new_blob(case, git_repo, json.dumps(git_id).encode("ascii"))
    identity_tree = tree(case, git_repo, [("identity.json", "100644", "blob", blob)])
    commit = git(case, git_repo, "git-identity-commit", "commit-tree", identity_tree, "-m",
                 "DIRT lab repository identity").stdout.strip()
    git(case, git_repo, "git-identity-ref", "update-ref", "refs/dirt-repository/identity", commit)

    restic_id = {"version": 1, "repository": str(uuid.uuid4())}
    store = root / "restic"
    init_restic(case, store)
    source = root / "source"
    source.mkdir()
    atomic_json(source / "identity.json", restic_id)
    _, receipt = backup(case, store, source, ".", tags=["role=repository-identity"])
    if not receipt:
        raise ValueError("Restic identity backup has no snapshot ID")

    catalog = root / "catalog.json"
    atomic_json(catalog, [git_id, restic_id])
    catalog.unlink()

    git_alias = root / "git-alias"
    git_alias.symlink_to(git_repo, target_is_directory=True)
    native_git = git(case, git_alias, "git-identity-read", "show",
                     "refs/dirt-repository/identity:identity.json").stdout
    recovered_git = json.loads(native_git)
    case.expect("Git repository ID survives catalog loss and path alias", git_id, recovered_git)
    snapshots = json.loads(restic(case, store, "restic-identity-enumerate", "snapshots", "--json",
                                  "--tag", "role=repository-identity").stdout)
    case.expect("one native Restic repository identity receipt", 1, len(snapshots))
    recovered_snapshot = snapshots[0]["id"]
    native_restic = restic(case, store, "restic-identity-read", "dump",
                           recovered_snapshot, "/identity.json").stdout
    recovered_restic = json.loads(native_restic)
    case.expect("Restic repository ID survives catalog loss", restic_id, recovered_restic)
    case.expect("instance identity survives catalog loss", instance, json.loads(instance_file.read_bytes()))
    case.expect("repository and instance IDs are independent", 3,
                len({recovered_git["repository"], recovered_restic["repository"], instance["instance"]}))
    case.row["limitations"].append(
        "Repository receipt uniqueness and clone/fork ownership policy remain open. Identity files are lab records."
    )
