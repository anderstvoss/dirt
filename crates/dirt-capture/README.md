# Capture scanner

`dirt-capture` implements the first source provider for [#56](https://github.com/anderstvoss/dirt/issues/56).
It acquires the source tree and writes the accepted payload spool. It hands
that spool and the capture's metadata to [dirt-backend](../dirt-backend/README.md)
for shared object access and restore assembly.
`Provider`, `AcquiredView` and `SourceEntry` are candidate contracts under
[#15](https://github.com/anderstvoss/dirt/issues/15). Providers acquire their
own views and keep them alive while the scanner builds the manifest and
streams payloads. The Linux implementation uses the safe handle operations
in `dirt-platform`. Snapshot and application-quiescence providers are future
work.

## Linux live reads

`scan` samples a random v4 ID and full-precision UTC acquisition time before
opening the source. Every retry acquires a fresh tree and re-spools under
that same ID and time. The default allows two retries after the initial
attempt. The report labels this consistency **live, mutation-detected,
not atomic**.

The scanner pins entries with descriptor-relative, no-follow opens. A
metadata inventory supplies a space estimate and the expected bindings.
For regular files it compares device, inode, mount, size, mtime, ctime, mode
and owner before opening, around streaming on the readable descriptor, and
against the parent entry. It rechecks directory membership and then makes
a whole-tree metadata pass. The pinned root also supplies an explicit
manifest row by default. Raw names and link targets round-trip.
Hardlink groups use the first captured path in raw component order as their
key, so restoring to new inode numbers preserves the full-state digest.

Linux `statx` mount IDs and device numbers are compared with the root before
reading a child's data or entering a directory. A different mount ID
rejects a same-device bind mount. Unavailable mount IDs fail closed. The
configuration accepts validated, literal relative paths as exclusions.
Excluding a directory prunes its subtree before inspection. Captured parent
directory metadata can still reflect changes to excluded names. The scanner
records FIFO and device metadata through pinned handles and rejects those
kinds when their link count exceeds one. It inventories Unix socket bindings
for change detection and records each skipped path in capture provenance.
Unknown entry kinds and unreadable required fields fail with per-path details.
Unsupported descendant xattrs and potentially hidden `trusted.*` attributes
are reported as limits. Socket restore remains open on
[#72](https://github.com/anderstvoss/dirt/issues/72).

Local inotify events supplement stamps because Linux can assign the same
ctime to multiple writes in one filesystem clock tick. Watches are installed
on included directories and multiply linked entries. If the kernel returns
`ENOSPC`, `EMFILE` or `ENOMEM` while initializing or registering watches,
the provider records the typed limit, releases the watches and continues
with metadata checks. Event queue overflow makes an attempt unstable.
Inotify can miss writes through existing mappings and changes made remotely. The checks also have an interval before each watch
is installed. A readable open file can be captured. Unsaved process memory
and atomic cross-file generations are outside the guarantee.

The Linux provider queries `SEEK_DATA` and `SEEK_HOLE` on the readable
descriptor before streaming. The same stamp and mutation checks cover the
map and bytes. Hardlink members share the observed map. The scanner emits
`linux.data` only for a nonempty file with observed holes. If the filesystem
rejects the query as unsupported, the scanner omits the map and declares
`limit sparse-extent-layout`.

Birth times and user and group names are optional observations. The Linux
provider uses descriptor-based `statx` and resolves only IDs present in the
accepted manifest. Observation failures produce missing rows or unsupported
sections.

## Spool and publication

Choose a private staging parent outside the source. Each attempt owns a
private directory that it removes on failure or when its spool is dropped.
The scanner reports a logical size estimate once per inode. Before
spooling a new file, it checks that its logical size plus 64 KiB fit on the
staging filesystem. If space is low and a blob of that size was already
spooled, the scanner hashes the source without writing it. A matching
digest reuses the blob. A new digest requires additional space. Sparse
allocation, filesystem overhead and concurrent writes affect actual usage.
Backend staging and readback have separate space requirements.

Nonempty files are hashed and written in the same bounded-buffer read.
All-zero chunks can become holes in the spool. A payload is stored once
per digest and shared by its hardlink group. Empty files have the empty
SHA-256 digest and need no blob. Keep the spool alive and private while
backends consume it. Both adapters verify the staged blobs and native
readback against the logical objects.

`Scanned::metadata` returns the record and both metadata parts for local
storage or native publication. The record keeps the capture reservation time
and full-state digest. The `filesystem` part contains the manifest and
observations. The `capture` part stores provenance with the successful
attempt's start and end, the number of attempts for that acquisition, declared exclusions and the
successful attempt's limits. Paths in provenance are capture-relative.

The in-memory report includes overall and per-attempt intervals, detected
changes, staging estimates and failures. The coordinator installs the accepted metadata, seal and payloads before publication.

The Linux scanner reads root metadata from the pinned source inode and records
the optional root birth time as an observation at `/`. The root row includes
mode, numeric ownership, mtime, xattrs and ACLs.
