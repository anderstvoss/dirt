#!/usr/bin/env bash
# Scan every local ref. Mirror and scan the remote separately before publication.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"
gitleaks git --no-banner --redact --log-opts='--all --full-history -m'
python3 scripts/history_guard.py --identities fail
