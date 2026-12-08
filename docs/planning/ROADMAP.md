# Implementation roadmap

| Stage | Work and exit condition |
| --- | --- |
| Bootstrap and lab | Private repository preparation, scan and review, register stable experiments, and reproduce E01–E03. Public activation is gated separately. |
| 0 · Contracts | Specify identity, manifest, filesystem profiles, safe restoration and logical/physical availability. Add a pure Rust model with synthetic providers and property tests for order, replay, divergence and deletion. Run E04–E06 feasibility work in parallel. |
| 1 · Local Rust baseline | Restic CLI adapter, safe staged restore, independent workspaces, capture and history. Verify recoverability using native tests. Start with a retention dry run. |
| 2 · Backend interoperability | Git adapter and verified conversion without changing logical history. Use E06 and E07 to assess interoperability and store layout. |
| 3 · Synchronization | Selective history replication, metadata-only and on-demand retrieval, authority and crash recovery. Validate E08–E11 with simulated peers before native multi-host tests. |
| 4 · Automation | Shared runtime ownership, authenticated daemon IPC, durable scheduling, guarded maintenance and retention. |
| 5 · GUI | Desktop frontend over stable actions. |
| 6 · Further ports | Reassess mobile and other platforms without changing the desktop-first scope. |

The next milestone is Phase 0. Start with a manifest and restoration contract that
defines required fidelity, exact deletion semantics and explicit capability
rejection. Use the E01 fixtures as conformance inputs and extend the harness to
locate sparse allocation differences. Native filesystem conformance across the
five desktop targets is a cross-cutting acceptance condition throughout.

The [setup script plan](SETUP_SCRIPT.md) covers wiring the committed hardening
files into a local checkout.
