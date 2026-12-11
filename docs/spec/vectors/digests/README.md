# Structured digest vectors

Each accepted canonical encoding vector in the parent directory has a file
with the same name here. Each line is `KIND ALGORITHM:HEX` and ends in LF.
Manifest files list `content-tree` followed by `full-state`. Capture record
files list `record`. Observations and provenance use their respective object names. The vectors use
the v1 schema and lowercase hex.

The following independent checks use `sha256sum` over each ASCII prefix,
one LF, and the fixture bytes including their final LF. Run them from the
parent vectors directory.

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
check_digest content-tree worked-projection.txt ownership-only.txt
check_digest full-state ownership-only.txt ownership-only.txt
check_digest record record-root.txt record-root.txt
check_digest record record-merge.txt record-merge.txt
check_digest record record-linear.txt record-linear.txt
check_digest record record-without-observations.txt record-without-observations.txt
check_digest record record-with-observations.txt record-with-observations.txt
check_digest observations observations.txt observations.txt
check_digest observations observations-availability.txt observations-availability.txt
check_digest provenance provenance.txt provenance.txt
check_digest record record-with-provenance.txt record-with-provenance.txt
check_digest record record-provenance-only.txt record-provenance-only.txt
```

Both content-tree checks use the specification's metadata-free projection
as input. The worked full-state, projected and ownership-only fixtures have
identical content-tree digests and distinct full-state digests.
