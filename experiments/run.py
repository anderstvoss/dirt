#!/usr/bin/env python3
"""Run the bounded Linux Git/Restic smoke profiles."""

import argparse
import csv
import hashlib
import json
import os
import platform
import shutil
import shlex
import signal
import subprocess
import tempfile
import sys
import time
import uuid
from dataclasses import dataclass
from pathlib import Path

from backends import Git, Restic
from fixtures import MIB, MUTATION_BYTES, fidelity, mutate, payload, stamp
from fs_profiles import PROFILE_CASES, PROFILES, dry_run, mounted_profile, require_profile
from phase0 import CASES, run_cases
from manifest import compare, inventory

SOURCE = Path(__file__).resolve().parents[1]
GIB = 1024**3
SEED = 701
MAX_DATASET = GIB
MAX_STORAGE = 10 * GIB
MIN_FREE = 15 * GIB


def footprint(root):
    apparent = allocated = 0
    for folder, directories, files in os.walk(root, followlinks=False):
        for name in directories + files:
            item = (Path(folder) / name).lstat()
            apparent += item.st_size
            allocated += 512 * item.st_blocks
    return apparent, allocated


def check_space(root, size):
    if size > MAX_DATASET:
        raise ValueError("dataset exceeds 1 GiB")
    # Allow for input, copied restores and unpacked/repacked history, plus
    # filesystem overhead for many small files.
    allowance = 20 * size + 64 * MIB
    used = max(footprint(root))
    if used + allowance > MAX_STORAGE or shutil.disk_usage(root).free - allowance < MIN_FREE:
        raise ValueError("insufficient experiment quota or free filesystem space")


def store_json(path, value):
    path.write_text(json.dumps(value, indent=2, sort_keys=True) + "\n", encoding="utf-8")


@dataclass
class Job:
    stdout: str | bytes
    elapsed: float
    user: float
    system: float
    rss: int
    status: int
    stderr: str


def measure(env, time_path, args, cwd=None, *, binary=False, input_data=None, statuses=(0,)):
    started = time.perf_counter()
    command = [env["DIRT_LAB_TIME"], "-q", "-f", "%U %S %M", "-o", str(time_path), "--", *args]
    with subprocess.Popen(command, cwd=cwd, env=env, start_new_session=True,
                          stdin=subprocess.PIPE if input_data is not None else subprocess.DEVNULL,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE) as process:
        try:
            stdout, stderr = process.communicate(input=input_data, timeout=120)
        except (subprocess.TimeoutExpired, KeyboardInterrupt):
            os.killpg(process.pid, signal.SIGKILL)
            process.communicate()
            raise
        stderr = stderr.decode("utf-8", errors="replace")
        if process.returncode not in statuses:
            raise RuntimeError(f"{args[0]} exited {process.returncode}: {stderr.strip()}")
    elapsed = time.perf_counter() - started
    user, system, rss = time_path.read_text().split()
    return Job(stdout if binary else stdout.decode("utf-8", errors="replace"),
               elapsed, float(user), float(system), int(rss), process.returncode, stderr)


def command_text(args, env=None):
    return subprocess.check_output(args, cwd=SOURCE, env=env, text=True, timeout=20).strip()


def source_version():
    digest = hashlib.sha256()
    for path in sorted(Path(__file__).parent.glob("*.py")):
        digest.update(path.name.encode() + b"\0" + path.read_bytes())
    return {
        "git_head": command_text(["git", "rev-parse", "HEAD"]),
        "dirty_experiment_tree": bool(command_text(["git", "status", "--porcelain", "--", "experiments"])),
        "harness_sha256": digest.hexdigest(),
    }


def cases(selection):
    if selection in ("all", "E01"):
        yield {"experiment": "E01", "workload": "fidelity", "size": 16 * MIB,
               "count": 1, "mutation": "rename-and-delete", "compressible": False}
    if selection in ("all", "E02"):
        for size, count in ((16, 1), (16, 256), (32, 16), (16, 16)):
            yield {"experiment": "E02", "workload": f"{size}MiB-{count}-files",
                   "size": size * MIB, "count": count, "mutation": "contiguous",
                   "compressible": False}
    if selection in ("all", "E03"):
        for compressible in (False, True):
            for mutation in ("contiguous", "dispersed"):
                content = "compressible" if compressible else "random"
                yield {"experiment": "E03", "workload": f"{content}-{mutation}",
                       "size": 16 * MIB, "count": 1, "mutation": mutation,
                       "compressible": compressible}


def run_backend(case, backend_name, folder, env, run_id, repetition, root, rows):
    check_space(root, case["size"])
    folder.mkdir(mode=0o700, parents=True)
    dataset = folder / "dataset"
    dataset.mkdir()
    payload(dataset, case["size"], case["count"], SEED, case["compressible"])
    unsupported = fidelity(dataset, env) if case["experiment"] == "E01" else []
    if case["experiment"] != "E01":
        stamp(dataset)
    store_json(folder / "fixture.json", {"case": case, "unsupported": unsupported})

    def invoke(args, cwd=None):
        return measure(env, folder / "time.txt", args, cwd=cwd)

    repository = folder / "repository"
    if backend_name == "git":
        backend = Git(invoke, repository, dataset)
    else:
        password_file = folder / "repository.access"
        fd = os.open(password_file, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
        with os.fdopen(fd, "w") as output:
            output.write(uuid.uuid4().hex + "\n")
        backend = Restic(invoke, repository, dataset, password_file)

    original = inventory(dataset)
    initial = sum(entry.get("size", 0) for entry in original.values())
    file_count = sum(entry["type"] == "file" for entry in original.values())

    def phase(name, operation, check=None, *, size=initial, count=file_count):
        before, allocated_before = footprint(repository)
        jobs = operation()
        apparent, allocated = footprint(repository)
        result = check() if check else None
        row = {
            "run_id": run_id, "experiment": case["experiment"], "workload": case["workload"],
            "backend": backend_name, "repetition": repetition, "phase": name, "seed": SEED,
            "dataset_file_bytes": size, "regular_file_count": count,
            "mutation": case["mutation"] if name == "capture-modified" else None,
            "modified_bytes": MUTATION_BYTES if name == "capture-modified"
            and case["experiment"] != "E01" else None,
            "wall_s": round(sum(job.elapsed for job in jobs), 3),
            "user_s": round(sum(job.user for job in jobs), 3),
            "system_s": round(sum(job.system for job in jobs), 3),
            "peak_rss_kib": max(job.rss for job in jobs),
            "repo_apparent_bytes": apparent, "repo_allocated_bytes": allocated,
            "apparent_growth_bytes": apparent - before,
            "allocated_growth_bytes": allocated - allocated_before,
            "workload_compressible": case["compressible"],
            "tree_equivalent": result["tree_equivalent"] if result else None,
            "payload_equivalent": result["payload_equivalent"] if result else None,
            "metadata_equivalent": result["metadata_equivalent"] if result else None,
        }
        rows.append(row)
        if result:
            store_json(folder / f"{name}-comparison.json", result)
        return result

    phase("capture-initial", backend.capture)
    phase("capture-unchanged", backend.capture)
    overlay = folder / "overlay"
    if case["experiment"] == "E01":
        overlay.mkdir()
        phase("restore-initial", lambda: backend.restore(overlay),
              lambda: compare(original, inventory(overlay)))
        (overlay / "unrelated.txt").write_text("preexisting\n", encoding="utf-8")
        (overlay / "note.txt").write_text("preexisting bytes and changed size\n", encoding="utf-8")
        store_json(folder / "original-initial.json", original)
    mutate(dataset, case)
    original = inventory(dataset)
    size = sum(entry.get("size", 0) for entry in original.values())
    count = sum(entry["type"] == "file" for entry in original.values())
    phase("capture-modified", backend.capture, size=size, count=count)
    restored = folder / "restored"
    restored.mkdir()
    clean = phase("restore-clean", lambda: backend.restore(restored),
          lambda: compare(original, inventory(restored)), size=size, count=count)
    if case["experiment"] == "E01":
        store_json(folder / "original-modified.json", original)
        store_json(folder / "restored-clean.json", inventory(restored))
        phase("restore-overlay", lambda: backend.restore(overlay),
              lambda: compare(original, inventory(overlay)), size=size, count=count)
        store_json(folder / "restored-overlay.json", inventory(overlay))
        if isinstance(backend, Restic):
            # Only this runner-created overlay is eligible for deletion mode.
            phase("restore-overlay-delete", lambda: backend.restore(overlay, delete_extras=True),
                  lambda: compare(original, inventory(overlay)), size=size, count=count)
    phase("git-gc" if backend_name == "git" else "restic-check", backend.maintain, size=size, count=count)

    if not clean["payload_equivalent"]:
        raise RuntimeError("clean restoration changed the payload")


def profile_space(root, _size):
    # The image supplies the hard limit. The fidelity fixtures are small.
    if shutil.disk_usage(root).free < 32 * MIB:
        raise ValueError("insufficient space on the filesystem profile")


def execute(root, selection, repetitions, timer, subcase=None, *, results_root=None, profile=None):
    space = profile_space if profile else check_space
    space(root, 16 * MIB)
    results = Path(tempfile.mkdtemp(prefix="run-", dir=results_root or root))
    path = results
    if profile:
        path = root / results.name
        path.mkdir(mode=0o700)
    print(results, flush=True)
    store_json(path / ".dirt-lab-run.json", {"run_id": path.name, "format": 2 if selection == "phase0" else 1})
    work_env = {
        "PATH": os.environ["PATH"], "HOME": str(path), "TMPDIR": str(path),
        "XDG_CONFIG_HOME": str(path), "LC_ALL": "C", "TZ": "UTC",
        "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": os.devnull,
        "GIT_AUTHOR_NAME": "DIRT Lab", "GIT_COMMITTER_NAME": "DIRT Lab",
        "GIT_AUTHOR_EMAIL": "lab@users.noreply.github.com",
        "GIT_COMMITTER_EMAIL": "lab@users.noreply.github.com",
        "DIRT_LAB_TIME": timer,
    }
    metadata = {
        "schema_version": 1, "run_id": path.name, "source": source_version(),
        "cache": "warm/uncontrolled OS cache; Restic cache disabled",
        "host": {"system": platform.system(), "kernel_release": platform.release(),
                 "machine": platform.machine(), "logical_cpus": os.cpu_count(),
                 "distribution": platform.freedesktop_os_release().get("PRETTY_NAME"),
                 "filesystem": command_text(["stat", "-f", "-c", "%T", str(root)])},
        "backend_versions": {name: command_text(command, work_env) for name, command in {
            "git": ["git", "--version"], "restic": ["restic", "version"],
        }.items()},
        "backend_settings": {"git": Git.settings, "restic": Restic.settings},
        "repetitions": repetitions, "errors": [], "unsupported": [],
    }
    metadata["reproduction_command"] = shlex.join([sys.executable, "experiments/run.py", *sys.argv[1:]])
    metadata["host"].update({
        "mount_profile": command_text(["findmnt", "-T", str(path), "-no", "FSTYPE,OPTIONS"]),
        "effective_uid": os.geteuid(),
        "effective_gid": os.getegid(),
        "effective_capabilities": next(
            line.split()[1] for line in Path("/proc/self/status").read_text().splitlines()
            if line.startswith("CapEff:")
        ),
    })
    if selection == "phase0":
        metadata["schema_version"] = 2
        if not profile:
            metadata["backend_versions"]["b3sum"] = command_text(["b3sum", "--version"], work_env)
        metadata["workload_budget"] = {
            "max_case_input_bytes": 16 * MIB,
            "estimated_root_limit_bytes": PROFILES[profile].size_mib * MIB if profile else MAX_STORAGE,
            "minimum_free_bytes": 32 * MIB if profile else MIN_FREE,
            "command_timeout_seconds": 120,
        }
        metadata["cases"] = run_cases(path, repetitions, subcase, space, measure, work_env, profile=profile)
        metadata["errors"] = [row["error"] for row in metadata["cases"] if "error" in row]
        store_json(results / "results.json", metadata)
        return bool(metadata["errors"])
    metadata["cache"] += "; backend order alternates by case and repetition"
    rows = []
    for index, case in enumerate(cases(selection)):
        for repetition in range(1, repetitions + 1):
            order = ("git", "restic") if (index + repetition) % 2 else ("restic", "git")
            for backend in order:
                folder = path / case["experiment"] / case["workload"] / f"{repetition:02d}" / backend
                try:
                    run_backend(case, backend, folder, work_env, path.name, repetition, root, rows)
                except (OSError, RuntimeError, ValueError, subprocess.SubprocessError) as error:
                    metadata["errors"].append({
                        "case": case["workload"], "backend": backend,
                        "repetition": repetition, "message": str(error),
                    })
                fixture = folder / "fixture.json"
                if fixture.is_file():
                    limitations = json.loads(fixture.read_text())["unsupported"]
                    for item in limitations:
                        if item not in metadata["unsupported"]:
                            metadata["unsupported"].append(item)
    store_json(path / "results.json", {**metadata, "measurements": rows})
    if rows:
        with (path / "results.csv").open("w", newline="", encoding="utf-8") as output:
            writer = csv.DictWriter(output, fieldnames=list(rows[0]))
            writer.writeheader()
            writer.writerows(rows)
    return bool(metadata["errors"])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--lab-root", required=True, type=Path, help="dedicated external runs directory")
    parser.add_argument("--experiment", choices=("all", "E01", "E02", "E03", "phase0"), default="all")
    parser.add_argument("--case", choices=CASES, help="select one Phase 0 subcase")
    parser.add_argument("--repetitions", type=int, default=1)
    parser.add_argument("--time", default="/usr/bin/time", help="path to the GNU time executable")
    parser.add_argument("--fs-profile", choices=PROFILES, help="use a disposable Linux filesystem image")
    parser.add_argument("--dry-run", action="store_true", help="print the profile plan without creating an image")
    args = parser.parse_args()
    if args.dry_run and not args.fs_profile:
        parser.error("--dry-run requires --fs-profile")
    if args.fs_profile and args.experiment == "all":
        args.experiment = "phase0"
    if args.fs_profile and (args.experiment != "phase0" or args.case not in (None, *PROFILE_CASES)):
        parser.error("--fs-profile supports only the native-fidelity and filesystem Phase 0 cases")
    if args.case and args.experiment != "phase0":
        parser.error("--case requires --experiment phase0")
    if platform.system() != "Linux":
        parser.error("the current smoke profiles require a native Linux filesystem")
    if not 1 <= args.repetitions <= 5:
        parser.error("smoke repetitions must be between 1 and 5")
    root = args.lab_root.resolve()
    existing_parent = next(path for path in (root, *root.parents) if path.is_dir())
    git_context = subprocess.run(
        ["git", "-C", str(existing_parent), "rev-parse", "--git-dir"],
        env={key: value for key, value in os.environ.items() if not key.startswith("GIT_")},
        capture_output=True, check=False,
    )
    if root.is_relative_to(SOURCE) or SOURCE.is_relative_to(root) or git_context.returncode == 0:
        parser.error("the lab root must be outside Git checkouts and must not contain the source")
    if args.dry_run:
        print(dry_run(args.fs_profile, root, (args.case,) if args.case else PROFILE_CASES))
        return 0
    if args.fs_profile:
        try:
            require_profile(args.fs_profile)
        except ValueError as error:
            parser.error(f"profile unavailable: {error}")
    commands = ["git", "restic", "setfacl", "findmnt", args.time]
    if args.experiment == "phase0" and not args.fs_profile:
        commands.append("b3sum")
    for command in commands:
        if not shutil.which(command):
            parser.error(f"required executable missing: {command}")
    timer = str(Path(shutil.which(args.time)).resolve())
    if "GNU Time" not in command_text([timer, "--version"]):
        parser.error("GNU time is required")
    root.mkdir(mode=0o700, parents=True, exist_ok=True)
    # Serialize runs and quota accounting for this root. No tree cleanup is provided.
    lock = root / ".active-run"
    with lock.open("x", encoding="utf-8") as handle:
        handle.write(f"{os.getpid()}\n")
    try:
        if args.fs_profile:
            if shutil.disk_usage(root).free < MIN_FREE + PROFILES[args.fs_profile].size_mib * MIB:
                parser.error("insufficient host space for the profile image")
            try:
                with mounted_profile(args.fs_profile, root) as mounted:
                    return execute(mounted.lab, "phase0", args.repetitions, timer, args.case,
                                   results_root=root, profile=args.fs_profile)
            except (OSError, RuntimeError, ValueError, subprocess.SubprocessError) as error:
                parser.exit(1, f"filesystem profile failed: {error}\n")
        return execute(root, args.experiment, args.repetitions, timer, args.case)
    finally:
        lock.unlink()


if __name__ == "__main__":
    raise SystemExit(main())
