#!/usr/bin/env bash
# Follow ordinary dependency edges, including transitively and across features
# and platforms. Native adapters are allowed in the coordinator's test graph.
set -euo pipefail
tree=$(cargo tree --locked -p dirt-local --edges normal --all-features --target all --prefix none --color never)
if grep -E '^(dirt-git|dirt-restic) ' <<< "$tree"; then
    echo 'dirt-local may use native adapters only through development dependencies.' >&2
    exit 1
fi
