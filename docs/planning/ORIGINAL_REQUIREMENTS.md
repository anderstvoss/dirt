# Recovered requirements

> Historical source record. For current requirements use [architecture](../../ARCHITECTURE.md), [decision register](OPEN_DECISIONS.md) and [roadmap](ROADMAP.md). Earlier delete-wins/tombstone, conversion milestone, provider-centric and retention proposals below are not baseline requirements; later owner decisions defer them or revise their scope. Preserve this document as historical evidence.

## Owner directions

- Build a standalone, desktop-first Rust utility. Target Linux and Windows
  x86-64 and ARM64, and macOS ARM64. Revisit Intel macOS on explicit demand.
  Mobile is a later porting experiment.
- Dirt expands to DIrectory Revision Tree. Install the short alias `drt`
  only when unoccupied or explicitly authorized. The canonical name is open.
  Both names should eventually invoke the same implementation.
- Keep dataset and capture identities independent of any backend. Retain
  immutable ancestry, implicit branching, independent workspaces, metadata-only
  sync and on-demand recovery. Use retention policy for configurable examples
  such as indefinite saves, a few configuration revisions or age-based profiles.
- Evaluate native Restic and Git, including bidirectional conversion and measured
  crossover behavior. Stage daemon automation, GUI and distribution after the
  local-first experiments and contracts. Evaluate `rustic_core` separately.
- Keep the directory model opaque. External consumers own workspaces' application
  meaning and coordinate quiescence and isolation before operating on live data.

## Design candidates

- `.dirt/`, `dirt-core`, `drtd` and `dirt-gui` are naming proposals.
  The scaffold tests a crate layout without freezing any public name.
- An immutable record set could reconcile via an associative, commutative and
  idempotent union. A reused identity with a different immutable record is an
  integrity error in this proposal. Missing ancestors remain unresolved until
  supplied. Separate mutable named references from derived graph tips.
- Deletion should win against stale records for the deleted identity. A later
  recapture creates a fresh identity. Ancestor deletion preserves the lineage
  of surviving descendants. Tombstone compaction requires a proven safety rule.
- Consider a durable local journal, reconstructible index and content verification
  before advertising availability. Avoid synchronization of live database files
  or direct merging of backend internals.
- A physical repository can serve multiple datasets if payloads remain separately
  addressable and their retention policies can operate independently. Access to a
  shared repository alone does not implement per-dataset authorization.

## Deferred or superseded directions

Earlier short-name and canonical-name suggestions are superseded by the current
naming shortlist in the decision register. Automatic file merges, a single
designated primary, inferred authorization from visibility, and coupling the core
to a higher-level runtime are outside the baseline. Work on network transport,
daemon, GUI and packaging remains staged.

## Source coverage

The owner handoff, original architecture conversation and consolidated
architecture tracker supplied dirt-specific decisions. Two broader architecture
documents supplied integration context. The separate creative-naming conversation
could be located but its messages could not be read through the chat connection.
The persistence reference index was not located in the accessible sources.
The original architecture conversation includes the owner’s naming handoff.
Retain the remaining questions in the decision register until independently
reconciled. Prior timing observations require real backend reproduction.
