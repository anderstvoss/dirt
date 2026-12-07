# DIRT architecture

DIRT manages revisions of opaque directory trees through interchangeable storage.
The first implementation target is local desktop use. Git and Restic experiments
inform the contracts described here. The Rust workspace contains a scaffold and
has no production revision operations.

## Logical history, content and workspaces

A **dataset** identifies a logical history. A **capture** is immutable and has a
backend-independent identity and ancestry. Capturing from an earlier base creates
a descendant on a separate lineage. A **workspace** is a writable directory
associated with a dataset and base. Multiple workspaces can share a dataset and
diverge independently. Automatic file merging is outside the baseline.

A **store** supplies recoverable payloads through a backend. Backend locators, such
as Git commit IDs or Restic snapshot IDs, are separate from logical capture IDs.
A known capture can lack available content. Converting a backend must preserve
capture IDs and ancestry, verify the required fidelity and report unsupported
properties before a new locator is advertised. Test both directions.

Restic is the preferred initial general-purpose backend. Git is an early
alternative. Use both native executables first. Evaluate native library
integration once the workloads and adapter requirements are measurable.

## Filesystem contract

A versioned manifest should describe dataset-relative paths, entry types, content
and supported metadata. Define exact and portable comparison profiles and required
capabilities before implementing adapters. Restore into staging, verify the
result, then expose it as a workspace. Recoverability and workspace replacement
depend on separate checks, including dirty state and active writes. See the
[initial fidelity evidence](docs/experiments/RESULTS.md).

## Synchronization and retention

Peers can create captures offline, exchange logical history in both directions
and hold different subsets of payloads. Given an identical valid event set,
history must converge independent of delivery order, duplicates and local content.
An immutable event model is a proposal. Resolve missing parents, interrupted
publication, reference conflicts and authorization before networked sync.

Local eviction and provider-specific retention change content availability. A
global deletion propagates across peers and must survive stale offline replay.
The design candidate uses delete-wins tombstones for the deleted identity and
keeps minimal ancestry for surviving descendants. Physical erasure and
cross-provider last-copy guarantees require separate contracts. Keep tombstones
until safe reclamation can be demonstrated.

## Consumer boundary

Higher-level applications provision isolated writable workspaces from opaque
captures. They own application semantics, classification, identity, session
orchestration, launch policy, isolation and domain-specific merging. Inventory,
restoration and lease contracts need to fit quiesced consumers without coupling
DIRT to their runtimes.

See [original requirements](docs/planning/ORIGINAL_REQUIREMENTS.md),
[open decisions](docs/planning/OPEN_DECISIONS.md) and the
[implementation roadmap](docs/planning/ROADMAP.md).
