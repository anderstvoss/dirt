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


## Linux opt-in testing

See the [Linux test matrix](LINUX-OPT-IN.md) for requirements, the hosted
exclusion and local reproduction of the ordinary and root lanes.

## GitHub protections

Changes to `main` go through pull requests and squash merges. The branch
rules prevent deletion and force pushes, require linear history and enforce
the observed GitHub Actions checks. These cover Rust lint and native builds,
policy and disclosure, Python tests, dependency review, the supply-chain
audit, Gitleaks, both CodeQL analyses, SARIF upload and the CodeQL result.
Keep pull request branches up to date with `main`. Use the project CODEOWNERS file to route
reviews. Independent approval is optional while there is one maintainer.

Release tags matching `v*` are protected against modification and deletion.
Dependabot security alerts and updates, secret scanning, push protection and
private vulnerability reporting are enabled. The default Actions token is
read-only and cannot approve pull requests. SBOM and Scorecard are verified
on the default branch and run independently of PR merge requirements.
