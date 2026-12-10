# Restic adapter

The Linux adapter requires Restic 0.20.0 or later and GNU coreutils. Pass a
repository location, a user-supplied password file or command, and a
private scratch parent on a compatible filesystem. Password commands and
path-based backend locators should use absolute paths. Each public
operation probes and reports the Restic version.

On unprivileged Linux with Restic 0.20.0, passing the relative arguments
`data meta` from a private staging directory produced the tree roots
`/data` and `/meta`. A native restore with `--include /data` recovered the
tree. The separate Restic snapshot `paths` field contains absolute input
paths and can expose the scratch location to repository readers. It is
excluded from dirt identity and discovery. The adapter uses `--force` in
place of a parent. Restic 0.20.0 treats `--parent none` as an ID lookup.

## Verification and publication

Supply a quiescent source and a validated manifest from the same view.
The acquisition trait separates materialization from Restic. The Linux
provider runs `cp --archive --reflink=auto` for copy-on-write when supported
and falls back to copying. It preserves raw names, links and filesystem
metadata where allowed. The verifier checks both the source and the
staged copy, then checks a fresh restored tree and the metadata objects.
This is a verified copy, with no live filesystem snapshot guarantee.

The complete snapshot is written first. A second backup contains only
the record and digest. It has a pending role until a successful backup
and record readback, then an explicit retag publishes it. A Restic
failure with a snapshot ID returns that ID. Listing uses only published
records and their digest sidecars. Rebuild needs neither manifest nor
file payload. Native IDs are locators and can change on retag or copy.

Restore uses private staging next to the destination and installs data
after verification. Ownership mismatches include the numeric expected
and observed IDs and prevent installing the staged tree. The Linux
`Xattrs` trait implementation reports xattrs as unavailable. A manifest
that specifies xattrs therefore cannot produce a verified capture until
the platform reader is provided. Entries without a manifest xattr field
make no xattr fidelity claim. Birth times remain observations. Sparse
allocation, inode flags and cross-filesystem fidelity have no adapter
guarantee.

Serialize mutation for a given capture across callers and foreign tools.
The transaction journal and cross-process locks are tracked in #15. An
interrupted pending record is ignored by listing. The explicit
`forget_unpublished` operation accepts only a full complete snapshot ID
with no publication marker. Prune and maintenance cleanup of pending
records are separate operator decisions. Repository-wide Restic
retention can protect these snapshots with `--keep-tag dirt-v1`.

## Tests with Restic

```sh
DIRT_TEST_RESTIC="$(command -v restic)" cargo test --locked -p dirt-restic --test restic -- --ignored
```

Tests create synthetic repositories beneath `TMPDIR`. Run them as a
regular user with unprivileged user namespaces enabled for the ownership
test. The normal Rust test jobs run the
unit tests. Running the opt-in suite in CI would require provisioning a
checksum-verified Linux Restic binary and selecting a suitable filesystem
and an unprivileged runner.
