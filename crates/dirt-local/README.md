# Local operations

`dirt-local` coordinates Linux capture, publication and restore. Supply a
dedicated private state directory under an existing parent and reuse the
same state directory across cooperating processes.

## Storage roles

Installed records, bundles, seals and the history index belong to the catalog.
The payload directory is the default local placement. They share the existing
atomic capture installation. The transaction staging owner manages per-operation
work, backend scratch and sibling restore staging. Capture cancellation moves
an authorized unpublished object set from its installed directory into that
operation's scratch before deletion.

Use `Local::placement` to inventory installed local payload and complete
native pairs at registered destinations. Existing installations without a
registry inventory their caller-supplied bindings. A committed native pair
can be placed while the coordinator still reports a pending publication.
Repository verification checks native bytes separately. The [storage role
measurements](../../ARCHITECTURE.md#local-storage-roles) include the existing
Restic cache and show readback separately from other scratch.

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
| Capture | Intent → acquiring and acquisition report → acquired → sealed → store published → done | The durable seal binds exact objects. Install the same set by no-replace rename. |
| Restic publish | Seal-bound intent and two independent host tokens → complete snapshot → verified → record snapshot → indexed → done | The native record snapshot commits publication. Local availability also requires index and journal completion. |
| Git publish | Seal-bound intent and repository binding → complete OID → capture ref → verified → record ref → verified transfer per configured legacy target → indexed → done | The record ref commits native publication. The index and done phase certify coordinator completion. |
| Restore | Intent with explicit destination → verified native objects bound to a restore seal → materialized and verified → moved → done | Atomically rename the staged tree into place and sync both affected directories. |
| Cancel capture | Cancelling → discard authorized native orphans → discarding → cancelled | A read-only reconciliation first rules out a native record marker in every registered destination. |

Journal v4 carries the publication seal digest apart from the adapter
discriminator, payload version and hex-encoded native recovery payload.
The reader supports v1 through v3. Legacy publications adopt a seal from
verified retained store objects before replay. Each adapter validates its
payload and checkpoint history. Compaction emits v4 and retains live
operations plus sealed capture and completed publication evidence.
Every line repeats the immutable operation identifiers and carries a SHA-256
checksum and a per-operation sequence. Local paths use hex-encoded native bytes.
Only the final LF-free fragment can be discarded. A complete line with a bad
checksum, format, sequence or transition stops replay with a typed error.
Append uses `fdatasync` and directory `fsync`. Catalog and journal replacement
write a private temporary file, `fsync` it, rename it and `fsync` its parent.

The coordinator writes `seal` alongside the record, its canonical bundles
and its payload directory in the operation's staged store. The seal contains
the capture ID, canonical record bytes and digest, the filesystem and capture
part digests, and the size and digest of each distinct file payload, including
empty files. It syncs the complete object set before journaling the seal digest.
After seal, a recovery or retry installs or reads those objects exactly, even
if the source changed or vanished. An interrupted pre-seal acquisition can
retry with different parents and options. The record's `captured` field keeps
the reservation time. Capture provenance records the accepted acquisition's
start and end, and the local journal preserves retry configuration and timing.

`cancel_capture` takes the capture ID. Before seal it removes the private
scratch. After seal it reconciles all registered destinations and refuses
with their IDs if a native record marker exists. It also refuses when a
destination cannot be reconciled, a complete native object has no matching
authorization, or a local record references the capture as a parent. With
all destinations clear, it removes owned unpublished state through the
relevant adapter's orphan cleanup and removes the local sealed objects.
A durable cancellation phase prevents concurrent coordinator replay from
publishing the discarded candidate. Local payload retention is the default
for completed captures. Remote-only capture, the pending-data contract
and multi-destination thresholds are deferred to the 2/3 review. A catalog
rebuilt from verified records can still
list a historical capture when its file data is unavailable. `read_capture`
requires and verifies that data.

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
Both coordinator paths verify the staged tree before installation.
Reportable filesystem differences include denied devices and observed
sparse allocation changes. The coordinator preserves captured sparse maps
by default. `restore_with_allocation` accepts `SparsePolicy::Dense`
independently of the chosen destination replacement policy. Restore and
moved-tree recovery return a
`FidelityReport` with repository integrity, byte fidelity, filesystem
fidelity and acquisition coverage. An error exposes any restore fidelity
evidence through `fidelity_report()`. If a Git pair is missing, recovery cancels the journaled staging
attempt. Restic checks for the pair while resolving the dataset, before it
creates an intent. Repository catalogs can be rebuilt from record markers
when the complete object is missing. Git exposes missing refs through native
inventory. Restic detects a missing role for a known publication through its
destination index and snapshot inventory.

## Locking and limits

The installation lock serializes journal, registry and catalog mutation.
Capture, publication and cancellation share a per-dataset lock. Registry
membership changes are serialized with cancellation. Restore locks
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
restores against the same manifest. Sparse fixtures check exact bytes and
allocation on ext4, legacy manifests, and path-specific filesystem
degradation when callers select dense allocation. Restic cases require a
Restic 0.20.0 binary, ext4 scratch outside the checkout and private Linux
namespaces.

```sh
cargo test --locked -p dirt-local
DIRT_TEST_RESTIC="$(command -v restic)" cargo test --locked -p dirt-local -- --ignored
```

Capture and publication carry FIFO and device entries in the filesystem
part. A journaled restore records the paths of devices denied by
`mknodat` before installing the tree. Recovery verifies the installed tree
and surfaces the same partial result.

`RestorePolicy::PreserveEmptyRoot` preserves the existing empty target's
attributes through atomic exchange and recovery. A missing destination uses
captured root attributes. The filesystem report names differences introduced
by preservation.
