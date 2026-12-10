# Phase 0 local backend feasibility

The results apply to synthetic fixtures on Debian 13.8, Linux
6.12.118+deb13-arm64, ARM64, and an ext4 mount with `rw,relatime,errors=remount-ro`.
The lab ran unprivileged with no effective capabilities. The workspace and
backend repositories were both on ext4. Versions were Git 2.47.3, Restic 0.18.0,
Python 3.13.5, GNU Time 1.9, and b3sum 1.8.1. At the audit the ext4 volume had
about 35 GiB free. The system temporary directory was almost full and on tmpfs,
so the lab used an external ext4 directory. Restic, GNU Time and b3sum came
from extracted Debian packages without system installation.

## Reproduction and evidence

Run the commands from the specified revisions with the tools on `PATH`. Supply
`--time /path/to/time` if GNU Time is outside its default location. Use an empty
lab root with room for the suites. The runner uses a 15 GiB minimum free-space
floor, a 10 GiB aggregate estimated lab budget and a 1 GiB per-dataset ceiling.
Named Phase 0 cases reserve against a 16 MiB input budget. The original sweep
uses 16 or 32 MiB payloads. Timing used ordinary OS cache conditions with the
Restic cache disabled. The five-repeat runs alternated the order of Git and
Restic in the legacy sweep and the order of checksums and staging commands
in the corresponding v2 cases. No cache was flushed.

| Evidence | Checkout | Runner arguments after `--lab-root` | Result |
| --- | --- | --- | --- |
| Unmodified baseline `run-oc_x3jmo` | `99590c75c685355f7f0bd56945ddcf1e4b7833b0` | `--experiment all` | 95 measurements, 18/18 byte-exact clean restores, no runner errors |
| Phase 0 `run-t1fzulcx` | `02691083f7002824ee5d64371dfbfeca9f229329` | `--experiment phase0 --repetitions 5` | 45 case runs, 1,820 timed native commands, no runner errors |
| Balanced legacy sweep `run-axhy78iw` | `605e3ae6d6398345f42f93f4acb980923bc930d7` | `--experiment all --repetitions 5` | 475 measurements, 90/90 byte-exact clean restores, no runner errors |
| Targeted follow-ups | `605e3ae6d6398345f42f93f4acb980923bc930d7` | `--experiment phase0 --case NAME` | `live` (`run-qn1kxgev`), `transactions` (`run-4o1tkhxo`), `workspace-failures` (`run-y9k_i44p`), `repository-identity` (`run-7zebkaxy`). All passed. |

For example, the ext4 Phase 0 run used the following command with the package
executables on `PATH`.

```sh
python3 experiments/run.py --lab-root /var/tmp/dirt-phase0-evidence --experiment phase0 --repetitions 5 --time /path/to/gnu-time
```

The runner receipt records the resolved lab and tool paths. The run identifiers
point to local `results.json` files. The report is the
sanitized evidence for review. Raw manifests, native repositories and workload
bytes stay outside the checkout.

## E01 and E12 · Fidelity and filesystem profile

Mounted ext4, Btrfs and exFAT profile results are in the
[filesystem matrix](FS_MATRIX.md).

| Property | Native Git | Native Restic | Git with supplemental record |
| --- | --- | --- | --- |
| ASCII STEP with CRLF | An explicit `.gitattributes` rule converted CRLF to LF. `hash-object --no-filters` preserved the original hash. | Exact | Exact |
| Mixed endings, UTF-8 BOM, UTF-16 BOM, arbitrary binary, empty file | E01 v1 covers ordinary files. Filter behavior depends on attributes. | Exact | Exact with direct ingestion |
| Nested Git directory | A literal `.git` tree reached the object store via plumbing, then failed strict fsck with `hasDotgit`. | Restored as ordinary entries | Encoded components or hash keys kept literal names out of the native tree. Materialization restored names from the verified record. |
| Empty directory | Absent in the v1 index-based restore | Exact | Recreated from the verified record |
| Exact Unix modes, mtime, same runner UID/GID, hardlinks, xattrs and ACLs | V1 lost exact mode, mtime, hardlinks, xattrs and ACLs. The runner UID/GID matched. | Matched on tested paths | Matched using the sidecar and Linux restoration helpers |
| Symlink target | Exact on ext4 | Exact | Exact |
| Sparse file | Allocation differed in v1 | Allocation differed even with `--sparse` | Byte-equivalent. Exact extent layout was outside the encoding. |
| Birth time, foreign ownership, streams and root metadata | Untested | Untested | Untested |

The E01 extension source held 31 regular files and about 1.03 MiB of logical
data, mostly the sparse fixture. It included a real synthetic nested Git
directory. Same-owner observations do not establish preservation of foreign
ownership.

E12 observed distinct case pairs and distinct NFC/NFD filename pairs on this
ext4 mount. An arbitrary non-UTF-8 filename round-tripped through enumeration.
The canonical fixture encoding sorts filename bytes and distinguishes raw
bytes from replacement characters. The v2 inventory compares descendant
metadata and uses allocation as a sparse indicator. Its digest excludes
physical allocation counts and includes the coarse sparse flag in filesystem
state. Neither a byte hash nor that flag verifies exact hole locations.

## E06, E07 and E10 · Capture representations and availability

| Candidate | Observed behavior | Implication for the local core |
| --- | --- | --- |
| Git directory-shaped tree with encoded components and supplemental record | Independent refs pointed to parentless commits. Both tree layouts reused the same blob IDs for identical files. | Use an explicit immutable capture ref and independent ancestry record. A literal native Git path can be invalid even when the source filesystem permits it. |
| Git hash-keyed tree with supplemental record | Independent materialization and selective object reads worked using relative path-to-object mappings in the sidecar. | Compare tree and manifest cost on deeper, larger trees before choosing a layout. Sidecar indexing remains necessary to recover metadata and original paths. |
| Git persistent and disposable bare stages | A persistent stage pushed two datasets. An independent disposable stage created and pushed a child without its predecessor. Selective fetch added one requested ref to the receiving repo. | Treat source staging and native Git object staging independently. Test real transfer bytes, pack negotiation, stage reuse and peak staging. |
| Restic combined snapshot spanning `data` and `meta` | One tagged snapshot contained both roots. Native enumeration and selective dump recovered the record and a file. | First Restic prototype candidate. It reduces publication surfaces compared with a paired group. |
| Restic paired snapshots | Two tagged roles restored to a synthetic envelope. The verified sidecar held both identity and ancestry. | Require both roles, success receipts and independent verification before complete publication. Native snapshot existence is insufficient. |

Both stores held two datasets. A child's logical parent UUID was recorded
without the predecessor being present in the child's repository. Fresh native
enumeration recovered tagged snapshots or Git refs plus the immutable records.
File-backed Git push and fetch used Git's native transport. Restic copied the
combined capture to the second repository. The original first capture was
removed using Git ref deletion and GC, or Restic forget and prune. Retained
captures were verified independently afterward, including the child with its
original parent absent from the retained set. The Git restores checked the
repository manifest against the trusted fixture before materializing. This is
a lab oracle. Path validation and a production restore trust model remain open.
A separate E10 probe recovered a generated repository UUID from a Git identity
ref through a path alias and another from a tagged Restic identity snapshot.
The instance ID survived deletion of the local catalog. Clone ownership and
duplicate-receipt policy are open.

## E01–E04 · Resource observations

| Five-repeat workload | Observed result |
| --- | --- |
| SHA-256 CLI, one 16 MiB random file | Median 8.8 ms (7.9–10.1 ms), median peak RSS 3.6 MiB |
| BLAKE3 CLI, same file, one thread | Median 9.6 ms (9.4–11.3 ms), median peak RSS 18.2 MiB |
| Full copy of the same file class | Median 10.9 ms (3.2–20.6 ms). Linked and hardlinked commands had medians of 1.0 ms and 0.7 ms and lacked post-write isolation. |
| Restic 8 MiB random input, sequential 4 KiB insert then append | Insert added 1092–3000 KiB and append 508–2388 KiB. The subsequent 8 KiB truncation added 504–2380 KiB. Rename added 12 KiB. |
| Restic 8 MiB repeated-byte input, same mutation chain | Insert and append added 16 KiB each. Truncate and rename added 12 KiB each. |

E02 and E03 medians for a 4 KiB change show how both file count and
mutation locality affected allocated growth. Git below is before explicit GC.

| Workload | Git wall time / growth | Restic wall time / growth |
| --- | ---: | ---: |
| 16 MiB, one file | 0.297 s / 16,412 KiB | 0.751 s / 1,496 KiB |
| 16 MiB, 256 files | 0.005 s / 84 KiB | 0.726 s / 88 KiB |
| Random, contiguous edit | 0.299 s / 16,412 KiB | 0.849 s / 1,392 KiB |
| Random, dispersed edit | 0.301 s / 16,412 KiB | 0.744 s / 16,368 KiB |
| Repeated-byte input, contiguous edit | 0.075 s / 92 KiB | 0.733 s / 16 KiB |

These are CLI observations under a warm source cache, with process start
included and one file per trial. They do not select a checksum algorithm
for the Rust implementation or isolate Restic's chunker. Native repositories
were initialized independently, and chunk boundaries and compression
interact with the input. The sparse fixture was 1 MiB logical, with 8 KiB
allocated on the source and 1 MiB allocated in the extended Git and Restic
restores. Sparse differences were the only selected metadata differences
in the four Git and four Restic layout restore comparisons.

In the Git layout case, the first push added 340–344 KiB allocated and the
second added 36 KiB while reusing identical blobs. The disposable one-capture
stage used 400–404 KiB and the persistent two-capture stage used 496–500 KiB.
Deleting the first capture and running GC reduced allocated repository size
by 320–324 KiB, which includes the effect of packing retained objects.
The first, paired Restic capture added 48 KiB, the subsequent combined
capture added 16 KiB on a repository with shared payload, and forget plus
prune reduced allocation by 24 KiB. These are operation deltas, with layout
and repository history changing together. Wire bytes, true peak allocated
space, long history and forecast accuracy remain open.

## E11 · Acquisition and publication

- Rechecks detected a same-size memory-mapped write with mtime reset, directory
  entry creation/deletion/rename and a nested Git index creation. Two matching
  scans also saw a stable but mixed two-file generation. A repeatable scan by
  itself cannot establish application consistency. A synchronized follow-up
  placed a writer between two file reads and detected the torn readback.
- An open unchanged file remained readable. A cooperating process could not
  acquire the held exclusive Linux advisory lock, while an ordinary read
  succeeded. Windows mandatory sharing behavior and unsaved application memory
  were outside the run.
- Linked and hardlinked paths reflected an overwrite. Full staging preserved the
  copied bytes after the overwrite. Explicit reflink cloning failed on this ext4
  mount with fallback disabled. The copy result applies after acquisition. It
  establishes no snapshot guarantee for files written during copying.
- A forced Restic backup of an unreadable required file returned exit 3 and still
  emitted a native snapshot ID. The follow-up found the partial snapshot in
  native enumeration. The publication model left it unadvertised.
  Treat native success status and independent readback as separate gates. A
  passed native integrity check cannot verify the original acquired state's
  expected hashes or application consistency.
- A bounded file-size limit made an 8 KiB write fail against a 4 KiB cap. This
  exercised EFBIG. A subprocess killed before publication left no complete
  record. The journal prototype reused an intent UUID on retry and recovered
  the complete record when the completion receipt still showed intent. Atomic
  replace and file/directory fsync were exercised on ext4. Actual power loss,
  ENOSPC, concurrent operations and interruption inside maintenance or
  destination replacement require follow-up.
- A dirty workspace micro-model kept its file when capture publication failed,
  then released it after the retry saved the bytes. A failed staged verification
  kept a preexisting unmanaged destination untouched. These tests used a
  single-file workspace with exclusive lab ownership.

## Native-host handoff

| Profile | Status | Next fixture and environment requirements |
| --- | --- | --- |
| ext4 on Linux ARM64 | Tested at the mount above | Add privilege-separated ownership, root metadata, hole maps and a hard-quota ENOSPC fixture. Repeat on Linux x86-64. |
| Btrfs | Untested | Use an isolated filesystem and subvolume. Force reflink, compare extent sharing through a post-clone overwrite, and check read-only snapshot coverage and nested subvolumes. |
| ZFS | Untested | Use an isolated pool dataset, capture snapshot and clone scope, record ACL/xattr properties and pool allocation. |
| NTFS | Untested | Use native Windows x86-64 and ARM64. Record driver and case flags. Test alternate data streams, ACL/SID, reparse points, timestamp precision and mandatory sharing/VSS with an isolated volume. |
| APFS case-sensitive and case-insensitive | Both untested | Use separate scratch volumes on macOS ARM64. Compare normalization, flags, resource forks, clone behavior and snapshot scope. |
| exFAT | Untested | Use an isolated disposable volume. Probe timestamp granularity, case behavior and unsupported links and ACLs. Exercise profile rejection before materialization. |
| SMB and NFS | Untested protocol profiles | If needed, record server/client versions, cache policy and identity mapping on isolated exports. Compare lock and timestamp behavior to a native filesystem run. |

The current runner requires Linux. Port the small fixture/probe interfaces
before the Windows and macOS native runs. Use matching source and destination
capability profiles. Record the backend repository filesystem separately.
Do not count emulated environments as native filesystem conformance.

## Priorities for the Rust core

1. Implement independent generated dataset and capture IDs and a versioned
   record with unresolved parent IDs. Keep repository and instance identities
   persistent and separate from native locators. Extend the receipt probe to
   cloning, transfer and reopening before freezing the catalog layout. Keep staging preferences
   local. Record the actual acquisition method as provenance.
2. Implement a streaming manifest over an acquired view, with independent
   readback verification and a capability check before materialization.
   Preserve exact file bytes, including existing Git directories. Treat
   unsupported required attributes as a rejection until their restore path
   is covered. Freeze canonical vectors only after raw Windows/macOS path and
   metadata formats are understood.
3. Prototype combined Restic publication and direct Git object ingestion.
   Publish only after successful storage and verification. Test durable staged
   records, interruption after verification, idempotent native publication,
   unverified native remnants, no-clobber replacement, release and maintenance
   recovery before advertising durable complete availability.
4. Follow with native snapshot and locally trusted application preparation
   experiments. Compare an explicit prepare/resume acknowledgement and timeout
   with an uncoordinated writer, using the same synthetic multi-file fixture.
   Allow hooks only from locally authorized configuration. Resume promptly
   once an isolated acquired view exists, including failure cleanup. Keep
   executable choices out of the replicated record. Measure across larger
   working sets, long histories,
   independent Restic chunker settings and controlled network transport.
   Track actual peak temporary storage, wire bytes, compression/deduplication
   effects and forecast error before choosing staging defaults.
