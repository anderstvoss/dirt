# Planning reconciliation

This historical consolidation incorporates owner decisions in issues #7–#17 as of the local-first planning review. The [Workstream A handoff](https://github.com/anderstvoss/dirt/issues/74), [architecture](../../ARCHITECTURE.md) and [roadmap](ROADMAP.md) have the later implementation decisions and current status.

| Earlier conflict | Current resolution |
| --- | --- |
| Delete-wins global tombstones in baseline | Post-1.0 #9; local removal and reversible loss relative to known inventories only. |
| Git–Restic conversion as stable phase gate | Experimental/follow-up, same-backend compatible replication baseline. |
| Portable/lossy restoration profiles | Matching supported source filesystem capability profile for 1.0; experimental translation only. Repository physical filesystem is separate. |
| Provider-centric or passive repository sync | Dirt instances are logical peers; repositories are storage resources. Local-only core first, peer transport/solver later. |
| Identity choice open | Provisional UUID + independent canonical content/state digests; validate #14. |
| Dataset-level placement | Per-capture many-to-many, pending inherits predecessor desired placement, actual inventory separate. |
| Persistent workspaces only | Optional materialization, full checkout and safe release; storage-only and catalog-only roles. |
| Storage-shaped logical representation | Actual filesystem state abstracted from native encoding; no synthetic envelope required. |
| Acquisition tied to backend | Modular acquired view, local staging preferences, consistency evidence, opt-in local hooks; #15. |
| Forced succession / overwrite | Tagging/presentation research later; no core supersession edge. |
| Generic open design list | Local storage, fidelity, identity and recovery are active; peer discovery, queue optimizer and detailed distributed policies deferred to Phase 3. |

## Still genuinely open

Physical Git/Restic encodings and catalog layout; canonical hash/serialization and supported metadata subset; exact local journal and multi-destination success semantics; staging strategy and consistent acquisition feasibility; configuration/API/CLI specifics; later peer trust and distributed policies. No need to resolve these before initial bounded experiments. For first stable, cross-backend conversion and cross-filesystem materialization are not required; early experiments may explore them. Early filesystem test targets do not establish production support.

See [architecture](../../ARCHITECTURE.md), [roadmap](ROADMAP.md), [decision register](OPEN_DECISIONS.md) and [experiment registry](../experiments/EXPERIMENT_PLAN.md). Follow AGENTS.md and do not merge without owner authorization.
