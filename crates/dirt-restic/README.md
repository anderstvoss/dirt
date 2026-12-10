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
The acquisition trait separates materialization from Restic. The Linux
provider runs `cp --archive --reflink=auto` for copy-on-write when supported
and falls back to copying. It preserves raw names, links and filesystem
metadata where allowed. The verifier checks both the source and the
staged copy, then checks a fresh restored tree and the metadata objects.
This is a verified copy, with no live filesystem snapshot guarantee.
Restic backups use `--force` in place of a parent.

The complete snapshot is written first. A second backup contains only
the record and digest. It has a pending role until a successful backup
and record readback, then an explicit retag publishes it. A Restic
failure with a snapshot ID returns that ID. Listing uses only published
records and their digest sidecars. Rebuild needs neither manifest nor
file payload. Native IDs are locators and can change on retag or copy.

Restore uses private staging next to the destination. An empty report
means the tree was restored and verified exactly. If ownership alone
differs, the adapter installs the staged tree and returns each affected
path with its expected and observed numeric IDs. Callers must surface
those differences to the user. Other differences or unverified required
metadata leave the destination untouched and return a typed error with
the report. Publication still requires an exact readback.

The Linux `Xattrs` trait implementation reports xattrs as unavailable.
A manifest that specifies xattrs blocks exact verification until the
platform reader is provided. Entries without a manifest xattr field
make no xattr fidelity claim. Birth times remain observations. Sparse
allocation, inode flags and cross-filesystem fidelity have no adapter
guarantee.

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
