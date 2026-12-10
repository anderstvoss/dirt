# dirt-platform

Platform operations live here. Linux uses the reviewed, Linux-only rustix
dependency with `std`, `fs` and `rand`. Other targets expose typed
unsupported-operation errors. The core model and its ID constructors remain
independent of I/O.

The OS random source blocks until the kernel pool is ready. ID factories
accept a swappable source. Review the `getrandom` crate and native APIs when
adding macOS and Windows support.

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
