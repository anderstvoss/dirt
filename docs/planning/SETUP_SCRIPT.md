# Repository setup script plan

Add `scripts/setup.sh` as an idempotent local entry point for the hardening
files already in DIRT. Support Bash on Linux, macOS and Git Bash on Windows.
Read the repository root with Git and quote every path. Use `--check` to report
prerequisites and validation without changing local setup.

1. Confirm the script is running against the DIRT checkout and its tracked
   hooks, workflows, requirements lock and Rust toolchain file are present.
   Work in linked checkouts and paths with spaces. Fail on missing input.
2. Check Git, Python, Rustup, the pinned Rust version, Gitleaks, Cargo Audit
   and Cargo Deny. Print the missing tools. Use the repository's requirements
   lock to build or update a repo-local virtual environment with hash
   enforcement and no unstated dependencies.
3. Check the GitHub noreply identity. Use explicit per-checkout identity
   arguments when a change is needed. Point the checkout at `.githooks`
   and preserve a differently configured hooks path pending an explicit
   replacement request. Ensure the wrapper resolves the repo-local
   pre-commit interpreter or prints the activation command.
4. Run the pre-commit and pre-push stages. Show skipped checks and propagate
   failures. Offer fresh-mirror and history scans as explicit verification
   actions. Keep remote settings and visibility managed separately.

The script will consume committed files directly. It needs neither network
access to the template source nor credentials for it. Test first run and
repeat runs in disposable checkouts with spaces, a linked worktree, an existing
custom hooks path, missing tools and a failed gate. Verify a setup-only run leaves
the working tree clean and changes only the selected local Git configuration
and ignored virtual environment.
