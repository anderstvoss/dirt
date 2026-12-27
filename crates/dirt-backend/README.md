# Repository contract

`dirt-backend` is the Linux repository interface shared by `dirt-local`,
`dirt-git` and `dirt-restic`. Its `level2` module owns the shared blob names,
metadata layout, canonical record decoding and object verification.
`materialize` builds and verifies a staged Linux tree using `dirt-platform`.
It releases each verified scratch blob after copying the last inode that
needs it. `PayloadSpool` is the payload hand-off from acquisition or retained
local storage.

A bound `RepositoryBackend` reports its supported capabilities and
verifies its native identity. It owns native publication, retrieval,
inventory, orphan checks and versioned recovery codecs. The coordinator
chooses the logical repository ID, supplies operation-owned scratch and
locks, and commits journal progress through `PublicationJournal`.
`RecoveryPayload` and `Checkpoint` carry printable envelope data. Each
adapter validates the native grammar, checkpoint sequence and ownership
before acting. The stable `ErrorKind` gives callers a backend-independent
failure category, while the error source preserves native details.

The coordinator binds a publication to a `SealDigest` before handing
`SealedCapture` to an adapter. Adapters verify the canonical record, part
digests and payload lengths and hashes against that seal before native writes.
`cancellation_state` inventories native commitment and identifies an owned
orphan without resuming publication. The coordinator authorizes any cleanup
through the existing exact-locator operation.

`Scope::work` is coordinator-owned transaction staging, including temporary
adapter readback. `Scope::state` carries adapter-specific publication progress.
The native repository owns its durable objects. The coordinator counts a
destination when both members of `PairPresence` exist, independently of
operation progress. Full byte verification uses verified retrieval.

`FidelityReport` reports repository integrity, byte fidelity, filesystem
fidelity and acquisition coverage with typed `Fidelity` values. Each is
`Exact`, `Degraded`, `Unverified` or `Incompatible`. The last three carry
reasons and entry paths where available. A corrupt object returns a
verification error. The error's `fidelity_report()` carries the integrity
failure and any checks the restore reached. `verification()` retains the
legacy tree verdict, while `can_install()` applies the existing policy for
reportable differences. Acquisition coverage reflects the original
capture's declarations, including exclusions, skipped sockets and sparse
extent limitations.


See the [architecture dependency diagram](../../ARCHITECTURE.md#local-operations-and-recovery)
and the [coordinator guide](../dirt-local/README.md).

Attribute payload references pass through the same layout and seal checks as
file content. Restore refuses unsupported critical attributes and reports
unknown ancillary attributes and legacy root coverage as unverified.
The materializer writes recorded `linux.data` ranges by default and
verifies target allocation independently of file bytes. It reports
different maps as degraded and unavailable maps as unverified, with the
entry path. `SparsePolicy::Dense` opts into writing all bytes of mapped
files without changing the logical capture.
