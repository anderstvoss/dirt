# dirt

Dirt (DIrectory Revision Tree) is an experimental local-first Rust project for
capturing, restoring and managing directory revisions independently of storage.
The initial lab evaluates native Git and Restic over synthetic data.

The Rust workspace is a scaffold. The public API, executable name and filesystem
fidelity contract are open. Desktop targets are Linux and Windows on x86-64 and
ARM64, plus macOS on ARM64. No minimum Rust version has been established.

Dirt is licensed under [AGPL-3.0-only](LICENSE). The infrastructure
derives from Anders Voss's hardened Rust blueprint.
