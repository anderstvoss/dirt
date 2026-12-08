# Implementation roadmap

Latest owner direction: local-only core first. The current [architecture](../../ARCHITECTURE.md) and [decision register](OPEN_DECISIONS.md) supersede older phase assumptions. Stages may overlap; experiments drive final format decisions.

| Stage | Work and exit condition |
| --- | --- |
| Bootstrap and lab | Hardened public repo and reproducible smoke evidence; preserve earlier results. Maintain ongoing experimental branch and expanded harness. |
| 0 · Contracts and native feasibility | Pure Rust local DAG/identity/manifest contracts and synthetic adapter tests. Evaluate Git/Restic fidelity, independent capture encodings, checksums, acquisition, storage costs, catalog recovery and interruption safety (#13–#16). No transport/distributed solver gate. |
| 1 · Local Restic baseline | Native Restic adapter; external repository registration/init, independently recoverable complete capture, browsing/extraction, verified materialization/release, local staging settings, journal and recovery. |
| 2 · Local Git and placement | Equivalent Git adapter, multiple datasets/repositories, per-capture desired vs actual placement, safe local removal, forecasting. Direct local-instance access to remote native storage where appropriate; conversion experimental, not stable gate. |
| 3 · Distributed architecture | Design peer communication/discovery/authentication and authorized scope; tree-only history/inventory exchange; same-backend full replication, N-way placement solver, ordered queue optimization (#8/#11). Validate partitions/replay and transfer safety. |
| 4 · Headless stable 1.0 | Runtime/daemon IPC, scheduling and recovery, guarded local maintenance, native desktop conformance, documented supported matching filesystem profiles and same-backend replication. Resolve remaining CLI/API/config details as implementation proceeds. |
| 5 · GUI | After headless 1.0; browse graph, availability and workspaces over stable operations. Earlier visual reference: [GUI concept](GUI_CONCEPT.md). |
| Later | Temporal manipulation/merges and Multiverse Browser after GUI (#7); distributed deletion/deactivation and retention conflict research (#9); production cross-backend conversion/cross-filesystem translation, IPFS benchmark (#12), intelligent work-character profiles (#17), further ports. Relative order except explicit dependencies not fixed. |

## Current experimental gate

Start with native backend characterization and filesystem fixtures; compare physical encodings without prescribing storage layout. Extend E01–E12, preserve historical IDs and evidence. Record source profile, backend versions, acquisition consistency, exact independent byte hashes and observed metadata, timing, peak/final storage, transfer and reclamation; reject incomplete captures and unsupported required fidelity. Use bounded synthetic fixtures only. Validate the provisional identity model during actual buildout (#14) and recovery contracts (#15). Core scaffolding may proceed in parallel. See [experiment registry](../experiments/EXPERIMENT_PLAN.md), [methodology](../experiments/METHODOLOGY.md) and [setup script plan](SETUP_SCRIPT.md).
