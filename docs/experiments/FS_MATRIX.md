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

## Hosted APFS and NTFS evidence

The [first hosted run (48669856124)](https://github.com/anderstvoss/dirt/actions/runs/48669856124)
ran on `main` at `107a0094ee6395e000852c44d0ba8c4226b74704`. It
reported APFS birth time as unsupported, missed all NTFS component
boundaries and both Server 2025 absolute path boundaries, and checked DOS
device spellings by creation and enumeration alone.

The [Dec 10 rerun (48707731346)](https://github.com/anderstvoss/dirt/actions/runs/48707731346)
ran on `fe-3/hosted-results` at `c992e5317b012339ae35f7db01e367c168693cec`.
All three jobs passed with Python 3.13.17 and fresh synthetic fixtures.
The linked JSON uses hosted probe schema v2. It contains measurements, fixed
fixture spellings and platform versions. The artifact review found no runner
identifiers or absolute paths.

These are **source-filesystem observations only**. The run performed no
Git or Restic capture and restore. The proposed next increment is
same-profile capture and restore with both backends, verifying names,
payload bytes, metadata and sparse allocation separately.

| Profile and evidence | Runner and reported OS version | Volume | Case and NFC/NFD pairs | Plain component / path | Extended component / path |
| --- | --- | --- | --- | --- | --- |
| [APFS case-sensitive](results/fs-matrix/apfs-cs.json) | `macos-15`, macOS 15.8.3 arm64 | 512 MiB image | Case coexisted. NFC/NFD collided. | 255 / 1,023 bytes | Windows API only |
| [APFS case-insensitive](results/fs-matrix/apfs-ci.json) | `macos-15`, macOS 15.8.3 arm64 | 512 MiB image | Both collided. | 255 / 1,023 bytes | Windows API only |
| [NTFS system](results/fs-matrix/ntfs-windows-2025-system.json) | `windows-2025`, Windows 10.0.26100 x86_64 | Existing system volume | Case collided. NFC/NFD coexisted. | 255 / 32,744 | 255 / 32,744 |
| [NTFS VHDX](results/fs-matrix/ntfs-windows-2025.json) | `windows-2025`, Windows 10.0.26100 x86_64 | 512 MiB dynamic VHDX | Case collided. NFC/NFD coexisted. | 255 / 32,744 | 255 / 32,744 |
| [NTFS system](results/fs-matrix/ntfs-windows-11-arm-system.json) | `windows-11-arm`, Windows 10.0.26200 arm64 | Existing system volume | Case collided. NFC/NFD coexisted. | 255 / 32,762 | 255 / 32,762 |
| [NTFS VHDX](results/fs-matrix/ntfs-windows-11-arm.json) | `windows-11-arm`, Windows 10.0.26200 arm64 | 512 MiB dynamic VHDX | Case collided. NFC/NFD coexisted. | 255 / 32,762 | 255 / 32,762 |

The path probes found the longest ASCII name or nested path they could
create and remove from the chosen scratch roots. Windows counts are UTF-16
code units and omit the extended prefix in reported lengths. CPython counts
that prefix toward its 32,767-unit argument limit. `LongPathsEnabled` was
enabled on both runner images. The first rejected component returned WinError
123 on all four NTFS profiles and both path forms. The first rejected
absolute path returned WinError 123 on Server 2025 and WinError 3 on arm64.
The probe records these as path API rejections. The reason for the
18-unit difference between the two images is unresolved. [Windows path
length documentation](https://learn.microsoft.com/en-us/windows/win32/fileio/maximum-file-path-limitation)

### Names and Git escaping

- **APFS** rejected the raw invalid UTF-8 name with errno 92. Both images
  preserved the tested DOS device names, control characters, backslash and
  trailing dots and spaces. Slash is a path separator.
- **NTFS** preserved and enumerated the test name containing a lone UTF-16
  surrogate. Both path forms rejected directory creation for `*`, `?`,
  `"`, `<`, `>`, `|` and the control character with WinError 123, and
  rejected the colon with WinError 267. Slash and backslash are path
  separators. Deletion checks require an enumerated fixture entry.
- **NTFS DOS device spellings** `CON`, `NUL.txt`, `AUX`, `PRN`, `COM1`,
  `COM¹` and `LPT1` were all literal entries on all four profiles.
  `os.scandir` showed the exact spelling. Plain and extended metadata-only
  `CreateFileW` opens both reached the same entry, and both path forms
  deleted it in separate disposable fixtures. The first run had rejected
  `NUL.txt` with WinError 3. The rerun used neutral parent components so
  reserved test labels could only occur at the final path component. Keep
  these findings scoped to the tested runner APIs and directory operations.
  [Microsoft naming rules](https://learn.microsoft.com/en-us/windows/win32/fileio/naming-a-file),
  [Microsoft directory handle API](https://learn.microsoft.com/en-us/windows/win32/fileio/obtaining-a-handle-to-a-directory)

| Requested spelling | APFS case-sensitive and case-insensitive | NTFS system volumes | NTFS VHDX volumes |
| --- | --- | --- | --- |
| `trail.` or `trail ` (trailing space) | Exact spelling in either case. | Both requests created `trail`. Plain open and deletion reached it. Extended calls using the requested spellings failed with WinError 2. | Same as system volumes. |
| `.git.` alongside `.git` | Both spellings coexisted. | Plain path resolved to `.git`. Extended open of `.git.` failed with WinError 2. | Same as system volumes. |
| `git~1` alongside `.git` | Both spellings coexisted. | No distinct `git~1` entry. Both path forms opened the enumerated `.git` entry. | Both spellings coexisted. |

The case pairs for `.git`, `.gitattributes`, `.gitignore` and
`.gitmodules` all coexisted on case-sensitive APFS and collided on
case-insensitive APFS and all NTFS profiles. The trailing-spelling losses
and system-volume alias demonstrate why a different input spelling may
reach the same entry. The escaping rule covers these filesystem behaviors.
[Git escaping rule (#16)](https://github.com/anderstvoss/dirt/issues/16) ·
[Collision checks (#20)](https://github.com/anderstvoss/dirt/issues/20)

### Metadata

| Property | Both APFS profiles | All four NTFS profiles |
| --- | --- | --- |
| Hardlinks | Both paths referred to the same file and reflected an overwrite. | Same identity and shared overwrite in the hosted administrator context. |
| Symlinks | A dangling relative target round-tripped without effective root. | A dangling relative target round-tripped with an administrator token, Developer Mode enabled and `SeCreateSymbolicLinkPrivilege` listed. |
| Modification time | 46/46 requests matched. Smallest observed step 1 ns, with up to nine fractional digits. | 9/46 requests matched. Smallest observed step 100 ns, with up to seven fractional digits. |
| Birth time, 32 newly created files per profile | Native `getattrlist(ATTR_CMN_CRTIME)` through `ctypes` returned up to nine fractional digits. Python `st_birthtime` had float spacing of about 239 ns at the sampled epoch and was rounded to microseconds for an auxiliary readout of up to six digits. | Integer `st_birthtime_ns` returned up to seven fractional digits on all four profiles. The first run sampled four files per profile and saw six on the Server 2025 VHDX and seven on the other three. |
| Mode bits | Readback matched `0400` and `0700`. | Readback gave `0444` and `0666` after requests for `0400` and `0700`, respectively. |
| xattrs and alternate data streams | A synthetic xattr round-tripped through `xattr`. The ADS test uses the Windows API. | A named ADS round-tripped independently of the primary data. The xattr test uses macOS `xattr`. |
| Sparse allocation | 4,096 bytes allocated for 1,048,598 logical bytes. | 65,536 bytes allocated for 1,048,598 logical bytes after setting the sparse flag. |

The mtime probe writes controlled values and reads them back. Birth-time
fractional digits describe the returned creation timestamps. Both sparse
probes read a zero-filled prefix and measured storage allocation via
`st_blocks` or `GetCompressedFileSizeW`. Hole layout requires a separate
range query. [Darwin creation-time API](https://developer.apple.com/library/archive/documentation/System/Conceptual/ManPages_iPhoneOS/man2/getattrlist.2.html) ·
[Windows symlink API](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-createsymboliclinkw)

ReFS Dev Drive was skipped deliberately on
[`windows-2025`](results/fs-matrix/refs-windows-2025.json) and
[`windows-11-arm`](results/fs-matrix/refs-windows-11-arm.json). The 50 GB
Dev Drive minimum exceeds the disposable image budget. No probe reported
a timeout or a permission-restricted outcome. [Microsoft Dev Drive
requirements](https://learn.microsoft.com/en-us/windows/dev-drive/)
