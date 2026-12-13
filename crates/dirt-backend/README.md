# Repository contract

`dirt-backend` is the Linux repository interface shared by `dirt-local`,
`dirt-git` and `dirt-restic`. It builds on capture and core types, including
the checked record and metadata parts used for verified retrieval.

A bound `RepositoryBackend` reports its supported capabilities and
verifies its native identity. It owns native publication, retrieval,
inventory, orphan checks and versioned recovery codecs. The coordinator
chooses the logical repository ID, supplies operation-owned scratch and
locks, and commits journal progress through `PublicationJournal`.
`RecoveryPayload` and `Checkpoint` carry printable envelope data. Each
adapter validates the native grammar, checkpoint sequence and ownership
before acting. The stable `ErrorKind` gives callers a backend-independent
failure category, while the error source preserves native details.

See the [architecture dependency diagram](../../ARCHITECTURE.md#local-operations-and-recovery)
and the [coordinator guide](../dirt-local/README.md).
