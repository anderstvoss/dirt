# dirt

Dirt (DIrectory Revision Tree) is an experimental local-first Rust project for
capturing, restoring and managing directory revisions independently of storage.
The Linux implementation captures a directory, seals and publishes it to
native Git or Restic, and verifies and restores it through a local coordinator.
It can rebuild the revision graph from records alone. The shared restore
reports repository integrity, byte fidelity, filesystem fidelity and acquisition
coverage separately. Linux captures include root attributes and observable
logical file holes.

Linux ext4 is the current end-to-end test profile. Windows and macOS native
capture and restore are planned. The public API and executable name remain
open. The repository toolchain is pinned to Rust 1.95.0.

See the [architecture](ARCHITECTURE.md),
[encoding specification](docs/spec/ENCODING.md) and
[implementation roadmap](docs/planning/ROADMAP.md).

Dirt is licensed under [AGPL-3.0-only](LICENSE). The infrastructure
derives from Anders Voss's hardened Rust blueprint.
