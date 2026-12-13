# Local operations

`dirt-local` coordinates Linux capture, publication and restore. Supply a
dedicated private state directory under an existing parent and reuse the
same state directory across cooperating processes.

## Repository registry

Register a stable `RepositoryId` with `register_repository`. Supply a Git
device/inode binding digest or a Restic native repository identifier.
The registration also declares the backend kind, endpoint, executor,
capabilities and optional display label. A local or mounted endpoint uses
an absolute native path. Network declarations accept a structured URL with
no user information, query or fragment. Supply all credentials and
process configuration separately in repository handles passed to
`Local::open`. Pass a single map from `RepositoryId` to boxed
`RepositoryBackend` implementations. Trait objects let one installation
hold a mix of native backends. The boxes can own a small adapter wrapper
that borrows a caller-owned handle. Binding checks the native locator and
fingerprint.
A changed repository returns `DestinationBinding`.

The `repositories` file is canonical UTF-8 with LF endings. It begins with
`dirt-repository-registry 1`. Each subsequent row has the ID, backend,
endpoint, executor, fingerprint, ordered capability tokens, locator and
label separated by spaces. Locators and labels are lowercase hex of their
native bytes and UTF-8 bytes respectively. A dash represents an absent label or empty capability set.
Rows follow logical ID order and the final line carries a SHA-256 checksum
of the preceding bytes. Replacement runs under the installation lock,
syncs the temporary file, renames it and syncs the parent directory. The
incomplete temporary file is discarded on re-open.

List registrations with `repositories`, update a label with
`relabel_repository` and remove one with `unregister_repository`. Unregister
requires that every operation referencing the ID has reached a terminal
phase. Native objects, refs and snapshots remain in the native repositories.
Publications and restores select an explicit repository ID. The same binding map works on installations with an absent registry. Once the registry exists, all supplied handles must match an
entry. New registry-backed publications cannot use the legacy replication
map. A matching legacy map can still recover a journaled operation.
A Git network locator is a declaration only. Git publication bindings use a
local or mounted bare repository. Native direct and network transfer
mechanisms are documented in [the Git adapter](../dirt-git/README.md).

The common operations include publication, record-only enumeration,
pair presence, verified retrieval for restore, publication recovery and
cleanup of an explicitly authorized orphan. A successful presence query
only establishes presence of the selected pair members. Use
`verify_repository_capture` to verify all logical objects and payload bytes.
## Operation phases

| Operation | Journal phases in order | Commit |
| --- | --- | --- |
| Capture | Intent with `CaptureStart` → acquired and spooled → validated → store published → done | Install the capture directory with its verified record, metadata parts and file data. |
| Restic publish | Intent with two independent Restic host tokens → complete snapshot with ID → verified → record snapshot with ID → indexed → done | A verified record snapshot commits the native pair. Local availability requires the destination index and journal completion. |
| Git publish | Intent with repository and remote bindings → complete OID → capture ref → verified → record ref → verified transfer per remote → indexed → done | A verified record ref marks native publication. The local index and done phase certify completion across configured remotes. |
| Restore | Intent with explicit destination → native data restored into staging → materialized and verified → moved → done | Atomically rename the staged tree into place and sync both affected directories. |

One shared UTF-8 journal lets compaction replace the complete log atomically.
Version 3 uses one publish intent and one restore intent. Their recovery
data carries an adapter discriminator, payload version and hex-encoded
payload. The reader normalizes v1 and v2 lines into those same intents.
A bound backend validates its own recovery payload and checkpoint sequence.
A malformed pending payload produces a typed recovery failure and remains
in the journal. Compaction emits v3 for surviving operations.
Every line repeats the immutable operation identifiers and carries a SHA-256
checksum and a per-operation sequence. Local paths use hex-encoded native bytes.
Only the final LF-free fragment can be discarded. A complete line with a bad
checksum, format, sequence or transition stops replay with a typed error.
Append uses `fdatasync` and directory `fsync`. Catalog and journal replacement
write a private temporary file, `fsync` it, rename it and `fsync` its parent.

The scanner stages one accepted view. The coordinator syncs the per-capture
payload before the store's no-replace directory install. A process that dies
before install leaves a retryable intent and private work to remove. After
install, recovery verifies the store's record, parts and all payloads before
completing the operation. `retry_capture` reuses the original ID and time.
Supply the same acquisition policy and parents. The successful attempt's own
time remains in provenance. The catalog is derived from verified store records,
including records that have no locally available file data. `read_capture`
requires and verifies the file data. `compact` removes terminal operations
and retains unresolved and retryable intents.

Restic uses its existing level-2 tag sets, snapshot host tokens and immutable
capture objects. The journal reserves tokens before invoking either native
backup. Recovery binds snapshots to the native repository identity, exact dirt
tags and the journaled host tokens. It can rediscover an ID even when the
coordinator died before writing it. `ResumePublication` re-verifies the complete
snapshot, recovers or writes the record marker and updates the index.
`ReportOrphans` reports a complete snapshot with no publication marker.
It still repairs an indexed or recorded publication. When Restic reports an
incomplete backup, recovery can report its orphan without promoting it.
`cleanup_orphan`
requires the operation and exact snapshot ID, and durably records that
authorization before invoking Restic. There is no prune. Each destination can
be available, partial or failed independently. Recovery reports a missing backend registration or a backend verification failure as a typed result.

The Git driver recovers immutable refs under
`refs/dirt/` using the journal's exact capture ID. The coordinator can return
the complete OID for authorized orphan deletion. Network and direct replication
use the same per-remote completion phase. See [the Git adapter](../dirt-git/README.md).

Restores use a private sibling directory, marked with a local user xattr.
Each adapter retrieves a verified record, linked parts and payloads before
the coordinator materializes the tree. Linux no-replace rename protects an
absent destination by default. Supply `RestorePolicy::ReplaceEmpty` to
`restore_from_repository` to authorize replacement of an empty directory.
The kernel refuses to replace a nonempty directory or a non-directory
entry. Once the
verified staged tree is renamed, its absence from owned staging lets recovery
record the move before reading the destination. Rollback durably enters its
cleanup phase before deleting verified staging. Intent reserves a previously
absent sibling name. If a process dies between creating that directory and
setting the marker, recovery can remove the empty reservation. It requires
the marker before removing staging contents. A restore filesystem must
support user xattrs, directory sync and the required rename operation.
Both coordinator paths accept exact verification or typed device creation
denials. If a Git pair is missing, recovery cancels the journaled staging
attempt. Restic checks for the pair while resolving the dataset, before it
creates an intent. Repository catalogs can be rebuilt from record markers
when the complete object is missing. Git exposes missing refs through native
inventory. Restic detects a missing role for a known publication through its
destination index and snapshot inventory.

## Locking and limits

The installation lock serializes journal, registry and catalog mutation. Capture locks
are per dataset. Publish locks are per capture and destination. Restore locks
are per explicit filesystem destination, so different destinations can proceed
concurrently. All are kernel advisory `flock` locks. Keep the lock files in
place. The kernel releases the lock when the last associated descriptor closes.
Scoped Restic subprocesses inherit the operation lock, so recovery skips an
operation while its surviving subprocess still holds it. In a multithreaded caller,
another thread can fork while a lock descriptor is open. The forked child can
keep the lock alive after the parent closes its descriptor, until the child
execs and closes its close-on-exec copy or exits. `Busy` can therefore be
transient. Inspect the `RecoveryReport` even when `open` succeeds and run
recovery again later for busy operations.

The Linux implementation assumes trusted callers, a private installation
directory and filesystem support for the durability operations. Live scanning
detects mutations without establishing an atomic view. Native repository
persistence follows the configured backend's write semantics. Tests use actual
process death on ext4. Physical power-loss testing, other OS support, workspace
leases and cross-repository transactions are separate work.

## Validation

The ordinary Rust tests run the capture, journal, catalog, compaction, lock,
storage exhaustion and permission cases. The inherited-lock fixture uses
Python 3 to synchronize the fork and exec with recovery. The shared conformance
suite exercises the ordinary Git lane and the opt-in Restic lane. It covers
per-destination status, record-only catalog recovery, missing pairs, protected
orphan cleanup, independent datasets and exact Linux restore of the supported
metadata. A mixed-backend case publishes one capture to both and checks both
restores against the same manifest. The sparse fixture checks file bytes.
Sparse extent fidelity is tracked in #81. Restic cases require a Restic
0.20.0 binary, ext4 scratch outside the checkout and private Linux namespaces.

```sh
cargo test --locked -p dirt-local
DIRT_TEST_RESTIC="$(command -v restic)" cargo test --locked -p dirt-local -- --ignored
```

Capture and publication carry FIFO and device entries in the filesystem
part. A journaled restore records the paths of devices denied by
`mknodat` before installing the tree. Recovery verifies the installed tree
and surfaces the same partial result.
