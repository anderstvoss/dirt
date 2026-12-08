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


## Current local-first expansion

Preserve E01–E12 and all historical smoke evidence; the original table describes the initial registry, not new results. Current owner decisions are in [architecture](../../ARCHITECTURE.md), [roadmap](../planning/ROADMAP.md) and issues #13–#16. The following are extension targets. See the [Phase 0 report](PHASE0.md) for executed subcases and remaining work.

| Existing ID | Local-first extension |
| --- | --- |
| E01 | Exact binary fixtures (ASCII STEP, mixed LF/CRLF, BOM, arbitrary bytes, nested .git), original filesystem metadata and root metadata, native/supplemental round-trip, path safety and sparse semantics. |
| E02/E03 | Existing file-count/bytes and mutation sweep, balance order/cache/repetitions; staging overhead, dedup across source filesystem profiles, Git pack and optional LFS characterization. |
| E04/E05 | Restic chunker parameters, metadata overhead, long histories and native maintenance; forecast vs actual, explicit safe cleanup. |
| E06 | Independent Git root commits and explicit refs; creation without predecessor data, selective fetch, remote staging, conversion both ways as exploratory only. |
| E07 | Multiple independent datasets per repo and captures split across repos, content reuse, foreign-data coexistence and security boundary. |
| E08 | Local pure-model DAG identity/branch tests now; defer networked peer and ordered queue tests to Phase 3. |
| E09 | Safe local removal, no ancestry rewrite, unreplicated-content protection now; distributed deletion/retention conflict work deferred #9. |
| E10 | Catalog rebuild from native storage, independent complete-capture access, manifest listing/selective read, full workspace checkout/release; tree-only distributed exchange later. |
| E11 | Bounded failure injection for acquisition, locked/changing files, coherent multi-file fixtures, publication, restore, release, cancellation, recovery and capacity. |
| E12 | Linux/Windows x86-64 and ARM64, macOS ARM64; early profiles ext4, Btrfs, ZFS, NTFS, APFS CS/CI, exFAT; capabilities, drivers, mount options, privileges. SMB/NFS only practical protocol cases. |

Candidate experiment numbers E13–E20 discussed in #8 remain proposed; check registry before assigning new IDs, do not renumber historical evidence. Use E01/E06/E07/E10/E11 subcases to compare Git hash-keyed vs native path-shaped trees, Restic paired vs combined native snapshots, metadata envelopes vs native storage, checksumming, same acquired state for multiple backends, repository recoverability. The logical state is independent of the chosen encoding. Complete capture minimum placement unit; physical dedup and selective reads allowed. Scope and design alternatives: #13 (fidelity), #14 (identity), #15 (transactions/acquisition), #16 (representation).

## Shared acceptance and measurement contract

- Use synthetic deterministic fixtures and independent raw-byte cryptographic hashes; compare restored bytes, structure and supported metadata separately. Record expected source digest vs stored/readback digest; compare SHA-256 and BLAKE3 candidates without freezing format. Do not treat backend-native hashes as equivalent.
- Record source FS/profile, OS/arch, driver/mount/privilege information, backend versions/config, source acquisition method and consistency evidence. Test readable-open/locked and active writes, mmap, rename/delete, multi-file generations, nested Git, snapshot coverage. A live scan or staged copy alone cannot prove atomicity.
- Require complete independently restorable capture, no silent skipped files or implicit transformations, no success on incomplete native backup, no mutation of immutable history. Classify exact, unsupported source, permission-restricted, backend loss, destination incompatibility, safe rejection and explicit experimental translation separately. Use fresh-instance catalog rebuild, independent restore with predecessor unavailable, and bounded failure/retry cases.
- Record wall/CPU time, peak RSS, temporary/peak/final allocated and logical bytes, unique/reused bytes where observable, transfer volume, reclaimable bytes before/after authorized GC, uncertainty and forecast-vs-actual. Separate acquisition, ingestion, verification, restoration and maintenance costs. Report cache/order protocol, repeats and raw schema/version. Five or more repetitions for substantive comparisons; smoke tests not performance conclusions.
- Respect AGENTS.md and existing lab-root checks. No real workspaces, production repositories, remote credentials or unbounded disk exhaustion; use disposable lab paths only. Native environments unavailable must be explicitly marked untested, not simulated as conformance. Keep raw/bulk results outside checkout and sanitize evidence before publishing.
- Extend and maintain the existing experimental branch, integrate updated main or housekeeping PR without overwriting unrelated work, preserve existing runner compatibility and historical results. Submit small reviewable PRs; merge only with owner authorization. Record commands, failures, limitations, coverage and findings before changing architecture contracts.
