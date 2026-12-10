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
strategy for stronger fidelity. Dirt should stage and compare a restoration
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
See the [filesystem matrix](FS_MATRIX.md) for mounted ext4, Btrfs and exFAT
profile results.

## Prior planning evidence

These observations came from planning on December 6 and 7, 2026, before this
lab existed. They used ad hoc scripts on Linux x86-64 with Git 2.47.3. Restic
was unavailable, so Git was compared only against a simplified fixed-chunk
model, not real Restic chunking. The results are not reproduced by the
current harness. Treat them as context for E02, E03 and E08, not as evidence
of a backend crossover.

### Git object growth against a fixed-chunk model

Eight versions of deterministic incompressible data, automatic GC disabled
during capture, then `git gc`. Sizes are packed Git object bytes against an
uncompressed 1 MiB per-file chunk model.

| Base | Change per version | Git packed | Fixed-chunk model | Median commit |
| --- | --- | ---: | ---: | ---: |
| 64 KiB | 256 B | 72.4 KiB | 512 KiB | 9.1 ms |
| 4 MiB | 256 B | 4.010 MiB | 11 MiB | 121.1 ms |
| 8 MiB | 256 B | 8.012 MiB | 15 MiB | 230.3 ms |
| 4 MiB | 10% contiguous | 8.252 MiB | 12 MiB | 118.1 ms |
| 8 MiB | 10% contiguous | 15.909 MiB | 22 MiB | 238.9 ms |
| 4 MiB | full replacement | 32.015 MiB | 32 MiB | 126.6 ms |

Loose objects held roughly one full copy per version before packing. GC took
45 ms to 2.2 s. A second sweep over 4 MiB split into 1 to 512 files showed
packed growth close to the changed bytes for renames, small edits and
whole-file replacement. Packing favoured Git for localized edits in these
synthetic cases. Real Restic content-defined chunking was not measured.

### In-memory graph reconciliation model

Four simulated peers exchanged immutable capture records by set union.

- Fixed topology: 18 records across 4 datasets with selective subscriptions.
  All 1,000 seeded random pairwise contact schedules converged, with a median
  of 9 and a maximum of 44 contacts. Divergent tips and intermediate captures
  were retained. Repeated contacts after convergence transferred nothing.
- Continuous writes: 1,000 simulations of 200 rounds with three writers, a 25%
  write probability per round and 15% forks from known ancestors. A mean of
  about 150 captures produced about 22 tips, with no lost records or invalid
  parents. After writes stopped, all runs converged, with a median of 4 and a
  maximum of 15 further contacts.

The model assumed reliable, instantaneous full metadata exchange and one shared
dataset in the continuous case. It did not model networks, authorization or
payload transfer.
