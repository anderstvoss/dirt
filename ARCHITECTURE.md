# Dirt architecture

Dirt (DIrectory Revision Tree) captures, preserves and restores opaque filesystem states independently of storage backend. The first buildout is Linux-first Rust, exercised on x86-64 and ARM64. Native Windows (x86-64 and ARM64) and macOS (ARM64) filesystem support is tracked in [#45](https://github.com/anderstvoss/dirt/issues/45). Restic and Git native executables are the initial engines. This document records owner directions and provisional contracts and identifies implemented capabilities. See [decision register](docs/planning/OPEN_DECISIONS.md), [roadmap](docs/planning/ROADMAP.md) and [experiment registry](docs/experiments/EXPERIMENT_PLAN.md). Latest issue decisions supersede earlier recovered requirements.

## Scope and non-goals

Dirt manages modest, frequently changing, high-value filesystem trees whose history matters: saves, application configuration and profiles, documents and CAD project variants. It is not a universal persistence layer. Outside default scope: ordinary deployment configuration, operational databases and live database files, secrets and credentials, reproducible software installations, caches and scratch directories, state owned by a cloud provider or another synchronization service, full-system and VM disk images, and large application or game installations. A consumer may still capture such a tree explicitly; dirt then gives it no special handling or default policy. Filesystem content merging is research only.

Expose composable capabilities, not fixed lifecycle types: dataset create/import, materialize/release, capture, ancestry/fork/label/select, inspect/compare, repository attach/replicate/reconcile, retention/pin and observe. Consumer scenarios such as a disposable workspace, a shared baseline or a per-user fork are workloads and test cases, not public types. Disposable means the consumer materializes and later releases; there is no separate disposable-storage subsystem. Scheduling, watches, automatic synchronization, retention and hooks are enabled and scoped independently. Mandatory correctness and security guarantees (lease protection, non-destructive publication, verified availability) cannot be disabled.

## Logical model

- A dataset is a stable namespace for an immutable revision DAG; multiple roots and parent vectors are representable from inception. Ordinary capture records the checked-out base as parent; capturing an earlier base creates a branch. Missing parents remain unresolved IDs, never fabricated roots or rewritten ancestry.
- A capture is an immutable historical event with an ID, ancestry, source context, filesystem state identity and provenance. The provisional identity model uses [random UUIDv4 for capture IDs](https://github.com/anderstvoss/dirt/issues/51#decisions-owner-2026-12-10), generated dataset UUIDs, versioned independent content and state digests, and persistent instance/repository/workspace IDs (#14). Identical states may have distinct capture IDs. Native Git OIDs and Restic snapshot IDs are locators, not identity.
- The filesystem state is the actual organization of entries, exact opaque binary file bytes and supported filesystem metadata, not a synthetic directory or archive. The manifest has a strict versioned plaintext encoding, checked with digest vectors and Linux end-to-end fixtures. The supported metadata envelope depends on the profile. Do not embed changing provenance in file bytes. Distinguish content digest, content-tree digest, full state digest and capture identity. Replication/encoding changes do not mutate state or historical records.
- A complete capture is the minimum durable placement and replication unit. It includes file data, the `filesystem` part with `entries` and optional `observations`, and capture metadata consisting of the record and optional `capture` part with `provenance`. Backends reconstruct each canonical UTF-8 section from a bundle or from individual section objects. Every capture publishes its own complete set of logical objects. Physical deduplication belongs to the backend. The separate record supports history catalog rebuild and tree-only sync. See the [canonical encoding specification](docs/spec/ENCODING.md).
- A workspace is an optional materialized directory with a base capture. Multiple workspaces may diverge; backup-only instances need no workspace. Release/unmaterialize safely, with explicit dirty-state capture/discard and lease protection. The pending (+) node is a workspace's prospective capture, not a historical event. Full ephemeral/persistent checkouts first; future virtual mounts/lazy writable views deferred.

## Repositories and placement

A dirt instance manages external native repositories through adapters. Separate backend (format), engine (executable/library), repository identity, endpoint, executor, physical storage/failure domain and workspace path. Never initialize Git in the managed directory as dirt storage. Existing .git content is captured by default, subject to explicit exclusions and consistency; do not apply nested Git ignore rules or content filters. Treat dirt's association metadata explicitly to avoid self-reference.

Many datasets may share a repository; multiple repositories (including on the same drive) may serve a dataset. Desired placement is many-to-many per capture, independent of verified actual availability. Pending captures inherit predecessor's desired selection by default, configurable before capture; root defaults configurable. No implicit redirection to unauthorized targets. Require durable complete storage for success; define multi-destination partial-success semantics in #15. Dataset defaults are conveniences, not constraints. Local removal must not rewrite history.

Backend compatibility planning encodes/decodes the abstract state losslessly within the supported profile; physical layout is an efficiency decision. The Git adapter uses independent refs and root commits (#16 and #65). Retaining F must not require ancestor A's unique data. Git object staging for remote pushes may be substantial. Support repository reconstruction of its captures and known ancestry without original local catalog. Shared native credentials are not per-dataset authorization; distinguish dedicated, shared managed namespace and foreign read-only/import access; avoid maintenance of unmanaged data. Local or remote storage endpoints do not require a dirt process at the physical storage host. Cross-backend conversion is experimental/follow-up, not required for 1.0.

The Linux Restic adapter implements the level-2 paired layout approved in
#51. Complete snapshots use digest-sharded opaque blobs under `/data` and
store the record, its sidecar, the `filesystem` bundle, the optional
`capture` bundle, and the recovery README under `/meta`. A verified record
snapshot marks publication. The local metadata store writes the same logical
parts and record under each capture ID. The complete and record snapshots use independent
native host tokens and mirror the record's capture reservation time. Reads cross-check
the native representation against the logical objects, and a caller-owned
local index detects deleted publications. Restore materializes a verified
manifest into an explicit destination using the platform crate. Decision 19
accepts Restic's runtime window and staging ctime, inode and device ID as
residual metadata. See the [adapter documentation](crates/dirt-restic/README.md).

The Linux Git adapter stores the same level-2 payload and metadata files in
a parentless commit with neutral tree modes. The capture ID and dataset live in
two exact refs. A separate record-only commit marks verified publication and
enables catalog rebuild without file contents. Its record and the complete
commit's metadata cross-check the native headers and tree. Local and mounted
stores use direct isolated Git plumbing. SSH and HTTPS pushes are fetched into
a fresh bare repository for verification. An interrupted network receive may
retain a Git pack lock file with the server's hostname and PID, an accepted
receiver-side residual. See the [Git adapter documentation](crates/dirt-git/README.md).

## Local storage roles

| Role | Owner | Contents | Removal authority |
| --- | --- | --- | --- |
| Catalog | `dirt-local::catalog_storage` through `dirt-store` | Installed canonical records, digest sidecars, seals and metadata bundles. The derived history index can be rebuilt from verified records. | Catalog rebuild replaces the index. Journaled capture cancellation can retire an unpublished sealed capture and its payload together. |
| Transaction staging | `dirt-local::staging` and the adapters scoped to its work directories | Capture spools, staged stores, outbound backend staging, native verification readback and sibling restore staging. | The owning operation or its recovery removes its private work. Restore cleanup checks the operation's ownership marker. |
| Cache | `dirt-restic::cache` and the native Restic engine | Rebuildable native repository cache. The local history index belongs to the catalog. Git has no coordinator-owned cache. | Restic manages its cache. Repository inventory can reconstruct the cached data. |
| Durable placement | `dirt-local::placement` and the registered repository adapters | Installed local payloads and native repositories with a complete object and committed record marker. | Local payload retirement is part of explicit unpublished capture cancellation. The adapters may remove exact authorized native orphans without a committed marker. |

The catalog and payload still share the atomic capture directory install.
Scratch and readback remain transaction data even when they contain every
payload byte. The placement query checks installed local payload and the
native pair in each registered repository. It reports native inventory
presence separately from full repository verification and journal completion.
A record-only catalog entry or a native record marker whose complete object
is missing does not satisfy placement. Capture retains a permanent local
payload today. The pending-data contract, remote-only capture demonstration,
local eviction and multi-destination thresholds are deferred to the 2/3
review. Storage-only and record-only roles remain design targets.

### Measured staging on arm64 ext4

The manual test uses a fixed-seed tree with 256 MiB of unique regular data.
It has 512 files of 16 KiB, four files of 62 MiB, two extra links to one
large file, a symlink, a FIFO and a socket recorded as skipped provenance.
Creation of the character and block device fixtures requires `CAP_MKNOD`,
which was unavailable in this run. Device behavior has separate privileged
conformance coverage. Git uses a local bare repository and a direct transfer
to a second local bare repository. Restic uses a local repository. Replay
begins after an abort following the direct Git complete ref update or the
Restic complete snapshot write.

The test samples allocated regular-file bytes at the start and end of each
operation and waits 25 ms between traversals during the operation. It counts each inode once per sample and excludes the source,
installed restore output, operation bookkeeping and filesystem metadata.
Native repository bytes
include writes before their record marker. Readback includes restored native
objects and any adapter-owned tree materialized to verify them. Scratch
excludes readback. The combined column records their largest sum in one
sample, so independent role peaks need not add up to it. These are sampled
peaks and elapsed times from Rust's test profile using Git 2.47.3 and Restic
0.20.0. The test allows three payload-sized trees plus 32 MiB for metadata
and native temporaries. It runs outside the required CI shards.

The original measurements are from the [#79 report](https://github.com/anderstvoss/dirt/issues/79#issuecomment-7671381687). Before and after use the same workload and sampler. Peak is the maximum sampled simultaneous scratch and readback. Interruption and conformance tests ran concurrently with the second measurement, so elapsed times describe the individual runs.

| Operation | Before peak MiB | After peak MiB | Before seconds | After seconds |
| --- | ---: | ---: | ---: | ---: |
| Capture to local store | 256.17 | 256.17 | 52.1 | 144.9 |
| Git publish | 768.44 | 256.26 | 142.6 | 124.4 |
| Git restore | 512.16 | 288.24 | 54.3 | 64.1 |
| Git interrupted publish replay | 512.27 | 256.14 | 59.7 | 70.5 |
| Restic publish | 512.14 | 295.73 | 232.9 | 261.4 |
| Restic restore | 512.16 | 300.33 | 371.5 | 391.7 |
| Restic interrupted publish replay | 512.14 | 301.32 | 224.8 | 231.1 |

Post-split storage roles and sample counts

| Operation | Catalog MiB | Scratch MiB | Readback MiB | Combined scratch peak MiB | Local payload MiB | Native repo MiB | Cache MiB | Seconds | Samples |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Capture to local store | 0.16 | 256.17 | 0.00 | 256.17 | 256.02 | 0.02 | 0.00 | 144.9 | 4751 |
| Git publish | 0.16 | 256.14 | 256.14 | 256.26 | 256.02 | 518.12 | 0.00 | 124.4 | 3548 |
| Git restore | 0.16 | 256.02 | 256.14 | 288.24 | 256.02 | 518.12 | 0.00 | 64.1 | 1593 |
| Git interrupted publish replay | 0.16 | 0.00 | 256.14 | 256.14 | 256.02 | 518.12 | 0.00 | 70.5 | 1780 |
| Restic publish | 0.16 | 256.14 | 295.73 | 295.73 | 256.02 | 256.34 | 0.16 | 261.4 | 8061 |
| Restic restore | 0.16 | 256.02 | 256.14 | 300.33 | 256.02 | 256.34 | 0.16 | 391.7 | 11923 |
| Restic interrupted publish replay | 0.16 | 0.02 | 301.32 | 301.32 | 256.02 | 256.34 | 0.16 | 231.1 | 7030 |

The sparse rerun adds one 64 MiB logical file with two 4 KiB data runs to
the same workload. Run the manual measurement with
`DIRT_TEST_PEAK_SPARSE=1`. The sparse run's role peaks and elapsed times
are tracked in [#81](https://github.com/anderstvoss/dirt/issues/81).

Git releases outbound staging before verifying the complete commit and releases each extraction after its check. Direct transfer releases its source extraction before target readback. Both adapters release each verified download blob after its final copy into the materialized tree. Restic publication still checks the materialized tree before it publishes the record marker.

## Source acquisition and filesystem contract

Use a backend-neutral acquisition layer with interchangeable validated live reads, linked/staged views, native filesystem snapshots and cooperative application preparation. Distinguish source consistency from binary fidelity: live-read checks cannot prove atomicity, a filesystem snapshot is not automatically application-consistent, and unsaved process memory is outside scope. Capture exact bytes, reject detected inconsistent or unreadable required files, do not publish incomplete native snapshots. All selected backends consume the same acquired state or verified equivalent staged data. Acquire metadata from original source view, not staging filesystem. Stream and hash where practical; no mandatory full copy or unbounded RAM. Provide stable path access for path-oriented engines as needed. Backend staging and source preparation are separate concerns.

The [capture scanner](crates/dirt-capture/README.md) implements a candidate
provider contract and a Linux live read. It checks pinned entry metadata,
directory membership, mount IDs and local change events. A retry uses a
fresh view and private spool under the original capture ID and time. The
scanner hashes and spools from one read. Restic verifies that spool against
the manifest and publishes from it. Git consumes the same spool. The scanner records the successful
attempt's times, number of attempts, declared exclusions and limits in
`provenance`. The in-memory report also holds failed attempts and diagnostics. The Linux
scanner captures the pinned root's mode, numeric ownership, nanosecond mtime,
xattrs and ACLs in the optional manifest root row. Its birth time is an
observation keyed by `/` when the filesystem supplies it.

A capture record stores the UTC reservation time registered at intent. A
retry keeps that time. Provenance records the accepted acquisition interval.

Staging/acquisition preferences are local workspace init/attach configuration, resolved against filesystem/backend/workload and overridable. Actual strategy may be recorded as provenance but must not automatically apply on another host. Trusted opt-in local hooks can prepare/quiesce and resume apps; never execute replicated hook configuration. Future intelligent defaults/work-character profiles #17.

1.0 materialization requires matching supported source workspace filesystem/capability profiles; reject incompatible targets explicitly. Early test profiles: ext4, Btrfs, ZFS, NTFS, APFS case-sensitive and case-insensitive, exFAT. SMB/NFS are protocol profiles, investigate where practical. Repository storage filesystem is independent, subject to backend requirements. Replication preserves original state; later cross-filesystem materialization translates only the selected state; recapture records actual observed metadata, never inferred ancestor permissions. Capture rich metadata/provenance initially and evaluate costs/privacy (#13). Restore safely into staging where needed, verify against independent hashes and required metadata before exposure. Journal intent, verification, publication and workspace association; recover safely on failure (#15).


On Linux, FIFOs and character and block devices live as metadata-only
manifest entries. Their mode, ownership, mtime and xattrs follow the existing
manifest rules. Device kind and major/minor are part of the content-tree
identity. The scanner and verifier inspect these nodes without opening
them for I/O. Restore continues after device creation returns `EPERM` and
reports a partial result with each denied path. Unix sockets are skipped
and their escaped paths appear in capture provenance.
See [issue #72](https://github.com/anderstvoss/dirt/issues/72).

## Local operations and recovery

The Linux [local coordinator](crates/dirt-local/README.md) owns a caller-supplied
state directory. It journals capture intent before acquisition and carries the
same capture ID and reservation time through a caller-authorized retry.
Each acquisition journals its ancestry and options. The portable provenance
records the accepted acquisition's start and end. The coordinator syncs the
canonical record, part bundles, payloads and seal in private scratch before
appending the seal digest. Recovery installs that exact object set by
no-replace directory rename. Store records alone rebuild the history catalog.

The installation registry associates a stable logical repository ID with its
backend kind, native locator, endpoint, executor, capabilities and binding
fingerprint. A caller supplies the process-local handle and credentials.
Operations select repository IDs explicitly. Native configuration cannot
select placements in a registry-backed installation.

[`dirt-backend`](crates/dirt-backend/README.md) defines the repository
contract below the coordinator and native adapters. Its types carry logical
capture objects, capabilities, presence, native locators and typed errors.
The scanner acquires a view and writes the payload spool. The shared
`dirt-backend::level2` module owns blob naming, metadata layout, canonical
record decoding and logical-object verification. Its separate `materialize`
module builds and verifies a Linux target tree using `dirt-platform` for
filesystem operations. The adapters own native access and pair validation.

Arrows point from prerequisites to consumers. Test-only dependencies are
omitted.

```mermaid
flowchart LR
    core[dirt-core] --> capture[dirt-capture]
    core --> contract[dirt-backend]
    platform[dirt-platform] --> contract
    contract --> capture
    capture --> coordinator[dirt-local]
    contract --> coordinator
    contract --> git[dirt-git]
    contract --> restic[dirt-restic]
```

The coordinator selects an authorized repository, serializes publication and
cancellation under the capture dataset's lock, and records durable progress.
Adapters implement publication, record-only listing, presence, verified
retrieval, native recovery and exact orphan cleanup. Journal v4 binds
publication intent to the seal digest and carries the adapter's versioned
recovery payload separately. The reader still supports v1 through v3.
Legacy intents can adopt a seal from their verified retained store objects.
The bound adapter validates its payload and checkpoint sequence before native
work. Invalid pending payloads appear as typed recovery failures and remain
available for inspection after compaction. The CI dependency check follows
normal Cargo edges across every feature and target. The coordinator has
no normal dependency on either native adapter, and the adapters have no
normal dependency on the scanner.

Explicit cancellation checks all registered destinations for record markers
before removing authorized unpublished objects and the local candidate.
An unavailable destination, foreign native state or a local descendant can
block cancellation. A native marker commits the capture in its repository,
including interrupted publication before the journal acknowledges the marker.
Placement satisfaction is tracked separately from the seal and native commit.

Both adapters retrieve verified logical objects into private sibling staging.
The coordinator binds those objects to a restore seal before materializing
from the manifest, verifying the tree and installing it atomically. Installation defaults to an absent destination and
requires explicit permission to replace an empty directory. Recovery records
the move before verifying the installed tree and reports any device creation
denials recorded during staging. By default the coordinator applies the
captured root after applying descendant metadata, then verifies root attributes
through a descriptor. `PreserveEmptyRoot` carries forward an existing empty
target's attributes. The coordinator pins that inode and journals the selected
attributes and both inode identities before exchanging the roots. It checks
the displaced directory before removal and verifies the installed root during
recovery. Linux ext4 conformance tests exercise both
adapters through process aborts before and after installation.

`FidelityReport` carries independent repository integrity, byte fidelity,
filesystem fidelity and acquisition coverage. Repository verification checks
the native pair, record, parts and content-addressed payloads. The coordinator
also compares the record and seal with its catalog when available. Byte
verification compares file streams and symlink targets with the manifest's
content identities. The filesystem check compares the represented paths,
kinds, modes, ownership, mtimes, xattrs (including Linux ACLs), hardlinks
logical data-and-hole ranges, and special objects. A denied device is a named filesystem difference even
when ordinary file bytes match. Acquisition coverage records exclusions and
declared limits, including skipped sockets. A missing provenance section
leaves acquisition coverage unverified. A legacy implicit root reports
unverified root metadata. The filesystem report names any fields that differ
because the caller preserved an existing root. The manifest's typed attributes
and root row belong to full-state identity. Content-tree identity keeps the
primary byte streams and ordinary entry structure. Git and Restic carry
attribute payload references through the existing digest-sharded layout and
seal. The reader refuses unsupported critical attributes before staging and
reports unknown ancillary attributes as unverified by entry and key.
Linux observes regular-file allocation on the same pinned descriptor used
for payload acquisition. The ancillary `linux.data` attribute represents
the ranges where the filesystem reported data. It is omitted for empty files
and when there are no observed holes. An unsupported query omits the attribute
and adds `limit sparse-extent-layout` to acquisition provenance. A filesystem
can conservatively report zero-filled ranges as data. Physical allocation
addresses and fragmentation are outside the capture profile.

The shared materializer writes captured data ranges into private staging,
leaves gaps unwritten and sets the logical size. It verifies the byte digest
and compares the observed logical map. A different map degrades filesystem
fidelity by path. A target without extent queries reports unverified
filesystem fidelity by path. The caller can choose `SparsePolicy::Dense`
to write every byte of files with captured maps and receive the same
allocation comparison. Captured and published objects remain immutable.
Older manifests without a map have no allocation to verify.

## Future synchronization and availability

Develop local core first; defer peer transport/discovery/authentication, distributed solver and queue optimization to distributed phase (#8, #11). No authoritative host, primary or mandatory central registry. Dirt instances are logical participants; raw repositories are storage resources, not peers. Tree-only sync is an independent low-bandwidth first phase: union valid immutable capture records (same ID different immutable record is an integrity error), exchange attributed inventory observations, then optionally solve placement, transfer verified complete captures and perform explicitly authorized local cleanup. Same accepted event set yields same logical DAG regardless of delivery order. 1.0 replication uses compatible same-backend repositories; cross-backend replication/conversion remains experimental.

Only a holder updates its own inventory observations (instance/repository, capture, present/removed, sequence/epoch, last verified time); others relay unchanged, no timestamp refresh. Reachability is separate, observer/session-specific. Partial inventory absence or unreachable host is not removal. Display accessible local (precedence), accessible remote, inaccessible remote and lost (all known previous holders report removal); pending workspace separate. Lost is reversible on discovery of a copy; no terminal purge in 1.0. Monitoring-only instances can relay history/inventory with zero desired content; no removal or redundancy credit. Ordinary tree sync directory-listing depth remains open. Advanced deletion/deactivation, tombstones and retention conflict semantics #9 post-1.0; safe local removal, explicit protection of unreplicated content and last-copy cautions remain baseline. Forecast peak/final bytes, transfer and reclamation with uncertainty; no destructive estimation.

## Boundaries and deferred work

Workstream A consolidates the Linux capture and restore substrate. Workstream B covers workspace and product capabilities. The distributed phase precedes stable 1.0, which includes a simple GUI and CLI over a client-agnostic management boundary ([#63](https://github.com/anderstvoss/dirt/issues/63)). Temporal transfers, merges and the Multiverse Browser remain later work (#7). IPFS architectural benchmark #12 and work-character profiles #17 are future research. External consumers own application semantics, isolation and orchestration; use generic hooks/leases without coupling dirt to consumers. See [original recovered requirements](docs/planning/ORIGINAL_REQUIREMENTS.md) for historical context.
