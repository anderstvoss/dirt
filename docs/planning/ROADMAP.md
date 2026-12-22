# Implementation roadmap

The build order is Linux-first and local-first. [Workstream A](https://github.com/anderstvoss/dirt/issues/74) consolidates capture, storage and restore. Workstream B adds workspace and product capabilities. The [architecture](../../ARCHITECTURE.md) describes the current implementation and accepted direction. Roadmap stages can overlap.

| Stage | Work and exit condition |
| --- | --- |
| Bootstrap and lab | Hardened public repo and reproducible smoke evidence; preserve earlier results. Maintain ongoing experimental branch and expanded harness. |
| 0 · Contracts and native feasibility | Pure Rust local DAG/identity/manifest contracts and synthetic adapter tests. Evaluate Git/Restic fidelity, independent capture encodings, checksums, acquisition, storage costs, catalog recovery and interruption safety (#13–#16). No transport/distributed solver gate. |
| 1 · Local Restic baseline | Native Restic adapter; external repository registration/init, independently recoverable complete capture, browsing/extraction, verified materialization/release, local staging settings, journal and recovery. |
| 2 · Local Git and placement | Equivalent Git adapter, multiple datasets/repositories, per-capture desired vs actual placement, safe local removal, forecasting. Direct local-instance access to remote native storage where appropriate; conversion experimental, not stable gate. |
| 3 · Distributed architecture | Design peer communication/discovery/authentication and authorized scope; tree-only history/inventory exchange; same-backend full replication, N-way placement solver, ordered queue optimization (#8/#11). Validate partitions/replay and transfer safety. |
| 4 · Stable 1.0 | Runtime and scheduling, guarded maintenance, native desktop conformance, supported matching filesystem profiles and same-backend replication. Deliver a simple GUI and CLI over a client-agnostic management boundary ([#63](https://github.com/anderstvoss/dirt/issues/63)). Protocol, toolkit and runtime details are open. |
| Later | Temporal manipulation/merges and Multiverse Browser after GUI (#7); distributed deletion/deactivation and retention conflict research (#9); production cross-backend conversion/cross-filesystem translation, IPFS benchmark (#12), intelligent work-character profiles (#17), further ports. Relative order except explicit dependencies not fixed. |

## Workstream A and the 2/3 review

The Linux implementation has a three-part capture model, a persistent
repository registry and a common adapter contract, journaled capture seals
and replay, separate storage roles, and shared Git and Restic restore.
Linux ext4 conformance covers typed and root metadata, observable sparse
allocation and independent dimensions of restore fidelity. Continue using
bounded synthetic workloads to validate each profile and record evidence
in the [experiment registry](../experiments/EXPERIMENT_PLAN.md).

The 2/3 review owns the pending-data contract and multi-destination success
thresholds. Remote-only capture without retained local payload and safe
local eviction depend on those decisions. Socket restore remains open
([#72](https://github.com/anderstvoss/dirt/issues/72)). Native ports and
matching-profile coverage are tracked in
[#45](https://github.com/anderstvoss/dirt/issues/45).
