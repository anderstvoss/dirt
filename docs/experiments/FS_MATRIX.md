# Filesystem fidelity matrix

The Phase 0 runner can plan and provision one disposable Linux filesystem
image per invocation. Run it as an ordinary user with authorized noninteractive
sudo for loop attach and detach and for mount and unmount. Use a dedicated,
runner-owned directory outside Git checkouts, with at least 15 GiB of free
host space after reserving the image. On a password-protected sudo account,
run `sudo -v` from the same terminal before starting each profile.

```sh
python3 experiments/run.py --lab-root "$LAB_ROOT" --fs-profile ext4 --repetitions 5 --dry-run
```

Choose `ext4`, `btrfs` or `exfat` and remove `--dry-run` on a provisioned host.
The runner uses E01 (`native-fidelity`) and E12 (`filesystem`). It retains
v2 `results.json` in the external lab root, with the observed filesystem and
mount options in `host.mount_profile`. Keep raw JSON outside the checkout.
If teardown fails, inspect the retained runner directory before retrying.

## Mounted run on Debian arm64

The owner authenticated sudo in a terminal on Debian 13.8 arm64, kernel
`6.12.118+deb13-arm64`, with Git 2.47.3 and checksum-verified Restic 0.20.0.
Formatting used e2fsprogs 1.47.2, btrfs-progs 6.14 and exfatprogs 1.2.9.
The runner formatted and mounted one image at a time, used synthetic fixtures,
and released each image before starting the next profile. The agent session
used for the initial dry runs still had `NoNewPrivs` enabled.

| Profile and evidence | Image | E01 direct Git bytes / Restic tree | E12 filename and clone observations |
| --- | ---: | --- | --- |
| [ext4](results/fs-matrix/ext4.json) | 256 MiB | 5/5 exact for each | On the default directory, case and NFC/NFD pairs coexisted. Both pairs collided in the casefold directory. Both directories accepted the raw byte name. Forced reflink failed. |
| [Btrfs](results/fs-matrix/btrfs.json) | 512 MiB | 5/5 exact for each | Case and NFC/NFD pairs coexisted, and the raw byte name round-tripped through enumeration. Forced reflink and a read-only subvolume snapshot each isolated a later overwrite. |
| [exFAT](results/fs-matrix/exfat.json) | 128 MiB | 5/5 exact for each portable byte control. The runner rejected the rich-metadata fixture first. | Case pairs collided, and NFC/NFD pairs coexisted. The [corrected rerun](results/fs-matrix/exfat-filesystem-rerun.json) recorded explicit rejection of the raw byte name. Forced reflink failed. |

The original exFAT filename probe surfaced Linux `EOVERFLOW` as a runner
error in all five repetitions. The targeted rerun at `5dfedaa` classified that
response as unsupported source and finished all five repetitions without a
runner error. The initial results are retained alongside the rerun.

The Git exact-byte result covers direct blob ingestion and checkout of the
portable native paths, including symlinks where the source supported them.
Strict Git validation flagged the literal nested `.git` path, so the checkout
excluded those entries. The intentionally filtered Git STEP control converted
CRLF on every profile. Restic kept the nested Git directory in each tested
tree.

### Metadata

| Property | ext4 and Btrfs | exFAT |
| --- | --- | --- |
| Mode and modification time | Git changed both. Restic matched both. | Per-file mode failed the source probe. Source mtime rounded to a 10 ms increment. Git changed the observed mtime, and Restic matched it. |
| Birth time | Both backends differed from the source. | Both backends differed from the source. |
| User xattrs, POSIX ACLs and hardlinks | Git lost all three. Restic matched all three. | Required xattrs, ACLs and hardlinks were rejected before capture. |
| Symlinks and empty directories | Both backends preserved symlink targets. Git omitted empty directories, and Restic kept them. | The source rejected symlink creation. Git omitted empty directories, and Restic kept them. |
| Sparse ranges in a 1 MiB file | The source exposed two 4 KiB data ranges. Git restored two 16 KiB ranges. Restic restored one full-length range despite `--sparse`. | The source exposed one full-length range. Both backends matched that range, so the run did not exercise a sparse exFAT source. |

Git and Restic reported successful operations for the metadata differences and
empty-directory omissions above. The lab detected them during readback.
The [earlier ext4 report](PHASE0.md) recorded 1 MiB allocated in the extended
Git restore and 32 KiB in the earlier Git smoke. This checkout reported 32 KiB
of logical data ranges on mounted ext4. Allocation and `SEEK_DATA`/`SEEK_HOLE`
ranges are different measurements, and the Git checkout paths differ.

The linked JSON retains per-repetition observations using results schema v2.
Timing measurements, machine-local paths and numeric runner IDs were omitted.
Filesystem name probes test source representation. The backends did not
round-trip those E12 names as a set. Foreign ownership, root metadata,
alternate streams, ZFS, NTFS, native APFS and Windows remain untested.
