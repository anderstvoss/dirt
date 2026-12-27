# Capture model and encoding

`dirt-core` defines the three-part capture model and its backend-independent
canonical encoding. File data is addressed by content hash within a capture.
The `filesystem` part holds `entries` and optional `observations`. The
separate capture record links the parts and provides the full-state digest
for restore verification. The optional `capture` part holds `provenance`.

`Part` retains exact section bytes, including unknown ancillary sections.
`StoredPart` represents either one framed UTF-8 bundle or one object per
section. Both reconstruct the same logical part and digest. Unknown
critical sections fail during decode. `validate_capture` checks the
record's references and the known sections' consistency.

See the [encoding specification](../../docs/spec/ENCODING.md) and
[golden vectors](../../docs/spec/vectors/README.md).

The Linux manifest represents FIFOs and block and character devices without
file payloads. The content-tree projection keeps their kind and each device's
major and minor. Capture provenance lists skipped Unix socket paths.
See [issue #72](https://github.com/anderstvoss/dirt/issues/72).

The v1 manifest supports an optional root row and ordered typed attributes.
Both contribute to full-state identity. Content-tree identity projects them
out. Ancillary `linux.data` stores logical data ranges for nonempty Linux
regular files with observed holes. The empty value represents an all-hole
file. The encoding specification also defines reserved native keys and
class markers.
