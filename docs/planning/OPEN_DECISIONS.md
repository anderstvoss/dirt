# Open decisions

| Decision | Status and alternatives | Evidence or resolution gate |
| --- | --- | --- |
| Capture identity | Open. Offline-generated UUID, canonical manifest hash, or distinct IDs with content digests. | Test replay, same-ID mismatches, equivalent content and conversion. |
| Dataset identity and discovery | Open. Generated ID with explicit join versus provider-mediated discovery. | Prove offline creation and authorized subscription. |
| Canonical manifest | Open. Choose versioned encoding, path rules, metadata and deterministic ordering. | E01, E06, E12 and byte-identical serialization fixtures. |
| Named references | Open. Defer writable named refs, retain concurrent values, or define explicit reconciliation. | E08 conflict tests. No wall-clock winner assumption. |
| Metadata persistence and transactions | Open. Repository-backed records plus rebuildable index and journal versus other durable local storage. | E10 and interruption/recovery in E11. |
| Live capture consistency | Open. Quiescence, filesystem snapshots, or explicit best-effort capture with change detection. | E11 proves detection and recovery under concurrent modifications. |
| Filesystem fidelity | Open. Exact and portable profiles, explicit rejection and optional authorized loss. | E01 exposes mode, sparse and overlay gaps. Use E06/E12 before production adapters. |
| Peer authorization and membership | Open. Define join, revocation, metadata visibility and deletion authority. | Authorization tests before transport and remote deletion. |
| Provider roles and trust | Open. Active peer, passive store or broker with explicit boundaries. | E07/E08/E10 plus threat and recovery review. |
| Retention and last copy | Open. Pins, protected heads, leases, online acknowledgments or policy-specific guarantees. | E09; partitions prevent treating uncertain inventory as global proof. |
| Tombstone compaction and recovery | Open. Retain by default pending safe membership or acknowledgment model. | E09/E11 including retired and offline peers. |
| Daemon IPC and ownership | Open. Choose transport, caller identity and single writer coordination. | Stabilize local runtime actions and durable scheduling requirements. |
| Backend adapter and capture actions | Open. Define capability checks, import/export, idempotence, staged publication and errors. | E01/E06/E11. |
| Canonical executable | Open. `dirtcli`, `dirt-cli`, `dirtutil`, `dirt-util`. | Ownership and collision checks across native platforms; conditional `drt`. |
| Public API | Open. Stabilize vocabulary and action contracts before freezing Rust, CLI or IPC interfaces. | Model and adapter conformance. |
| Project license | Selected. AGPL-3.0-only. | Confirmed by the owner and verified with Cargo Deny. |
