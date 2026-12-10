# Restic adapter

The Linux adapter requires Restic 0.20.0 or later, GNU coreutils, and
util-linux `unshare`, `mount` and `setpriv` for private backups. Pass a
repository location, a user-supplied password file or command, and a
private scratch parent on a compatible filesystem. Password commands
and path-based backend locators should use absolute paths. Each public
operation probes and reports the Restic version.

## Private backup paths

The adapter bind-mounts the staging directory at the existing, empty
`/srv` directory in a private mount namespace. This fixed location is
independent of the account and scratch location. It needs no directory
creation in the host's root filesystem, and the mount disappears with
the namespace. Restic backs up `.` from there, so `paths` contains exactly
`["/srv"]` and the snapshot trees still have `/data` and `/meta` roots.
Native recovery uses `restic restore <id> --include /data`. The input-path
check applies to the complete and record backups.

The private namespace also bind-mounts synthetic `passwd` and `group`
files over their standard Linux locations. Restic 0.20.0 uses Go's
`os/user.Current`; setting environment variables alone left the native
account name in the snapshot on the tested build. The synthetic entries
resolve the existing numeric UID and primary GID to `dirt`. The process
uses `USER=dirt`, `LOGNAME=dirt`, and a neutral `HOME`. Use explicit
credentials or configuration for backend helpers that ordinarily
search the user's home directory.

The repository handle resolves the cache directory before the namespace
changes `HOME`. `Repository::with_cache_dir` takes precedence, followed by
absolute `RESTIC_CACHE_DIR`, `$XDG_CACHE_HOME/restic`, and
`$HOME/.cache/restic`. Empty and relative environment values are skipped.
Restic receives the same absolute `RESTIC_CACHE_DIR` for private backups
and repository reads, so the cache persists across backups. Cache paths
must be outside the source tree and accessible after the private mounts.
The cache is local and its path is excluded from snapshot metadata.

If no directory resolves, each backup uses its own cache in scratch and
read operations run without a cache. Those operations may reread repository
metadata and the cost grows with repository size.

Before publication, both backups must report the expected input path,
the original numeric UID/GID, the hostname `dirt`, no exclude patterns,
and UTC timestamps. Private backups must also report username `dirt`.

Non-root backups use `--user --map-current-user --keep-caps --mount`,
and drop the namespace capabilities before starting Restic. The adapter
rejects source entries with a different UID or primary GID before backup.
Root backups use a mount namespace and the original UID/GID mappings.
After backup, the adapter compares the stored UID and GID of every
manifest entry with the manifest or, for an unspecified owner, with the
staged entry.

Repository and credential paths, the scratch directory, and the binary and
working directory must remain accessible outside the mount point. The
adapter checks direct paths and aliases. It requires an empty `/srv` to
avoid shadowing indirect dependencies of opaque commands and backends.

A missing or unavailable namespace returns `Error::NamespaceUnavailable`.
A caller may choose `allow_visible_backup_identity(true)` to back up
directly if namespace setup is unavailable. This exposes the absolute
scratch path and native account name to readers of the repository.
Shadowing and backup or verification failures still return errors.
Restore, listing and other reads use Restic directly and require no
namespace tools.

### Snapshot metadata inventory

Inventory from a synthetic complete snapshot and its promoted record
using Restic 0.20.0. `restic snapshots --json` includes every field shown
here when present. `restic cat snapshot <id>` omits the list-only `id`
and `short_id`, which are derived from the snapshot object ID.

| Field | Placeholder or default | Meaning and privacy treatment |
| --- | --- | --- |
| `username` | `<account>` → `dirt` | Native account name is replaced for private backups. |
| `hostname` | `<host>` → `dirt` | Fixed label supplied to Restic. |
| `paths` | `["<staging-path>"]` → `["/srv"]` | Private backups use a fixed input path. The tree retains native `/data` and `/meta`. |
| `uid`, `gid` | `<uid>`, `<gid>` | Real numeric identity. Restic omits zero values. |
| `time`, `summary.backup_start`, `summary.backup_end` | `<UTC timestamp>` | Backup timing is retained. The local timezone offset is removed. |
| `excludes` | `<absent>` | Patterns could disclose names or paths. The adapter supplies none and rejects a nonempty list. |
| `program_version` | `<Restic version>` | Backend version retained for interpretation. |
| `id`, `short_id`, `tree` | `<snapshot ID>`, `<short ID>`, `<tree ID>` | Native object identifiers. |
| `original` | `<previous snapshot ID>` | Present on the promoted record in the observed output. |
| `parent` | `<absent>` | Full-read backups use no parent. |
| `tags` | `<capture tags>` | Capture and dataset UUIDs, format, and publication role. |
| Other `summary` fields | `<counts and byte totals>` | `files_new`, `files_changed`, `files_unmodified`, `dirs_new`, `dirs_changed`, `dirs_unmodified`, `data_blobs`, `tree_blobs`, `data_added`, `data_added_packed`, `total_files_processed`, `total_bytes_processed`. |


## Verification and publication

Supply a quiescent source and a validated manifest from the same view.
The Linux acquisition provider uses descriptor-relative traversal. It tries
reflink first, falls back to copying sparse data extents, and preserves raw
names, links and filesystem metadata where permitted. The adapter verifies
the staged copy against the manifest before backup. Acquisition requires a
quiescent source tree.
Restic backups use `--force` in place of a parent.

The record carries the source acquisition start time. Restic's native time
fields still reflect the timing of its own backup operations.

The complete snapshot is written first. A second backup contains only
the record and digest. It has a pending role until a successful backup
and record readback, then an explicit retag publishes it. A Restic
failure with a snapshot ID returns that ID. Listing uses only published
records and their digest sidecars. Rebuild needs neither manifest nor
file payload. Native IDs are locators and can change on retag or copy.

Restore uses private staging next to the destination. Restic runs with
`--exclude-xattr '**'` and restores the payload and other filesystem
metadata. The adapter validates the manifest against the digest referenced
by the record and reconciles those xattrs as raw bytes outside the private
backup namespace, after applying numeric ownership. It sets mtime after
xattrs and verifies the result. The native snapshot retains Restic's
best-effort xattr copy for manual recovery.

A report with no differences or unverified fields means the restored fields
matched the manifest. The adapter can install a tree with individually
reported ownership or xattr application differences. Callers must surface
these differences and any declared visibility limits. A content difference,
unexplained xattr mismatch, other metadata difference, or unreadable required
field prevents installation. Publication always requires exact readback.

Entries with an omitted manifest xattr field make no xattr fidelity claim.
Birth times and owner names are observations. The manifest does not describe
physical allocation or inode flags. Acquisition preserves sparse extents,
and Restic restore requests sparse output.

Serialize mutation for a given capture across callers and foreign tools.
The transaction journal and cross-process locks are tracked in #15. An
interrupted pending record is ignored by listing. The explicit
`forget_unpublished` operation accepts only a full complete snapshot ID
with no publication marker. Prune and maintenance cleanup of pending
records are separate operator decisions. Repository-wide Restic
retention can protect these snapshots with `--keep-tag dirt-v1`.

## Tests with Restic

```sh
DIRT_TEST_RESTIC="$(command -v restic)" cargo test --locked -p dirt-restic --test restic -- --ignored
```

Tests create synthetic repositories beneath `TMPDIR`. Run them as a
regular user with unprivileged user namespaces enabled, an empty `/srv`,
and membership in a secondary group for the foreign-group fixture. The
normal Rust test jobs run unit tests without invoking Restic or mounting.
The opt-in CI suite would also need a checksum-verified Linux Restic
binary and a suitable Linux runner.


Privileged xattr tests use a separate invocation, as real root in the initial
user namespace. Give the runner an ext4 scratch filesystem, the verified
Restic binary, an empty `/srv` mount point for the private mount namespace,
`CAP_SYS_ADMIN` and `CAP_SETFCAP`, and an active SELinux policy. The policy
must allow reading, setting and restoring an alternate valid context
supplied by `DIRT_TEST_SELINUX_LABEL`. Run only the privileged tests in that
invocation.

```sh
DIRT_TEST_RESTIC="$(command -v restic)" cargo test --locked -p dirt-restic --test restic root_ -- --ignored --nocapture
```
