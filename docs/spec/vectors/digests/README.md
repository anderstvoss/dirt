# Structured digest vectors

Each accepted canonical encoding vector in the parent directory has a file
with the same name here. Each line is `KIND ALGORITHM:HEX` and ends in LF.
Manifest files list `content-tree` followed by `full-state`. Capture record
files list `record`. The vectors use the v1 schema and lowercase hex.

The core generated the expected digests. The following independent checks
use `sha256sum` over each ASCII prefix, one LF, and the fixture bytes
including their final LF. Run them from the parent vectors directory.

```sh
set -e

check_digest() {
    kind=$1
    input=$2
    expected=$3
    actual=$({ printf 'dirt/%s/v1\n' "$kind"; cat "$input"; } | sha256sum)
    test "$kind sha256:${actual%% *}" = "$(grep "^$kind " "digests/$expected")"
}

check_digest content-tree worked-projection.txt worked-full.txt
check_digest full-state worked-full.txt worked-full.txt
check_digest full-state worked-projection.txt worked-projection.txt
check_digest record record-merge.txt record-merge.txt
```

The first check uses the specification's metadata-free projection as its
input. The worked fixtures have identical content-tree digests and different
full-state digests.
