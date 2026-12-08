# Experiment registry

The expanded handoff defines stable IDs. The bootstrap issue used six earlier
labels. Preserve those references in historical evidence and use this mapping
for new work.

| ID | Scope | Bootstrap issue mapping | State |
| --- | --- | --- | --- |
| E01 | Filesystem fidelity, clean and overlay | E01 | Linux ARM64 smoke complete |
| E02 | File count and total bytes | E02 | Small 16/32 MiB sweep complete |
| E03 | Mutation locality and compressibility | Part of E02 | 4 KiB contiguous/dispersed smoke complete |
| E04 | Restic chunking, insertions and metadata overhead | Part of E02 | Planned |
| E05 | Long-term storage and maintenance | Part of E02 | Planned |
| E06 | Git ↔ Restic conversion, ancestry and interruptions | E03 | Planned |
| E07 | Deduplication scope, per-dataset versus shared stores | Related to E05 | Planned |
| E08 | Offline peers and convergence | E04 | Planned |
| E09 | Retention, eviction, deletion and offline replay | Part of E05 | Planned |
| E10 | Metadata-only, selective materialization and lazy retrieval | Part of E05 | Planned |
| E11 | Bounded failure and interruption injection | Part of E05 | Planned |
| E12 | Native desktop conformance | E06 | Linux ARM64 smoke only |

Next expand E02 to 1, 16, 256 and 4096 files at 16, 128 and 1024 MiB, subject to
available space and the run budget. E03 adds 1 B to 1 MiB mutations, changes
across files, append, insert, truncate, rewrites and file or directory moves.
E04 varies offsets and observes actual content blobs and tree growth. E05
begins at 100 captures. E06 exercises branch-only, full history, both directions
and interrupted conversion. E08 starts with two simulated peers. E11 must use
a bounded disposable environment for disk exhaustion. E12 covers case,
normalization, reserved names, symlinks, modes, timestamps and sparse files on
all five desktop targets.
