# Decision register

Owner directions are recorded in [architecture](../../ARCHITECTURE.md). Status distinguishes accepted direction, provisional implementation, open experiment question and deferred feature. Issue numbers refer to the dirt repository.

| Decision | Current status | Resolution gate |
| --- | --- | --- |
| Dataset/capture identity | Provisional generated UUIDs; state/content digests separate; persistent repo/instance/workspace IDs. | #14; validate replay, distinct equal states, missing parents, aliases and catalog rebuild. |
| Graph | Accepted immutable DAG, arbitrary parent vector, independent roots, ordinary checkout-base parent; pending node not capture. | Pure Rust model; reject cycles/conflicting IDs. |
| Logical state and encoding | Accepted actual filesystem state, not a storage-shaped package. Open canonical encoding/hash/domain separation and supplemental metadata. | #13/#14/#16; deterministic round trips, SHA-256/BLAKE3 measurement. |
| Repository representation | Open Git independent refs/root commits vs layouts, Restic combined vs paired snapshots; capture independence and native catalog recovery required. | #16, E01/E06/E07/E10/E11. |
| Placement | Accepted configurable per-capture many-to-many; pending inherits predecessor desired placement; actual availability separate. | #8/#16; detail root defaults, multi-target success and policy with agent. |
| Local staging | Accepted local workspace init/attach preference, capability-aware destination plan and override; provenance not portable config. | #15/#16; compare live, linked, copy, CoW, snapshot and object staging. |
| Source consistency | Open provider capabilities, acquisition guarantees, hooks and validation; reject detected incomplete/inconsistent required state. | #15/E11; open/locked/changing files, multi-file consistency and failure. |
| Filesystem fidelity | Matching supported source materialization profiles for 1.0; exact bytes, define supported metadata subset; no silent loss. | #13/E01/E12; seven initial profiles and five OS/architecture targets. |
| Persistence and transactions | Open journal, staging, publication and rebuildable index contract. | #15/E11; interruption, restart, safe release/restore. |
| Backend interface | Open capability checks, stream/stable-path acquisition, encode/decode, verify, import, errors. | #16/#15; conformance before public API freeze. |
| Storage forecasting | Required direction; measurement method/accuracy open. | #8; actual vs forecast peak/final, transfer, reclaimable, unknowns. |
| Local removal | Baseline safe explicit removal, recoverability preview/protection; no global deletion. | #15/#8; last-copy safeguards and local failure tests. |
| Peer discovery/auth/communication | Deferred to distributed phase; no authoritative host. | #8; explicit scope, authorization, replay and reachability design. |
| Distributed reconciliation | Deferred to distributed phase; tree-only before transfer; owner-attributed inventory, reversible lost state, monitor-only placement. | #8/#11/E08/E10; formal solver and queue equivalence later. |
| Named references, tags, config/CLI/API, daemon IPC | Resolve incrementally with agent; replacement tags/automation later. | #10, native contract and security review. Canonical CLI shortlist dirtcli, dirt-cli, dirtutil, dirt-util; conditional drt alias. |
| Distributed lifecycle | Post-1.0 research; delete-wins/tombstone proposals not baseline. | #9; no terminal purge in 1.0. |
| Cross-filesystem translation and cross-backend conversion | Exploratory/follow-up; same-backend compatible replication for 1.0. | #13/#16/E06; preserve state and IDs, no hypothetical metadata inheritance. |
| Temporal manipulation and merging | Post-1.0 after GUI; supersession is future tagging, not a dedicated edge. | #7. |
| IPFS and intelligent defaults | Future benchmark/profile research, not release gates. | #12/#17. |
| License | Selected AGPL-3.0-only. | Existing license and Cargo Deny. |

See [recovered requirements](ORIGINAL_REQUIREMENTS.md) for earlier proposals, including superseded directions. No final wire protocol, storage schema, hash algorithm, public command/API or full filesystem fidelity guarantee is implied by this register.
