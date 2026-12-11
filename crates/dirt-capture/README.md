# Capture scanner

`dirt-capture` implements the first source provider for [#56](https://github.com/anderstvoss/dirt/issues/56).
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
a whole-tree metadata pass. The root contributes to change detection and
is implicit in the v1 manifest. Raw names and link targets round-trip.
Hardlink groups use the first captured path in raw component order as their
key, so restoring to new inode numbers preserves the full-state digest.

Linux `statx` mount IDs and device numbers are compared with the root before
reading a child's data or entering a directory. A different mount ID
rejects a same-device bind mount. Unavailable mount IDs fail closed. The
configuration accepts validated, literal relative paths as exclusions.
Excluding a directory prunes its subtree before inspection. Captured parent
directory metadata can still reflect changes to excluded names. Special
files or unreadable required fields fail with per-path details. Unsupported
xattrs and potentially hidden `trusted.*` attributes are reported as limits.

Local inotify events supplement stamps because Linux can assign the same
ctime to multiple writes in one filesystem clock tick. Watches are installed
on included directories and multiply linked entries. Event loss makes an
attempt unstable. Inotify can miss writes through existing mappings and
changes made remotely. The checks also have an interval before each watch
is installed. A readable open file can be captured. Unsaved process memory,
an atomic cross-file generation and exact sparse extent layout are outside
the guarantee.

Birth times and user and group names are optional observations. The Linux
provider uses descriptor-based `statx` and resolves only IDs present in the
accepted manifest. Observation failures produce missing rows or unsupported
sections.

## Spool and publication

Choose a private staging parent outside the source. Each attempt owns a
private directory that it removes on failure or when its spool is dropped.
Before reading payloads the scanner compares available space with the sum
of logical sizes once per distinct inode. Identical bytes from different
inodes are discovered during hashing, so this upper bound can reject a
spool whose final deduplicated size would have fit. Sparse allocation,
filesystem overhead and concurrent space use can affect actual space use.
Backend staging and readback have separate space requirements.

Nonempty files are hashed and written in the same bounded-buffer read.
All-zero chunks can become holes in the spool. A payload is stored once
per digest and shared by its hardlink group. Empty files have the empty
SHA-256 digest and need no blob. Keep the spool alive and private while
backends consume it. The Restic adapter expects the spool and the validated
manifest, and verifies the staged blobs before backup and again after
readback.

Use `Scanned::record` to attach the full-state and observations digests to
the original capture start. Call `validate_capture` and
`dirt_store::Store::put_capture` before publishing to Restic when using the
local metadata store. The store holds the canonical metadata objects.
Restic holds and verifies the payloads. Restore into an explicit destination.

The in-memory capture report holds the provider, consistency, overall and
attempt intervals, exclusions, limits, detected changes and failures.
For durable provenance, prefer a separate versioned per-capture object
referenced by digest from the record. This would keep acquisition policy
out of filesystem state and observations, bind the report to its capture,
and let it travel with a replica once the owner approves disclosure of
paths and limits. Putting provenance in observations would mix acquisition
evidence with filesystem observations. Local-only reports would keep more
operational details private but would be lost if the capturing installation
disappears. The v1 grammar is unchanged pending that decision.
