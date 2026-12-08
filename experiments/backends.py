"""The lab invokes native executables without involving shell parsing."""

import json


class Git:
    settings = {
        "object_format": "sha1",
        "compression": "Git defaults",
        "gc_auto": 0,
        "restore": "checkout-index; overlay preserves extras",
    }

    def __init__(self, invoke, repository, dataset):
        self.invoke = invoke
        self.repository = repository
        self.dataset = dataset
        self.invoke(["git", "init", "-q", "--bare", "--object-format=sha1",
                     "--initial-branch=main", str(repository)])

    def run(self, *args, worktree=None):
        return self.invoke([
            "git", "--git-dir", str(self.repository),
            "--work-tree", str(worktree or self.dataset),
            "-c", "core.autocrlf=false", "-c", "core.symlinks=true",
            "-c", "core.filemode=true", "-c", "gc.auto=0",
            "-c", "maintenance.auto=false", *args,
        ])

    def capture(self):
        return (self.run("add", "--all"), self.run("commit", "-q", "--allow-empty", "-m", "lab capture"))

    def restore(self, target):
        return (self.run("checkout-index", "--all", "--force", worktree=target),)

    def maintain(self):
        return (self.run("gc"),)


class Restic:
    settings = {
        "repository_version": 2,
        "compression": "auto",
        "cache": "off",
        "restore": "default overlay; sparse restore explicitly requested",
        "backup": "relative root and stable synthetic hostname",
    }

    def __init__(self, invoke, repository, dataset, password_file):
        self.invoke = invoke
        self.repository = repository
        self.dataset = dataset
        self.password_file = password_file
        self.run("init", "--repository-version", "2")

    def run(self, *args, cwd=None):
        return self.invoke([
            "restic", "--repo", str(self.repository), "--password-file",
            str(self.password_file), "--no-cache", "--compression", "auto", *args,
        ], cwd=cwd)

    def capture(self):
        job = self.run("backup", "--json", "--host", "dirt-lab", ".", cwd=self.dataset)
        summaries = [result for line in job.stdout.splitlines()
                     if (result := json.loads(line)).get("message_type") == "summary"]
        if len(summaries) != 1:
            raise ValueError("expected one Restic backup summary")
        # Unchanged captures can still create a new snapshot. Use the snapshot ID
        # from backup, so verification always tests this operation's output.
        self.snapshot = summaries[0]["snapshot_id"]
        return (job,)

    def restore(self, target, *, delete_extras=False):
        options = ["--delete"] if delete_extras else []
        return (self.run("restore", self.snapshot, "--target", str(target), "--sparse", *options),)

    def maintain(self):
        return (self.run("check"),)
