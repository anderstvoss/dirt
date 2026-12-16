# Canonical encoding vectors

All values are synthetic. Digest bytes are placeholders except where the
description states otherwise. Files ending in `.hex` contain the lowercase hex
of the input bytes followed by the fixture file's own LF. Hex is used where
storing the input literally would violate the repository's text-file checks.

## Accepted

| File | Value |
| --- | --- |
| empty.txt | Empty manifest with an implicit root. |
| nested.txt | Component-wise path order places a/b before a-b. |
| escaped.txt | A name ending in space, percent and equals. |
| normalization.txt | Distinct NFD and NFC spellings of é. |
| non-utf8.txt | One invalid byte followed immediately by a valid scalar. |
| controls.txt | Line feed and a C1 control within a name. |
| symlinks.txt | Absolute, dangling and empty targets, with slash and equals raw and reserved bytes escaped. |
| metadata.txt | A hardlink pair with all metadata, including two xattrs in raw order, an empty value, and slash and equals raw only in the value. |
| empty-xattrs.txt | Absent xattrs and a present empty xattr map alongside ownership. |
| worked-full.txt | The full-state example from the specification, including an empty directory. |
| ownership-only.txt | The worked full-state example with only the empty directory's ownership changed. |
| worked-projection.txt | The same manifest without metadata, matching the specification's content-tree projection. |
| record-root.txt | Capture with zero parents. |
| record-linear.txt | Capture whose only parent is its base, with both metadata part references. |
| record-merge.txt | Capture with two parents in descending UUID order. |
| record-without-observations.txt | A record with a filesystem part and no capture part. |
| record-with-observations.txt | The same record with a different filesystem part and a capture part. |
| observations.txt | Numeric ID order, escaped name bytes, a recorded empty name, and component-wise birth path order. |
| observations-availability.txt | Supported users with no recorded names, unsupported groups and unsupported birth times. |
| provenance.txt | Successful retry, escaped exclusions, and the original ordered limit vocabulary. |
| special-files.txt | FIFO and both Linux device types with metadata and boundary device numbers. |
| special-projection.txt | FIFO and device kinds with device identity and all metadata removed. |
| provenance-sockets.txt | Escaped skipped socket paths in raw component order. |
| filesystem-bundle.hex | UTF-8 entries and unknown ancillary evidence with byte-count framing. |

| root-attributes.txt | Root directory metadata and a descendant. |
| root-attributes-projection.txt | Content-tree input for root-attributes.txt. |
| root-empty.txt | An explicit root with no declared attributes. |
| root-empty-projection.txt | Content-tree input for root-empty.txt. |
| attribute-ancillary.txt | An opaque ancillary value with invalid UTF-8, slash, NUL and equals. |
| attribute-ancillary-projection.txt | Content-tree input for attribute-ancillary.txt. |
| attribute-critical.txt | A reserved critical attribute. Restore refuses it with the key named. |
| attribute-critical-projection.txt | Content-tree input for attribute-critical.txt. |
| attribute-unknown-critical.txt | An unknown critical attribute. The codec accepts it and restore refuses it. |
| attribute-unknown-critical-projection.txt | Content-tree input for attribute-unknown-critical.txt. |
| attribute-payload.txt | A root attribute referencing the blob containing the ASCII bytes of attribute. |
| attribute-payload-projection.txt | Content-tree input for attribute-payload.txt. |
| attribute-order.txt | Criticality does not affect key order. |
| attribute-order-projection.txt | Content-tree input for attribute-order.txt. |
| attribute-linux-data.txt | A file with leading, internal and trailing holes and a second all-hole file. |
| attribute-linux-data-projection.txt | Dense files with the same bytes and content-tree digest. |
| observations-root-birth.txt | Root birth time sorting before a descendant. |

Expected structured digests are indexed by filename in [digests/](digests/README.md).
The historical Python checker there predates explicit root rows. To verify
the current vectors independently, add this guard at the start of its
`for entry in entries:` loop, before splitting the fields.

```python
                if entry.startswith(b"/ "):
                    continue
```

Rejected inputs have codec errors and no structured digests.

## Rejected

| File | Object | First error | Line | Violation |
| --- | --- | --- | --- | --- |
| invalid/attribute-unsorted.txt | manifest | AttributeOrder | 2 | Key order ignores the critical marker. |
| invalid/attribute-duplicate.txt | manifest | AttributeOrder | 2 | A key occurs twice. |
| invalid/attribute-class.txt | manifest | InvalidAttribute | 2 | Critical reserved key lacks its marker. |
| invalid/attribute-linux-data-reserved.txt | manifest | InvalidAttribute | 2 | Dense allocation is canonically represented by omitting the key. |
| invalid/attribute-linux-data-adjacent.txt | manifest | InvalidAttribute | 2 | Adjacent ranges must be coalesced. |
| invalid/attribute-linux-data-overlap.txt | manifest | InvalidAttribute | 2 | Ranges overlap. |
| invalid/attribute-linux-data-unsorted.txt | manifest | InvalidAttribute | 2 | Offsets decrease. |
| invalid/attribute-linux-data-leading-zero.txt | manifest | InvalidAttribute | 2 | Offset has a leading zero. |
| invalid/attribute-linux-data-zero-length.txt | manifest | InvalidAttribute | 2 | Length is zero. |
| invalid/attribute-linux-data-past-eof.txt | manifest | InvalidAttribute | 2 | End exceeds the file size. |
| invalid/attribute-linux-data-overflow.txt | manifest | InvalidAttribute | 2 | End overflows unsigned 64-bit arithmetic. |
| invalid/root-hardlink.txt | manifest | HardlinkOnNonRegularFile | 2 | The root cannot be a hardlink. |
| invalid/root-late.txt | manifest | EntryOrder | 3 | The root row occurs after another entry. |
| invalid/observations-root-late.txt | observations | EntryOrder | 6 | The root birth time must occur first. |
| invalid/observations-root-duplicate.txt | observations | EntryOrder | 6 | The root birth time occurs twice. |
| invalid/wrong-type.txt | manifest | Header | 1 | Unknown object type. |
| invalid/wrong-version.txt | manifest | Header | 1 | Unknown object version. |
| invalid/bom.txt | manifest | LineFormat | 1 | Initial BOM. |
| invalid/invalid-utf8.hex | manifest | Utf8 | 2 | Unescaped invalid UTF-8 at the text boundary. |
| invalid/crlf.hex | manifest | LineFormat | 2 | CRLF line ending. |
| invalid/tab.txt | manifest | LineFormat | 2 | Tab separator. |
| invalid/trailing-space.hex | manifest | LineFormat | 2 | Trailing space. |
| invalid/leading-space.txt | manifest | LineFormat | 2 | Leading space. |
| invalid/extra-space.txt | manifest | LineFormat | 2 | Two token separators. |
| invalid/blank.txt | manifest | LineFormat | 2 | Blank entry line. |
| invalid/extra-newline.hex | manifest | LineFormat | 2 | Second trailing LF. |
| invalid/missing-newline.hex | manifest | LineFormat | 2 | Missing final LF. |
| invalid/lowercase-escape.txt | manifest | Escape | 2 | Lowercase escape. |
| invalid/unnecessary-escape.txt | manifest | Escape | 2 | Escape of an allowed ASCII byte. |
| invalid/escaped-scalar.txt | manifest | Escape | 2 | Escape of two bytes forming an allowed UTF-8 scalar. |
| invalid/short-escape.txt | manifest | Escape | 2 | Incomplete escape. |
| invalid/raw-delimiter.txt | manifest | Escape | 2 | Raw equals in a name. |
| invalid/leading-zero.txt | manifest | Number | 2 | Leading zero in decimal size. |
| invalid/owner-leading-zero.txt | manifest | Number | 2 | Leading zero in UID. |
| invalid/owner-missing-gid.txt | manifest | Number | 2 | Missing GID after the separator. |
| invalid/owner-negative.txt | manifest | Number | 2 | Negative UID. |
| invalid/owner-overflow.txt | manifest | Number | 2 | GID above the unsigned 32-bit range. |
| invalid/owner-after-mtime.txt | manifest | Field | 2 | Ownership after modification time. |
| invalid/prefixed-octal.txt | manifest | Number | 2 | Leading zero in mode. |
| invalid/negative-zero.txt | manifest | Number | 2 | Negative zero in timestamp. |
| invalid/short-nanos.txt | manifest | Number | 2 | Nanosecond offset with fewer than nine digits. |
| invalid/long-nanos.txt | manifest | Number | 2 | Nanosecond offset with more than nine digits. |
| invalid/unknown-algorithm.txt | manifest | UnknownAlgorithm | 2 | Unregistered algorithm tag. |
| invalid/uppercase-digest.txt | manifest | Digest | 2 | Uppercase digest hex. |
| invalid/short-digest.txt | manifest | Digest | 2 | Digest hex has the wrong length. |
| invalid/entry-order.txt | manifest | EntryOrder | 4 | Ordering by a slash-joined path. |
| invalid/duplicate-entry.txt | manifest | EntryOrder | 3 | Duplicate path. |
| invalid/bad-component.txt | manifest | Path | 2 | Escaped slash inside a path component. |
| invalid/missing-parent.txt | manifest | MissingParent | 2 | Parent directory absent. |
| invalid/non-directory-parent.txt | manifest | ParentNotDirectory | 3 | Parent exists and is a symlink. |
| invalid/unsupported-kind.txt | manifest | EntryKind | 2 | Unsupported file kind. |
| invalid/unknown-field.txt | manifest | Field | 2 | Unknown metadata field. |
| invalid/metadata-order.txt | manifest | Field | 2 | Metadata out of order. |
| invalid/duplicate-field.txt | manifest | Field | 2 | Repeated metadata field. |
| invalid/missing-xattr-marker.txt | manifest | Field | 2 | Xattr without its marker. |
| invalid/xattr-order.txt | manifest | XattrOrder | 2 | Xattrs sorted by encoded bytes. |
| invalid/duplicate-xattr.txt | manifest | XattrOrder | 2 | Repeated xattr name. |
| invalid/hardlink-directory.txt | manifest | HardlinkOnNonRegularFile | 2 | Hardlink key on a directory whose name matches the header prefix. |
| invalid/hardlink-conflict.txt | manifest | InconsistentHardlinkGroup | 3 | Hardlink members disagree on size. |
| invalid/repeated-parent.txt | record | RepeatedParent | 5 | Nonadjacent repeated parent. |
| invalid/uppercase-uuid.txt | record | Uuid | 2 | Uppercase UUID hex. |
| invalid/record-order.txt | record | Field | 2 | Record fields out of order. |
| invalid/record-extra.txt | record | Field | 8 | Unexpected content following the state digest. |
| invalid/record-missing.txt | record | Field | 7 | Missing state digest line. |
| invalid/record-captured-missing.txt | record | Field | 4 | Missing capture time. |
| invalid/record-captured-order.txt | record | Field | 4 | Capture time after parents. |
| invalid/record-captured-duplicate.txt | record | Field | 5 | Repeated capture time. |
| invalid/record-capture-order.txt | record | Field | 8 | Capture reference after state. |
| invalid/record-capture-duplicate.txt | record | Field | 8 | Repeated capture reference. |
| invalid/record-capture-digest.txt | record | Digest | 7 | Short capture part digest. |
| invalid/observations-status.txt | observations | Field | 2 | Unknown availability status. |
| invalid/observations-missing-section.txt | observations | Field | 4 | Missing birth-times header. |
| invalid/observations-row-unsupported.txt | observations | Field | 3 | Name recorded in an unsupported section. |
| invalid/observations-user-order.txt | observations | ObservationIdOrder | 4 | IDs sorted as text. |
| invalid/observations-group-duplicate.txt | observations | ObservationIdOrder | 5 | Repeated group ID. |
| invalid/observations-id.txt | observations | Number | 3 | Leading zero in an ID. |
| invalid/observations-name-escape.txt | observations | Escape | 3 | Raw slash in an observed name. |
| invalid/observations-birth-order.txt | observations | EntryOrder | 6 | Paths sorted as slash-joined text. |
| invalid/observations-birth-path.txt | observations | Path | 5 | Dot-dot birth path component. |
| invalid/observations-birth-time.txt | observations | Number | 5 | Negative zero in birth time. |
| invalid/observations-ctime.txt | observations | Field | 5 | ctime row outside the grammar. |
| invalid/escaped-target-slash.txt | manifest | Escape | 2 | Unnecessary slash escape in a symlink target. |
| invalid/escaped-xattr-equals.txt | manifest | Escape | 2 | Unnecessary equals escape in an xattr value. |
| invalid/record-filesystem-missing.txt | record | Field | 6 | Required filesystem digest is missing. |
| invalid/provenance-provider.txt | provenance | Field | 2 | Unregistered acquisition provider. |
| invalid/provenance-attempts.txt | provenance | Number | 4 | Zero successful-attempt count. |
| invalid/provenance-absolute-path.txt | provenance | Path | 7 | Absolute exclusion path. |
| invalid/provenance-limit-order.txt | provenance | Field | 11 | Duplicate notification reason. |
| invalid/provenance-unknown-limit.txt | provenance | Field | 9 | Unrecognized limit. |
| invalid/device-leading-zero.txt | manifest | Number | 2 | Leading zero in a device major. |
| invalid/device-missing-minor.txt | manifest | Number | 2 | Missing device minor. |
| invalid/device-negative.txt | manifest | Number | 2 | Negative device minor. |
| invalid/device-extra-separator.txt | manifest | Number | 2 | Extra device separator. |
| invalid/device-major-range.txt | manifest | InvalidDeviceNumber | 2 | Major exceeds the Linux range. |
| invalid/device-minor-range.txt | manifest | InvalidDeviceNumber | 2 | Minor exceeds the Linux range. |
| invalid/device-hardlink.txt | manifest | HardlinkOnNonRegularFile | 2 | Hardlink key on a device. |
| invalid/fifo-hardlink.txt | manifest | HardlinkOnNonRegularFile | 2 | Hardlink key on a FIFO. |
| invalid/provenance-socket-order.txt | provenance | Field | 8 | Skipped socket paths outside component order. |
| invalid/provenance-socket-duplicate.txt | provenance | Field | 8 | Duplicate skipped socket path. |

The new manifest digest files record the full-state digest of the named
fixture and the content-tree digest of its paired projection. Compatibility
is evaluated at restore. Critical tokens remain valid canonical inputs.
A root birth row also requires a matching root entry during capture validation.
