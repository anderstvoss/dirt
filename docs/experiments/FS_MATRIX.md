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
round-trip those E12 names as a set. The mounted Linux run did not test
foreign ownership, root metadata, alternate streams, ZFS, NTFS or native APFS.

## First hosted APFS and NTFS run

The [Dec 10 hosted run](https://github.com/anderstvoss/dirt/actions/runs/48669856124)
ran on `main` at `107a0094ee6395e000852c44d0ba8c4226b74704`. All three jobs
passed. Each profile used one set of fresh synthetic fixtures with Python
3.13.17. The JSON preserves the hosted probe's schema v1, classifications and
measurements. The artifact review found no runner identifiers or absolute
paths.

These are **source-filesystem observations only**. The run performed no
Git or Restic capture and restore. A proposed next increment is to test
same-profile capture and restore with both backends, verifying names, payload
bytes, metadata and sparse allocation separately and recording explicit
rejections and any silent loss (#13, #16).

| Profile and evidence | Runner and reported OS version | Volume | Case and NFC/NFD pairs | Path probe (ASCII component / absolute path) |
| --- | --- | --- | --- | --- |
| [APFS case-sensitive](results/fs-matrix/apfs-cs.json) | `macos-15`, macOS 15.8.2 arm64 | 512 MiB image | Case pair coexisted. NFC/NFD collided. | 255 / 1,023 bytes |
| [APFS case-insensitive](results/fs-matrix/apfs-ci.json) | `macos-15`, macOS 15.8.2 arm64 | 512 MiB image | Both collided. | 255 / 1,023 bytes |
| [NTFS system](results/fs-matrix/ntfs-windows-2025-system.json) | `windows-2025`, Windows 10.0.26100 x86_64 | Existing system volume | Case collided. NFC/NFD coexisted. | Both probes ended with WinError 123. |
| [NTFS VHDX](results/fs-matrix/ntfs-windows-2025.json) | `windows-2025`, Windows 10.0.26100 x86_64 | 512 MiB dynamic VHDX | Case collided. NFC/NFD coexisted. | Both probes ended with WinError 123. |
| [NTFS system](results/fs-matrix/ntfs-windows-11-arm-system.json) | `windows-11-arm`, Windows 10.0.26200 arm64 | Existing system volume | Case collided. NFC/NFD coexisted. | WinError 123 / 32,762 UTF-16 code units |
| [NTFS VHDX](results/fs-matrix/ntfs-windows-11-arm.json) | `windows-11-arm`, Windows 10.0.26200 arm64 | 512 MiB dynamic VHDX | Case collided. NFC/NFD coexisted. | WinError 123 / 32,762 UTF-16 code units |

The path values are observed directory create/remove boundaries for ASCII
names under the probe roots. The probe handled WinError 3 and 206 as length
rejections and exited without a boundary on WinError 123. The Server 2025
errors therefore establish no path limit, and the arm64 path measurement
applies to the tested API and root. [Windows path length documentation](https://learn.microsoft.com/en-us/windows/win32/fileio/maximum-file-path-limitation)

### Names and Git escaping

- **APFS** rejected the raw invalid UTF-8 name with errno 92. Both images
  preserved all other tested reserved-name spellings verbatim, including DOS
  device names, control characters, backslash, and trailing dots and spaces.
  Slash was classified as a separator without a creation attempt.
- **NTFS** preserved and enumerated the test name containing a lone
  UTF-16 surrogate. Slash and backslash were skipped as separators. The tests
  rejected `*`, `?`, `"`, `<`, `>`, `|` and the control character with
  WinError 123, and rejected the colon directory with WinError 267. Creating
  the trailing-dot and trailing-space directories returned success, but
  neither requested spelling appeared in the listing.
- **NTFS DOS device names** returned a surprising `exact` for `CON`, `AUX`,
  `PRN`, `COM1`, `COM¹` and `LPT1` across all four profiles. The
  directory-only probe passed an absolute path to `os.mkdir` and then
  checked for the literal spelling in enumeration. `NUL.txt` failed with
  WinError 3. Keep the recorded results and treat those successes as
  specific to this creation and enumeration path. The portable Windows
  naming rules reserve those spellings. [Microsoft naming rules](https://learn.microsoft.com/en-us/windows/win32/fileio/naming-a-file)
- **Git spellings** compared literal `.git` with `.GIT`, `.git.` and
  `git~1`, and compared case variants of `.gitattributes`, `.gitignore`
  and `.gitmodules`. Every pair coexisted on APFS case-sensitive. On APFS
  case-insensitive the four case pairs collided, while `.git.` and
  `git~1` coexisted with `.git`. On NTFS the four case pairs and
  `.git.` collided. `git~1` collided on both system volumes and
  coexisted on both fresh VHDX volumes. The probe did not query 8.3 alias
  assignments or Git's handling of these names. These source observations
  inform the existing Git escaping rule (#16).

### Metadata

| Property | Both APFS profiles | All four NTFS profiles |
| --- | --- | --- |
| Hardlinks | Both paths referred to the same file and reflected an overwrite. | Same identity and shared overwrite in the hosted administrator context. |
| Symlinks | A dangling relative target round-tripped without effective root. | A dangling relative target round-tripped with an administrator token, Developer Mode enabled and `SeCreateSymbolicLinkPrivilege` listed. The run did not isolate which setting was sufficient. |
| Modification time | 13/13 requested values matched. The smallest observed step was 1 ns. | 8/13 values matched. The smallest observed step was 100 ns. |
| Birth time | The probe reported `unsupported source`. Its CPython 3.13.17 read path requires `st_birthtime_ns`, which that build exposes on Windows only. APFS birth-time precision remains unmeasured. | The greatest number of non-trailing-zero fractional digits among four newly created files was seven on both system volumes and the arm64 VHDX, and six on the Server 2025 VHDX. The probe did not set birth times or measure their resolution. |
| Mode bits | Readback matched `0400` and `0700`. | Readback gave `0444` and `0666` after requests for `0400` and `0700`, respectively. |
| xattrs and alternate data streams | A synthetic xattr round-tripped through `xattr`. The Windows ADS probe was skipped. | A named ADS round-tripped independently of the primary data. The macOS xattr probe was skipped. |
| Sparse allocation | 4,096 bytes allocated for 1,048,598 logical bytes. | 65,536 bytes allocated for 1,048,598 logical bytes after setting the sparse flag. |

The two sparse probes read back a zero-filled prefix and measured allocation
via `st_blocks` on APFS and `GetCompressedFileSizeW` on NTFS. They did
not enumerate hole boundaries. Timestamp steps are observed differences
between write/read samples. For APFS birth-time follow-up, use a native
nanosecond readout. For Windows symlinks, test with a standard token and
controlled Developer Mode and privilege settings. [CPython 3.13.17 stat source](https://github.com/python/cpython/blob/v3.13.17/Modules/posixmodule.c#L2158-L2163),
[Windows symlink API](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-createsymboliclinkw)

ReFS Dev Drive was skipped deliberately on
[`windows-2025`](results/fs-matrix/refs-windows-2025.json) and
[`windows-11-arm`](results/fs-matrix/refs-windows-11-arm.json). The
workflow emits the skip records because the Dev Drive size requirement
exceeds the disposable image budget. Remaining coverage gaps include
non-admin Windows links, APFS birth-time precision, ACLs and foreign
ownership. No probe reported a timeout or a permission-restricted outcome.
