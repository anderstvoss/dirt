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
