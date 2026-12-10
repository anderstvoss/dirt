"""Phase 0 cases share the bounded smoke runner and its isolated command environment."""

import subprocess

from acquisition import filesystem, live, staging
from recovery import transactions, workspace_failures
from repository_identity import repository_identity
from fixtures import MIB
from fs_profiles import PROFILE_CASES
from identity import checksums
from mutations import mutate_snapshot
from native_lab import git_layouts, native_fidelity, restic_layouts


class Case:
    def __init__(self, root, invoke, repetition, row, profile=None):
        self.root = root
        self.invoke = invoke
        self.repetition = repetition
        self.row = row
        self.profile = profile

    def command(self, phase, *argv, **options):
        job = self.invoke(argv, **options)
        self.row["measurements"].append({
            "phase": phase, "wall_s": round(job.elapsed, 4), "user_s": job.user,
            "system_s": job.system, "peak_rss_kib": job.rss, "status": job.status,
        })
        return job

    def record(self, property_name, expected, observed, classification):
        self.row["observations"].append({
            "property": property_name, "expected": expected, "observed": observed,
            "classification": classification,
        })

    def expect(self, property_name, expected, observed, classification="exact"):
        self.record(property_name, expected, observed, classification)
        if expected != observed:
            raise ValueError(f"unexpected observation: {property_name}")


def run_cases(path, repetitions, selection, check_space, measure, env, *, profile=None):
    rows = []
    for name, (identifier, workload, operation) in CASES.items():
        if (selection and selection != name) or (profile and name not in PROFILE_CASES):
            continue
        for repetition in range(1, repetitions + 1):
            row = {
                "experiment": identifier, "subcase": name, "repetition": repetition,
                "workload": workload, "observations": [], "measurements": [], "limitations": [],
            }
            rows.append(row)
            folder = path / identifier / name / f"{repetition:02d}"
            try:
                check_space(path.parent, 16 * MIB)
                folder.mkdir(mode=0o700, parents=True)
                case = Case(folder, lambda argv, **options: measure(
                    env, folder / "time.txt", argv, **options), repetition, row, profile)
                operation(case)
            except (OSError, RuntimeError, ValueError, subprocess.SubprocessError) as error:
                row["error"] = str(error)
    return rows


CASES = {
    "native-fidelity": ("E01", "Byte encodings, Linux metadata and nested Git fixture", native_fidelity),
    "git-layouts": ("E06", "Two datasets and three captures, shared and split Git stores", git_layouts),
    "restic-layouts": ("E07", "Two datasets and three captures, paired and combined snapshots", restic_layouts),
    "live": ("E11", "Deterministic two-file generations and source mutation checkpoints", live),
    "staging": ("E11", "16 MiB linked, hardlinked, full copy and reflink staging", staging),
    "transactions": ("E11", "Synthetic journal, incomplete native backup, process kill and size cap", transactions),
    "workspace-failures": ("E11", "Single-file dirty release and staged materialization", workspace_failures),
    "repository-identity": ("E10", "Repository receipts and instance ID after catalog loss", repository_identity),
    "filesystem": ("E12", "Linux filename and normalization probes", filesystem),
    "mutations": ("E04", "8 MiB random and repeated inputs, insert/append/truncate/rename", mutate_snapshot),
    "checksums": ("E01", "Single streaming pass over 16 MiB of seeded random bytes", checksums),
}
