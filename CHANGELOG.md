# Changelog

## Unreleased
- Require the UTC `captured` timestamp at full available precision in the still-unfrozen v1 capture record. The record digest now covers the acquisition start time.
- Generate random UUIDv4 capture IDs ([issue #51, decision 13](https://github.com/anderstvoss/dirt/issues/51#decisions-owner-2026-12-10)).
- Reapply manifest mode bits safely after a successful ownership change on Linux.
- Add the Linux platform crate for OS randomness, owner name observations, birth time and raw xattrs.
- Stage Restic captures with a native reflink and sparse copier, and restore xattrs from the verified manifest.
- Publish and verify Linux captures in Restic and rebuild catalogs from record snapshots alone.
- Hide Restic staging paths by default and report ownership and xattr application differences on successful restores.
- Use a neutral account name and UTC timestamps in private Restic snapshots while preserving numeric ownership.
- Reuse the caller's persistent Restic cache across private backups.
- Print canonical tagged digests and escaped entry paths in error messages.
- Validate capture references and observation keys against the manifest, and publish complete captures with the record last.
- Encode and store per-capture birth times and observed account names in a separate v1 object linked by digest from the record.
- Add optional numeric ownership to v1 manifest metadata and full-state digests, with consistency checks for hardlinks.
- Verify record digest sidecars and preserve them on conflicts, open objects by canonical path and publish files without clobbering on filesystems that support hard links.
- Add a local canonical record and manifest store with record-only catalog rebuild.
- Compute domain-separated v1 content-tree, full-state and record digests, with golden vectors.
- Require the checked capture record constructor to reject repeated parents.
- Specify and implement canonical plaintext encoding for manifests and capture records.
- Keep slashes and equals readable in encoded targets and xattr values, return typed encoding errors, and specify LF-delimited digest domains and the content-tree projection.
- Add safe streaming SHA-256 and use a closed algorithm tag for digest values.
- Add a validated raw-byte manifest and target name compatibility checks.
- Reject hardlink groups with conflicting observed mode, mtime or xattrs.
- Add immutable capture records and an in-memory revision DAG that can replay unordered records.
- Reject repeated capture parents and document ordered capture-base semantics.
- Add typed UUIDs and separate versioned content, content-tree and full-state digest values.

- Bootstrap the experimental Rust workspace and repository checks.
- Record scope and non-goals, carried-forward planning decisions, prior planning evidence and the GUI concept reference.
