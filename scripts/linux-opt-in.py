"""Run the Linux test matrix from a Cargo-built executable inventory."""

import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import unittest


ROOT_CASES = (
    "root_trusted_xattr_round_trip",
    "root_security_capability_round_trip",
    "root_device_round_trip",
)
HOSTED_EXCLUSIONS = {
    "root_security_selinux_round_trip": "Ubuntu runner images lack a relabel-capable SELinux policy",
}
SUMMARY = re.compile(r"test result: ok\. (\d+) passed; 0 failed; (\d+) ignored;")


def run(args):
    result = subprocess.run(args, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    return result.returncode, result.stdout


def sanitized(output):
    for key, replacement in (
        ("GITHUB_WORKSPACE", "<checkout>"),
        ("TMPDIR", "<scratch>"),
        ("RUNNER_TEMP", "<runner-temporary>"),
        ("HOME", "<home>"),
    ):
        value = os.environ.get(key)
        if value and value != "/":
            output = output.replace(value, replacement)
    return output


def checked(args):
    code, output = run(args)
    if code:
        raise SystemExit(sanitized(output))
    return output


def build(plan):
    command = ["cargo", "test", "--locked", "--workspace", "--all-features",
               "--no-run", "--quiet", "--message-format=json"]
    root_source = Path.cwd() / "crates/dirt-restic/tests/restic.rs"
    with subprocess.Popen(command, stdout=subprocess.PIPE, text=True) as cargo:
        suites = {}
        for line in cargo.stdout:
            event = json.loads(line)
            if event["reason"] == "compiler-message":
                sys.stderr.write(sanitized(event["message"]["rendered"] or ""))
            if (event["reason"] == "compiler-artifact" and event["profile"]["test"]
                    and event["executable"]):
                suites[event["executable"]] = {
                    "name": event["target"]["name"],
                    "root_suite": Path(event["target"]["src_path"]) == root_source,
                }
        if cargo.wait():
            raise SystemExit("Cargo test build failed")
    if sum(suite["root_suite"] for suite in suites.values()) != 1:
        raise SystemExit("Expected exactly one Restic integration test executable")
    plan.write_text(json.dumps(suites))


def list_tests(executable, flags=()):
    return {line.removesuffix(": test")
            for line in checked([executable, "--list", *flags]).splitlines()
            if line.endswith(": test")}


def run_suite(args, expected, label):
    code, output = run(args)
    summaries = SUMMARY.findall(output)
    soft_skip = re.search(r"\bskipped\b", output, re.IGNORECASE)
    if code or not summaries or summaries[-1] != (str(expected), "0") or soft_skip:
        raise SystemExit(f"{label} failed or skipped tests (expected {expected} passes)\n{sanitized(output)}")
    print(f"{label}: {expected} passed", flush=True)


def preflight():
    required = set(os.environ.get("DIRT_TEST_REQUIRE", "").split(","))
    prerequisites = (
        ("ordinary", lambda: os.geteuid() != 0),
        ("ext4", lambda: checked(["findmnt", "-n", "-o", "FSTYPE", "-T", os.environ["TMPDIR"]]).strip() == "ext4"),
        ("group", lambda: any(gid != os.getegid() for gid in os.getgroups())),
        ("userns", lambda: run(["unshare", "--user", "--map-root-user", "--mount", "--uts", "true"])[0] == 0),
        ("restic", lambda: checked([os.environ["DIRT_TEST_RESTIC"], "version"]).startswith("restic 0.20.0 ")),
        ("gnu-time", lambda: "GNU Time" in checked(["time", "--version"])),
        ("git", lambda: checked(["/usr/bin/git", "version"]).startswith("git version ")),
        ("ssh", lambda: all(os.access(path, os.X_OK) for path in
                            (os.environ.get("DIRT_TEST_SSHD", "/usr/sbin/sshd"),
                             "/usr/bin/ssh", "/usr/bin/ssh-keygen"))),
        ("https", lambda: all(os.access(path, os.X_OK) for path in
                              ("/usr/bin/openssl", "/usr/bin/python3", "/usr/bin/unshare"))),
    )
    for requirement, probe in prerequisites:
        if requirement in required and not probe():
            raise SystemExit(f"required {requirement}: runner preflight failed")


def unprivileged(suites):
    preflight()
    ordinary = ignored = 0
    for executable, suite in suites.items():
        excluded = set(ROOT_CASES) | HOSTED_EXCLUSIONS.keys() if suite["root_suite"] else set()
        gated = list_tests(executable, ("--ignored",))
        if excluded - gated:
            raise SystemExit("The root or hosted-exclusion list disagrees with the Restic harness")
        tests = list_tests(executable)
        expected = len(tests - excluded)
        args = [executable, "--include-ignored", "--nocapture"]
        for case in sorted(excluded):
            args.extend(["--skip", case])
        run_suite(args, expected, suite["name"])
        ignored += len(gated - excluded)
        ordinary += len(tests - gated)
    for name, reason in HOSTED_EXCLUSIONS.items():
        print(f"Hosted exclusion {name}: {reason}", flush=True)
    result = unittest.TextTestRunner(verbosity=1).run(unittest.defaultTestLoader.discover("experiments/tests"))
    if not result.wasSuccessful() or result.skipped:
        raise SystemExit("Required Python lab tests failed or skipped")
    print(f"Ordinary user total: {ordinary} ordinary Rust, {ignored} opt-in Rust, "
          f"{result.testsRun} Python passed", flush=True)


def root(suites):
    executable, = (path for path, suite in suites.items() if suite["root_suite"])
    if set(ROOT_CASES) - list_tests(executable, ("--ignored",)):
        raise SystemExit("The root test list disagrees with the Restic harness")
    env = [
        "PATH=/usr/sbin:/usr/bin:/sbin:/bin",
        "LC_ALL=C",
        f"HOME={os.environ['DIRT_TEST_ROOT_HOME']}",
        f"TMPDIR={os.environ['TMPDIR']}",
        f"DIRT_TEST_RESTIC={os.environ['DIRT_TEST_RESTIC']}",
        "DIRT_TEST_REQUIRE=root",
    ]
    for case in ROOT_CASES:
        run_suite(
            ["sudo", "--non-interactive", "env", "-i", *env,
             executable, "--ignored", "--exact", case, "--nocapture"],
            1,
            case,
        )
    print(f"Real root total: {len(ROOT_CASES)} Rust passed", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("phase", choices=("build", "unprivileged", "root"))
    parser.add_argument("plan", type=Path)
    args = parser.parse_args()
    if args.phase == "build":
        build(args.plan)
        return
    suites = json.loads(args.plan.read_text())
    (root if args.phase == "root" else unprivileged)(suites)


if __name__ == "__main__":
    main()
