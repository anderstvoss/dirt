# dirt-platform

Platform operations live here. Linux uses the reviewed, Linux-only rustix
dependency with `std`, `fs` and `rand`. Other targets expose typed
unsupported-operation errors. The core model and its ID constructors remain
independent of I/O.

The OS random source blocks until the kernel pool is ready. ID factories
accept a swappable source. Capture IDs use random `UUIDv4`
([issue #51, decision 13](https://github.com/anderstvoss/dirt/issues/51#decisions-owner-2026-12-10)). Review the `getrandom` crate and native APIs when
adding macOS and Windows support.

Use `CaptureStart::new` with a `Clock` and a `RandomSource` just before source
acquisition. Build the record from that start value once the full-state digest
is available. `OsClock` uses `SystemTime` and preserves the available Unix
realtime precision, including fractional times before the epoch.

Account lookup is a decision to revisit. Linux reads passwd and group files
once, using `getent` for IDs absent from those files. Each resolver caches
successes, misses and failures. A reviewed NSS crate could replace this
implementation. Names and birth times are observations and can be missing.

Xattrs are opaque bytes, including ACLs and security labels. Unreadable
hashed fields fail acquisition. Filesystems with no xattr support and
credentials that may hide the trusted namespace produce declared limits.
The native copier uses descriptor-relative traversal and requires a private
destination. A filesystem that cannot expose a sparse file's extents
causes an explicit error when reflink is unavailable.

Linux mode updates pin an entry without following the final component and
apply permissions through its procfs descriptor. Mode updates require procfs
and reject symlinks with a typed error.
Trailing separators on no-follow operations still name the final entry.


## Live source handles

The Linux source API opens directories and entry handles through
descriptor-relative no-follow operations. Linux procfs magic links allow
the code to stream a pinned regular inode and read xattrs on a pinned entry
after its directory binding changes. The symlink target comes from
`readlinkat` with the symlink descriptor. The scanner checks the bindings
and rejects detected changes. Required metadata includes the `statx`
mount ID to detect same-device mount boundaries. Inotify on directories and
multiply linked entries supplements ctime for local writes. The readable
descriptor also supplies logical data and hole ranges through rustix
`SEEK_DATA` and `SEEK_HOLE`. Unsupported queries return no map. The same
stamp check covers the range query and the byte stream.

Linux acquisition inspects FIFO and device metadata through pinned `O_PATH`
handles. Materialization creates special entries with `mknodat` and applies
ownership, xattrs, mode and mtime without opening the node for I/O. It returns
the manifest paths of devices whose creation returned `EPERM`.
Durable materialization flushes the staging filesystem through a directory
handle when it creates a FIFO or device.

Linux materialization applies captured or explicitly selected root attributes
after descendant metadata. Its pinned directory handle supports descriptor
metadata checks, root identity validation and xattr reads. The shared
restore layer uses platform range writes to create holes and range queries
to compare the result against the captured map.
