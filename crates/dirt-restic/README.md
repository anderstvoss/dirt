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
check applies to the complete and record backups. Restic also has
separate native snapshot metadata, including its own account field.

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
A caller may choose `allow_visible_staging_path(true)` to back up directly
if namespace setup is unavailable. This exposes the absolute scratch
path to readers of the repository. Shadowing and backup or verification
failures still return errors. Restore, listing and other reads use Restic
directly and require no namespace tools.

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
