# Local metadata store

Each capture uses a directory named `captures/<capture-id>`. It contains
`record`, `record.digest`, `filesystem`, and `capture` when referenced.
The parts are UTF-8 bundles by default. Select `PartForm::Piecewise` with
`Store::with_part_form` to write one named file per section in a part
directory. Reads accept either form and preserve unknown ancillary bytes.

`put_capture` validates the record and metadata before storage. The digest
sidecar reserves the capture ID. The store publishes the optional capture
part first, then the filesystem part and the record. Files use no-clobber
hard-link publication. On filesystems where hard links are unavailable the
rename fallback requires a single writer. Piecewise parts are staged
privately and published as nonempty directories. A matching write can retry
after interruption. Conflicts leave the existing objects in place.

`put_record` supports tree-only sync. Listing and catalog rebuild read
published records and their sidecars independently of the metadata parts.
File payloads are managed by the scanner spool and data backend.

FIFO and device entries, root attributes and Linux logical sparse maps are
stored as canonical filesystem metadata. The capture bundle carries any
skipped socket paths and unavailable extent queries in provenance.
See [issue #72](https://github.com/anderstvoss/dirt/issues/72).

## Installed objects

The canonical record, record digest and part bundles belong to the catalog.
The local coordinator places its seal beside them. File data uses the
`payload` directory within the same atomic installation. Only the explicit
coordinator cancellation path retires an installed unpublished set.
