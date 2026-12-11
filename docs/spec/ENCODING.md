# Canonical plaintext encoding, version 1

Each object is valid UTF-8, with no initial BOM. Every line ends in LF (byte 0A),
including the last. Blank lines, extra final newlines, tabs, CR and trailing
spaces are forbidden. Tokens are separated by exactly one ASCII space, as shown
below. There is no other whitespace between tokens. A reader must accept only
bytes the encoder would produce for the decoded value. Unknown object types,
versions, fields and tokens are errors. Once a version is frozen, a new field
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

Start with `dirt-manifest 1`. The root is implicit. An empty manifest has only
the header. Each subsequent line is one entry, starting with its relative path.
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

Only these kinds are supported. After the kind, write the following optional
metadata fields in order. Omit absent fields.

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

The following example has two entries and a space in the symlink name.

```text
dirt-manifest 1
a d mode=755 owner=1000:1000
a/link%20name l target=missing/file=sample
```

## Capture record

Start with `dirt-record 1`. Write `id UUID`, `dataset UUID`,
`captured TIMESTAMP`, `parents` followed by one space and UUID for each
parent, and `state DIGEST`, each on its own line and in that order.
An optional `observations DIGEST` line follows `state` and references the
capture's separate observations object. Omit the line when there is no
observations object. An optional `provenance DIGEST` line follows
`observations` when present, or `state` when observations are absent. Zero parents uses the line
`parents` alone. Parent order is significant, the first parent is the
capture's base, and repeated IDs are invalid. The catalog checks relationships
once the referenced records are available. The state field is the full-state
digest. The record contains digests for the manifest and optional objects. Payload and placement are stored separately.

The `captured` field is the logical source of capture time. It records when
source acquisition starts at the full precision available from the clock.
The manifest describes the acquired state at or after that time. The field
is required in the still-unfrozen v1 grammar. The format version stays at 1
because earlier v1 records existed only as test fixtures.

```text
dirt-record 1
id 00000000-0000-4000-8000-000000000001
dataset 00000000-0000-4000-8000-000000000001
captured -1.123456789
parents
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
canonical relative path and the mtime timestamp syntax. Paths identify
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

Start with `dirt-provenance 1`. Write these five required lines in order.

```text
provider PROVIDER
consistency CONSISTENCY
attempts COUNT
started TIMESTAMP
finished TIMESTAMP
```

`PROVIDER` is `linux-live`. `CONSISTENCY` is `live-mutation-detected`
or `filesystem-snapshot`. The count is a positive canonical decimal u16
and includes the successful attempt. The timestamps are the UTC start and
finish of that attempt, using the same syntax as `captured`. The record's
`captured` timestamp remains the start of acquisition before any retries.

Then write zero or more `exclude PATH` lines, where `PATH` uses the relative
manifest path encoding. Paths are strictly increasing in manifest order.
Then write zero or more `limit` rows from the following list. Sort by the
order in the table, then by the listed detail order, and reject duplicates.

| Limit row | Detail order |
| --- | --- |
| `limit birth-times-unavailable` | |
| `limit change-notification-unavailable REASON` | `enospc`, `emfile`, `enomem` |
| `limit live-detection-gaps` | |
| `limit owner-names-unavailable` | |
| `limit sparse-extent-layout` | |
| `limit trusted-xattrs-may-be-hidden` | |
| `limit unsaved-application-state` | |
| `limit xattrs-unsupported PATH` | Relative escaped manifest paths in manifest order |

The row types, tokens and detail forms are closed. Escape relative paths
with the manifest path-component rules. There are no fields for usernames,
hostnames, or absolute source or staging paths. Detailed failure
diagnostics and staging forecasts remain part of the in-memory report.

## Capture consistency

For a complete capture, validate these rules across its record, manifest
and optional observations and provenance objects.

- The record's `state` equals the manifest's full-state digest using the
  algorithm named by that field.
- An `observations` reference is present exactly when the object is supplied.
  Its digest uses the algorithm named by the reference and matches the object.
- Every birth-time path names an entry in the manifest.
- Every user or group ID in an observations row appears in the corresponding
  UID or GID field of at least one manifest entry's `owner`. An ownership ID
  with no corresponding row is valid.
- Unsupported sections have no rows, as required by the observations grammar.
- A `provenance` reference is present exactly when the object is supplied.
  Its digest uses the referenced algorithm and matches the object.
- No excluded path is present in the manifest.

Catalog rebuild uses record objects alone for capture history. A complete
capture read also needs the referenced objects and verifies their consistency.

## Digest inputs

File content digests hash the exact file bytes with no prefix. Structured
digests hash the ASCII domain prefix, one LF byte (0A), then the canonical
object bytes including their final LF. The prefix with its separator is
`dirt/content-tree/v1\n`, `dirt/full-state/v1\n`, `dirt/record/v1\n` or
`dirt/observations/v1\n` or `dirt/provenance/v1\n`, respectively. Here `\n` denotes the single LF
byte. The full-state input is the complete canonical manifest. The
observations and provenance inputs are their canonical object encodings.
The record input includes its capture time and any optional references.
The content-tree and full-state digests cover the corresponding manifest
projections independently of provenance and observations.

The hashing interface selects the algorithm independently of the object
grammar and domain prefixes. SHA-256 is the current default. Adding an
algorithm registers its tag and digest length while retaining the grammar.

### Content-tree projection

After the domain prefix and LF, write the canonical v1 manifest with all
entry metadata omitted. Remove `mode`, `owner`, `mtime`, the `xattrs` marker and all
its `x=NAME=VALUE` tokens, and `hardlink`. Keep the `dirt-manifest 1` header,
path order, entry kinds, regular file sizes and content digests, and raw
symlink targets in their canonical encoding. Keep all directory entries,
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

## Open points

- #13: define metadata profiles and effective timestamp precision. Preserve
  the observed seconds and nanoseconds until profiles are defined.
- #16: define Git storage name escaping for the `.git*` family and platform
  aliases at the storage boundary.
- #19: compare SHA-256 with alternative hashes using representative workloads.
