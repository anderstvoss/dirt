# Initial backend results

The complete December 7, 2026 smoke run used Git 2.47.3 and Restic 0.18.0 on
Debian 13.8, Linux ARM64 and ext4. Run `run-isrwkx_v` at harness revision
`eee41ff7bb5fdd54ac51f9a6bbbbf03b09339f1f` emitted 95 measurements with no
runner errors. All 18 clean restores matched regular file bytes and symlink
targets. An earlier full smoke run with the same harness file contents also
completed with no errors. Treat these as feasibility observations.

## E01 · Filesystem fidelity

| Property | Git clean restore | Restic clean restore |
| --- | --- | --- |
| Regular file bytes, symlink target and executable bit | Matched | Matched |
| Empty directory | Absent | Matched |
| Exact Unix modes and modification timestamps | Differed | Matched |
| Hardlink identity | Restored as separate files | Matched |
| User xattr and POSIX ACL | Absent | Matched |
| Sparse fixture, 1 MiB logical | 32 KiB allocated vs 8 KiB source | 1 MiB allocated vs 8 KiB source with `--sparse` |
| Ownership | Runner UID and GID matched | Runner UID and GID matched |
| Rename and delete in clean target | Matched | Matched |

Default overlay restoration updated expected content and kept the old filename,
deleted file and unrelated preexisting file on both backends. Restic's explicit
`--delete` removed all three extras in the disposable overlay. The sparse
allocation difference persisted. Results establish neither foreign ownership
restoration nor exact hole boundaries. Git will need a supplemental metadata
strategy for stronger fidelity. DIRT should stage and compare a restoration
before making it available as an exact workspace.

## E02 and E03 · Capturing a 4 KiB change

Allocated growth includes repository directories and metadata. Git growth
below is before explicit packing.

| Workload | Git time | Restic time | Git growth | Restic growth |
| --- | ---: | ---: | ---: | ---: |
| E02 · 16 MiB, 1 file | 0.305 s | 0.723 s | 16.03 MiB | 1.01 MiB |
| E02 · 16 MiB, 256 files | 0.004 s | 0.852 s | 80 KiB | 88 KiB |
| E03 · random, contiguous | 0.280 s | 0.853 s | 16.03 MiB | 1008 KiB |
| E03 · random, dispersed | 0.279 s | 0.832 s | 16.03 MiB | 15.84 MiB |
| E03 · compressible, contiguous | 0.079 s | 0.852 s | 92 KiB | 16 KiB |
| E03 · compressible, dispersed | 0.077 s | 0.745 s | 92 KiB | 16 KiB |

E02 also exercised 16 files at 16 and 32 MiB. Git GC and Restic repository
check were recorded separately. Restic's contiguous random change grew by
about 1.93 MiB in the earlier run; independent repository initialization and
layout can change incremental behavior, so chunk-boundary evidence belongs in
E04. Neither timing nor growth establishes a backend crossover. OS caching was
uncontrolled, order was fixed and there were fewer than five repetitions.
See [methodology](METHODOLOGY.md) for the exact run command and measurement scope.

See the [Phase 0 report](PHASE0.md) for the baseline reproduction, extended
lab results and native-host follow-up.
