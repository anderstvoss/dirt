# Restic adapter

The Linux adapter uses Restic 0.20.0 or later. Level 2 requires a mount and UTS
namespace, and an unprivileged user namespace when running as a regular user.
It uses util-linux `unshare`, `mount`, and `setpriv` plus GNU coreutils. A
namespace setup failure returns `NamespaceUnavailable`.

## Coordinator binding

A borrowed `dirt_restic::Repository` implements
`dirt_backend::RepositoryBackend`. Supply it with the caller's normal
credential settings and pass `Box::new(&repository)` in the coordinator's
repository map. The adapter validates Restic v1 and v3 recovery payloads
and preserves exact host-token and snapshot ownership checks.

The coordinator passes a verified seal digest with each publication.
A conflicting capture ID is an integrity error. Cancellation checks for
published record snapshots even before the index records completion.
Orphan cleanup forgets the complete snapshot and any unpublished marker
owned by the same journaled host tokens.

The native cache is a separate rebuildable role. Restic resolves and manages
it independently of operation scratch. Backup staging and verification
readback are temporary. Placement comes from a complete snapshot with a
committed record marker.

## Storage and recovery

A complete snapshot holds `/data` and `/meta`. File payloads live under
`/data/<first two hex digits>/<lowercase SHA-256>`, once per distinct
nonempty payload. Directories, empty files, symlinks, hardlink groups and all
captured filesystem metadata are represented by the `entries` section.
`/meta` holds `record`, `record.digest`, the `filesystem` bundle, the optional
`capture` bundle, and a README with a Python 3 standard-library recovery
script. The script verifies the part and state digests, skips unknown
ancillary sections and rejects unknown critical sections. A publication
marker has the same two roots, with empty `/data` and the record and digest in
`/meta`. Level-1 snapshots return a typed unsupported-layout error. Earlier synthetic
level-2 fixtures with standalone manifests use the superseded unfrozen
record grammar.

Publish takes the shared [payload spool](../dirt-backend/README.md)
and the corresponding record and metadata parts. The adapter stages blobs
by reflink or extent copy and verifies their digests. Restic receives the
complete blob set of every capture and may deduplicate at the chunk layer.
`read_metadata` returns the verified record and original metadata parts,
including any unknown ancillary sections.
It reads back and verifies the complete snapshot before
writing a pending record. Successful pending readback precedes the tag
operation that publishes the marker. Exit 3 can leave an orphan snapshot
and never publishes a marker. The verification compares native fields and
the blob inventory with the digest-verified capture objects.

Restore takes an explicit destination, restores the native trees privately,
and verifies every blob before assembling the filesystem tree next to the
destination. The shared materializer frees each downloaded blob after its
last copy. The manifest supplies the raw names, links, ownership, modes,
xattrs and nanosecond mtimes. FIFOs and devices use only the filesystem
bundle. Device creation can return `EPERM` when the restore lacks
`CAP_MKNOD`. The restore continues and reports each path as
`DeviceNotRestored` with `Verification::Partial`. `FidelityReport` keeps
repository integrity, file bytes, filesystem fidelity and declared capture
coverage separate. A failed restore exposes the evidence available at
failure through `fidelity_report()`. Successful reports can
also contain ownership and xattr application differences. Content differences,
unverified required fields, or other metadata differences prevent
installation. Source xattrs are never written into native Restic nodes.
The recovery README for captures with FIFO or device entries includes
special-file support. Captures using the original entry kinds retain their
original embedded README bytes. The manifest also determines which xattrs
are required. The `observations`
section may contain observed account names and birth times.

Native download uses Restic `--sparse` for logical payload blobs. The
shared materializer uses the captured `linux.data` map when present,
independently of how Restic allocated the downloaded blob. It writes the
recorded data ranges and checks the resulting logical map.
`restore_capture_with_allocation` accepts `SparsePolicy::Dense` to write all
bytes of mapped files and report the resulting allocation comparison.
Legacy manifests leave allocation unspecified.

## Private namespaces and credentials

The backup namespace mirrors absolute host paths inside a private root so
Restic sees exact `/data` and `/meta` roots without needing host mount points
or an empty `/srv`. Those two paths are reserved during backup. Use absolute
paths for local repository locators, password files and executables used by
backend helpers. Use explicit credentials or configuration where helpers
normally search the account's home directory.

Every repository command enters the namespace with synthetic `passwd` and
`group` for UID/GID 0 named `dirt`, neutral `HOME`, and `TZ=UTC`. Non-root
callers map to zero and drop namespace capabilities before running Restic.
Backup and read lock hostnames have independent 128-bit random `dirt-` tokens
per invocation. Restic 0.20.0 considers a lock stale once its timestamp is
more than **30 minutes** old. Running operations refresh locks. A crashed
run's lock becomes eligible for ordinary stale-lock cleanup by age.
Never use `restic unlock --remove-all` for dirt locks.

The cache resolves before the namespace changes `HOME`. The precedence is
`Repository::with_cache_dir`, absolute `RESTIC_CACHE_DIR`, absolute
`$XDG_CACHE_HOME/restic`, then absolute `$HOME/.cache/restic`. With no cache
directory the commands run uncached. Keep the cache and the local index
outside captured trees to avoid capturing backend state in future scans.

A dedicated store is preferred. Call `Repository::init` with the new
installation password file and local key-ID output path. Restic 0.20.0
`init` has no label flags. Dirt initializes with the handle's bootstrap
credentials, creates and verifies a key using `key add --user dirt --host
dirt`, records its ID and removes the specific bootstrap key it observed
from that init. For an existing store, call `enroll` with its authorized
credentials. It adds a key and leaves existing keys in place. Use a handle
configured with the installation credentials for subsequent operations.
Dirt saves only the key ID. `KeyReport` and `key_warnings` surface other
non-neutral keys by ID without failing on their account or host labels.
Key-file labels and creation times are visible to the storage provider.

## Snapshot and tree metadata

The adapter checks raw JSON after each backup and retag and validates native
copies again when reading. Unexpected fields fail closed.

| Field | Value |
| --- | --- |
| `username` | `dirt`. |
| `hostname` | Independent 128-bit random lowercase hexadecimal token prefixed by `dirt-` for each complete and record backup. |
| `paths` | Exactly `["/data","/meta"]`. |
| `time` | The record's UTC capture time at nanosecond precision in Restic 0.20.0. |
| `tags` | `dirt`, `dirt-layout=2`, `dirt-v1`, capture ID, dataset ID and role. |
| `uid`, `gid`, `excludes` | Absent. |
| `tree`, `original` | Native IDs. Retag records the pending snapshot's ID. Listing adds `id` and `short_id`. |
| `parent` | Absent. Logical ancestry is in the capture record. |
| `program_version` | Restic version. |
| `summary.backup_start`, `summary.backup_end` | Actual UTC backup window. Both must fall on or after capture, in order, within seven days. The backup window and duration are a residual accepted in decision 19 and visible to password holders. |
| Other `summary` fields | Unsigned Restic counters for files, directories, blobs, and added and processed bytes. |
| Tree `name`, `type`, `content`, `subtree`, `size` | Allowlisted role-specific names, file or directory types, and native chunk IDs, subtree IDs and file lengths. |
| Tree `mode`, `mtime`, `atime`, `uid`, `gid`, `user`, `group` | File mode 0400, directory mode 0500, Unix epoch, numeric zero, and `dirt` or empty account labels. Native xattrs are absent. |
| Tree `links` | One for regular files. Absent for directories. |
| Tree `ctime`, `inode`, `device_id` | Staging-copy values. Accepted residuals under decision 19. |

## Shared stores and capture-loss detection

`restic snapshots --host <yours>` and `restic forget --host <yours>` hide dirt
snapshots for your regular backups. Under default grouping, ordinary keep
rules retain dirt snapshots because each snapshot has an independent host.
Deletion by snapshot ID, changing grouping with `--group-by ''`, or using
`--unsafe-allow-remove-all` with a filter can still remove dirt snapshots.
The adapter only exposes explicit cleanup of a full unpublished complete
snapshot ID.

Supply a path to the local plaintext published-ID index. Publish and
`list_records` check the whole index for both complete and record snapshots
and return every missing pair by capture ID. The index uses atomic replacement
and a local file lock. `rebuild_published_index` deliberately resets the
baseline to the verified pairs still in the store. Serialize writes from
different installations and foreign tools for a given capture. Coordination
of the local index with a crash between remote publication and local commit
is part of the journal work in #15.

## Verification on Linux

Ordinary tests use synthetic trees and JSON and execute the embedded recovery
script with Python 3. They require no Restic installation or namespaces.

```sh
DIRT_TEST_RESTIC="$(command -v restic)" cargo test --locked -p dirt-restic -- --ignored
```

Use a checksum-verified Restic binary, ext4 scratch, unprivileged user
namespaces, and a secondary group for the ordinary-user fixtures. Privileged
xattr cases require real root in the initial user namespace, CAP_SYS_ADMIN,
CAP_SETFCAP and an active SELinux policy. Supply a valid alternate context
with `DIRT_TEST_SELINUX_LABEL` where the policy permits relabeling.

Restic stores extended attribute payloads in the existing digest-sharded
layout and verifies them without interpreting their keys. Restore checks
critical attribute compatibility before staging.
