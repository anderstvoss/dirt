# Canonical plaintext encoding, version 1

Each object is valid UTF-8, with no initial BOM. Every line ends in LF (byte 0A),
including the last. Blank lines, extra final newlines, tabs, CR and trailing
spaces are forbidden. Tokens are separated by exactly one ASCII space, as shown
below. There is no other whitespace between tokens. A reader must accept only
bytes the encoder would produce for the decoded value. Unknown object types, versions and
fields are errors outside the extension points described below. Once a version is frozen, a new field
requires a new version.

## Byte strings

Scan each byte string from left to right. If the next bytes form one valid
UTF-8 scalar, copy those bytes unless the scalar must be escaped. Every field
escapes U+0000–U+001F, U+007F–U+009F, ASCII space and `%`. The additional
escapes depend on the field.

| Field | Also escape | Leave raw |
| --- | --- | --- |
| Path component | `/` and `=` | |
| Observed user or group name | `/` and `=` | |
| Hardlink key | `/` and `=` | |
| Xattr name | `/` and `=` | |
| Symlink target | | `/` and `=` |
| Xattr value | | `/` and `=` |

The entire token suffix after `target=` is the symlink target. In an xattr
token, the first `=` after `x=` separates the name from the value. Neither
value uses a literal slash or any subsequent equals sign as a separator.

For a scalar that must be escaped, emit each byte as `%XX` with uppercase
hex. If no valid scalar starts at the current byte, escape that byte and
advance one byte. This preserves malformed UTF-8 and any subsequent valid
scalars. A reader rejects escapes for bytes the field would emit raw, such
as `%2F` in a symlink target or `%3D` in an xattr value. No Unicode
normalization applies. An empty byte string has an empty encoding where the
field permits it.

## Scalars

- File size is unsigned decimal (u64). Seconds are signed decimal (i64).
  The numeric user ID (UID) and group ID (GID) are unsigned decimal (u32).
  Digits are ASCII. Use no leading zeros, plus sign or negative zero.
- Mode is an unsigned u32 in octal, without a prefix or leading zeros,
  except for `0` itself.
- Capture, modification and birth times use `seconds.nanoseconds` with
  exactly nine ASCII digits for the nonnegative nanosecond offset. Seconds
  count whole Unix seconds in UTC, rounded down. For example,
  `-1.500000000` is half a second before the epoch. No timezone or offset
  is written.
- UUIDs are 32 lowercase hex digits with hyphens in the 8-4-4-4-12 layout.
  Newly generated capture IDs are random UUIDv4 under
  [issue #51, decision 13](https://github.com/anderstvoss/dirt/issues/51#decisions-owner-2026-12-10).
  The record grammar accepts existing UUID versions in the same text form.
  The codec preserves all 128 bits.
- Digests use `algorithm:hex`. The recognized v1 tag is `sha256`, followed by
  exactly 64 lowercase hex digits. Unknown tags are errors. The digest schema
  version is implicitly 1 in v1 objects. A digest with another schema
  version is outside the v1 encoding.

## Manifest

Start with `dirt-manifest 1`. An optional first entry `/ d` describes the
root directory. It permits directory metadata and forbids a hardlink key.
Without that row, the root is implicit and its metadata is unverified.
Each other entry starts with its relative path.
Escape each path component and join with literal `/`. Components must be
nonempty and may contain neither NUL nor slash. The components `.` and `..`
are invalid. Compare paths lexicographically as sequences of raw byte
components. Within a component compare unsigned bytes lexicographically.
A proper prefix sorts first. Thus `a` precedes `a/b`, which precedes `a-b`.
Paths must be strictly increasing and each non-root parent must be present
as a directory.

After the path, write one of these kind forms.

- `d` for a directory.
- `f SIZE DIGEST` for a regular file with its byte size and content digest.
- `l target=TARGET` for a symlink. Encode the entire target as a byte string,
  using the escape table. Preserve absolute, dangling and empty targets.

- `p` for a FIFO.
- `c MAJOR:MINOR` for a Linux character device.
- `b MAJOR:MINOR` for a Linux block device.

Device numbers are unsigned decimal. Write the major first (0–4095) and the
minor second (0–1048575), separated by a literal colon. Use no sign or leading
zeros. FIFOs and devices have no file payload. These kinds were added before
the v1 freeze.

After the kind, write the following optional metadata fields in order. Omit
absent fields.

1. `mode=MODE`
2. `owner=UID:GID`, the POSIX-profile form, with both numeric IDs required
   when present. Other profiles will get their own form in the versioned
   grammar, such as a Windows SID form.
3. `mtime=TIME`
4. `xattrs` followed immediately by zero or more `x=NAME=VALUE` tokens sorted
   strictly by raw name bytes. The marker alone denotes a present, empty map.
   Both name and value are byte strings. Duplicate names are invalid.
5. `hardlink=KEY`, a byte string scoped to this manifest. Only regular files
   may carry it. Members with the same key must agree on size, digest, and
   any mode, ownership, mtime or xattrs observed on more than one member.

After the legacy fields, write any extended attributes as
`[!]NAMESPACE.NAME[=VALUE | @SIZE,DIGEST]`. Each key component matches
`[a-z][a-z0-9-]{0,63}`. Sort by raw key bytes excluding the optional
leading `!`, and reject duplicate keys. `!` marks a critical attribute.
An unmarked attribute is ancillary. Inline values use the xattr-value
escape rules, including raw slash and equals. The payload form uses the
canonical file size and digest scalars. A hardlink group must agree on
each attribute observed on more than one member, including its class.

The registry assigns profiles, classes and value types. Registered class
mismatches are codec errors. The Linux data map below is ancillary and
inline. The reserved Windows keys are `win.attrs`, `!win.sd`, `!win.reparse` and the
`!win.stream-NAME` family. The reserved macOS keys are `mac.finder`,
`mac.flags` and `!mac.rsrc`. Stream and resource fork values are planned
payload references. Reserved fields have no platform reader yet.

Unknown attributes and reserved values round trip as canonical opaque data.
Restore refuses an unsupported critical attribute before staging the tree.
It reports unknown ancillary attributes as unverified, with the entry and
key. An unsupported known ancillary value degrades filesystem fidelity.
Referenced payloads must pass the same size and digest checks as file
content regardless of key and class.

### Linux logical data ranges

On a nonempty regular file with observed holes, use `linux.data=OFF+LEN[,OFF+LEN...]`
to list the logical data ranges. `OFF` and `LEN` are unsigned decimal
64-bit integers with no leading zeros. Lengths must be positive. Offsets
must increase, ranges must stay within the file size, and adjacent and
overlapping ranges must be coalesced. All unlisted bytes are holes. The
empty value `linux.data=` means the whole nonempty file was observed as
a hole.

Omit the token for a zero-length file or a single data range covering the
whole file. Such a token would be noncanonical. Every member of a
hardlink group must carry the same map or omit it together. An unsupported
extent query omits the token and records `limit sparse-extent-layout` in
provenance. Omission leaves allocation outside the manifest's verified
scope. The field contains logical byte offsets only. It participates in
full-state identity and is dropped from the content-tree projection.

The Linux scanner rejects FIFOs and devices with a link count greater than
one, including aliases outside the capture root. The manifest can express
hardlink identity only for regular files.

The following example has two entries and a space in the symlink name.

```text
dirt-manifest 1
a d mode=755 owner=1000:1000
a/link%20name l target=missing/file=sample
```

## Capture record

Start with `dirt-record 1` and write the following lines in order.

```text
dirt-record 1
id UUID
dataset UUID
captured TIMESTAMP
parents [UUID ...]
filesystem PART-DIGEST
capture PART-DIGEST
state FULL-STATE-DIGEST
```

Omit the `capture` line when there is no capture metadata part. Zero parents
uses the line `parents` alone. Parent order is significant, the first parent
is the capture's base, and repeated IDs are invalid. The catalog checks
relationships once the referenced records are available. The state field is
the verification digest of `entries`.

The `captured` field records the capture reservation time at the full precision
available from the clock. It is sampled when the capture ID is reserved and
stays fixed across acquisition retries. The accepted acquisition interval
appears in the capture provenance. The field is required in the unfrozen v1
grammar.

```text
dirt-record 1
id 00000000-0000-4000-8000-000000000001
dataset 00000000-0000-4000-8000-000000000001
captured -1.123456789
parents
filesystem sha256:0000000000000000000000000000000000000000000000000000000000000000
state sha256:0000000000000000000000000000000000000000000000000000000000000000
```

## Capture observations

Start with `dirt-observations 1`. Write all three section headers in the order
below. In each header, `STATUS` is exactly `supported` or `unsupported`.
Rows follow their section header.

| Section header | Row form | Order |
| --- | --- | --- |
| `users STATUS` | `user UID name=NAME` | Numeric UID |
| `groups STATUS` | `group GID name=NAME` | Numeric GID |
| `birth-times STATUS` | `birth PATH SECONDS.NANOS` | Manifest path order |

An unsupported section has no rows. A supported section can have zero or
more rows, and a missing key means its value was not recorded. Every key
must be strictly increasing within its table, so duplicate IDs or paths
are invalid. Mandatory section headers express source availability once
per table, without a marker on every unrecorded entry.

UID and GID use the same unsigned decimal form as ownership. Encode each
name as a byte string using the path-component escape set. The `name=`
prefix allows a recorded empty byte string. Birth rows use the manifest's
canonical relative path and the mtime timestamp syntax. The birth-time
table also accepts `birth / TIME`, first when present. Capture validation
requires a manifest root row for this observation. Paths identify
observed entries in the capture's manifest. The observations codec checks
path syntax and order independently of the manifest.

```text
dirt-observations 1
users supported
user 1000 name=user-a
groups supported
group 1000 name=group-a
birth-times supported
birth empty -1.500000000
```

These values are captured for inspection. Restore verification and ownership
mapping do not use them. The object contains no ctime, inode numbers or atime.

## Capture provenance

Start with `dirt-provenance 1`, followed by these five required lines.

```text
provider PROVIDER
consistency CONSISTENCY
attempts COUNT
started TIMESTAMP
finished TIMESTAMP
```

The provider is `linux-live`. Consistency is `live-mutation-detected` or
`filesystem-snapshot`. The attempt count includes the successful attempt and
is a positive canonical decimal u16. The count covers whole-view attempts
within the acquisition that supplied this provenance. `started` and
`finished` are the accepted attempt's acquisition start and end, respectively.
They use the same UTC syntax as the record's reservation time. The local
coordinator journals the configuration and available timing for each explicit
retry separately from this portable provenance.

Write zero or more `exclude PATH` lines next, in strictly increasing
manifest path order. Write zero or more of the following `limit` rows after
the exclusions. Sort by table order, then by detail order. Reject duplicates
and unknown fields, row types or detail tokens.

| Row | Detail order |
| --- | --- |
| `limit birth-times-unavailable` | |
| `limit change-notification-unavailable REASON` | `enospc`, `emfile`, `enomem` |
| `limit live-detection-gaps` | |
| `limit owner-names-unavailable` | |
| `limit sparse-extent-layout` | A regular file could not expose its logical data and hole ranges. Older scanners may declare this limit unconditionally. |
| `limit trusted-xattrs-may-be-hidden` | |
| `limit unsaved-application-state` | |
| `limit xattrs-unsupported PATH` | Manifest path order |
| `limit socket-skipped PATH` | Manifest path order |

A capture records each skipped Unix socket with `limit socket-skipped PATH`.
The row was added before the provenance v1 freeze. A capture with no skipped
sockets emits no such rows. Restore never recreates sockets.
See [issue #72](https://github.com/anderstvoss/dirt/issues/72).

Paths use the manifest's capture-relative encoding and escapes. Absolute
paths, host and account names, and local staging paths have no fields in
this section.

## Metadata parts and storage forms

A capture comprises file data, filesystem metadata, and capture metadata.
The `filesystem` part contains required `entries` (the canonical manifest)
and optional `observations`. The capture record is stored separately so
history can be rebuilt from records alone. The optional `capture` part
contains `provenance` when available. Omit the part when it has no sections.

A section name matches `[a-z][a-z0-9-]{0,63}`. The reserved name `entries`
and names beginning with `critical-` are critical. All other names are
ancillary. Readers reject unknown critical sections and known sections in
the wrong part. Readers preserve unknown ancillary sections byte for byte,
include them in part digests and need no knowledge of their grammar.

The piecewise form stores one named object per section. The bundle form
starts with the ASCII header `dirt-bundle 1` followed by LF, then one frame
per section in strictly increasing raw byte order of names.

```text
section NAME LENGTH\nBODY\n
```

Here `\n` means a single LF. `LENGTH` is the canonical unsigned decimal
byte length of `BODY`, including the section's own final LF. There is a
separate LF after each body. The header and framing lines are ASCII.
Section bodies are canonical UTF-8 text in both forms. Reject invalid
UTF-8, an initial byte-order mark, and Unicode control characters other
than LF. Reject wrong lengths, duplicates, out-of-order names and trailing
bytes in a bundle. Known bodies also follow their own strict grammars.
Encrypted sections are exempt from the text requirement and are reserved
for future design.

## Capture consistency

Verify each referenced part against the record using the algorithm named in
its reference. An optional capture part and reference must be present
together. Verify `state` against the full-state digest of `entries` using
the algorithm named in that field. Each observed birth-time path must exist
in `entries`. Every observed user or group ID must appear in the respective
ownership field of an entry. A recorded ownership ID may have no matching
observation. Excluded paths and the descendants of excluded directories
must be absent from `entries`. A skipped socket path and any descendants
must also be absent.

## Digest inputs

File content digests hash the exact file bytes with no prefix. Content-tree,
full-state and record digests hash an ASCII domain prefix and LF, followed
by the canonical object bytes including their final LF. Their prefixes
including the separator are `dirt/content-tree/v1\n`, `dirt/full-state/v1\n`
and `dirt/record/v1\n`. The full-state input is the canonical manifest, including the optional
root line and all extended tokens. Payload references bind their size and
content digest in that input.
The record digest covers the full record including its part references.

A section digest uses `dirt/section/NAME/v1\n` followed by the exact
section body. A part digest uses `dirt/part/KIND/v1\n` followed by one
`NAME ALGORITHM:HEX\n` line per section, in raw byte order of names.
Compute all section digests with the part digest's algorithm. The bundle
framing is outside both digest inputs. Observations now use the section
domain. Content-tree and full-state inputs and digests are unchanged.

The hashing interface selects the algorithm independently of the object
grammar and domain prefixes. SHA-256 is the current default. Adding an
algorithm registers its tag and digest length while retaining the grammar.

### Content-tree projection

After the domain prefix and LF, write the canonical v1 manifest with all
entry metadata omitted. Remove `mode`, `owner`, `mtime`, the `xattrs` marker and all
its `x=NAME=VALUE` tokens, `hardlink`, and every extended token.
Drop the entire root row. Keep the `dirt-manifest 1` header,
path order, entry kinds, regular file sizes and content digests, and raw
symlink targets in their canonical encoding. Keep the FIFO kind and each
device kind with its major and minor. Keep all directory entries,
including empty directories. The root remains implicit. Every line,
including the last, ends in LF.

Full-state manifest bytes, after the prefix and separator

```text
dirt-manifest 1
empty d mode=755 owner=1000:1000
file f 0 sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855 owner=1000:1000 mtime=0.000000000 xattrs x=example=tag=/path hardlink=pair
link l target=empty/missing
```

Content-tree manifest bytes, after the prefix and separator

```text
dirt-manifest 1
empty d
file f 0 sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855
link l target=empty/missing
```

The [special-file vectors](vectors/README.md) give both forms and their
SHA-256 digests. The existing vectors retain their canonical bytes and digests.

## Open points

- #13: define metadata profiles and effective timestamp precision. Preserve
  the observed seconds and nanoseconds until profiles are defined.
- #16: define Git storage name escaping for the `.git*` family and platform
  aliases at the storage boundary.
- #19: compare SHA-256 with alternative hashes using representative workloads.
