# Repository setup

Use Rust 1.95.0 via rustup and install Git, Python 3.13, Gitleaks 8.30.0,
Cargo Audit and Cargo Deny. Give commits a GitHub noreply identity.

```sh
python3 -m venv .venv
. .venv/bin/activate
python -m pip install --require-hashes --no-deps -r .github/requirements/pre-commit.txt
git config --local core.hooksPath .githooks
pre-commit run --all-files
pre-commit run --all-files --hook-stage pre-push
python -m unittest discover -s scripts/tests
scripts/deep-scan.sh
```

Run the full checklist on the actual publish candidate and on a separately
fetched mirror of the remote. Private workflows gate public-only jobs on
visibility. Hosted runner, security dashboard and protection checks require
public workflow observations. See [hardening checklist](HARDENING-CHECKLIST.md).

The [setup script plan](planning/SETUP_SCRIPT.md) covers wiring these files
into a checkout using only the copies committed in DIRT.
