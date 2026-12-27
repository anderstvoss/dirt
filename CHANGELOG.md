# Changelog

## Unreleased

- Capture observed Linux sparse ranges as ancillary `linux.data` metadata. Default Git, Restic and coordinator restores recreate and verify holes, and callers can explicitly request dense allocation. The fidelity report names allocation differences or unavailable verification independently of byte fidelity.

- Capture Linux root directory attributes and birth time. Add typed v1 manifest attributes with shared verification of referenced payloads, compatibility checks and an explicit policy to preserve an empty destination root.

- Move level-2 object layout and restore assembly into dirt-backend and release temporary payloads earlier. Git, Restic and coordinator restores report repository integrity, byte fidelity, filesystem fidelity and declared acquisition coverage independently.

- Give catalog, transaction staging, native cache and durable placement separate owners. Report complete durable placement and add an opt-in peak staging measurement for capture, Git and Restic publication, restore and replay.

- Seal each capture's canonical record, metadata and payloads in the local store before publication. Journal v4 binds Git and Restic replay to the seal, supports explicit cancellation of unpublished captures, and separates reservation time from acquisition provenance.
- Move the repository contract below the adapters in `dirt-backend`. Bind Git and Restic through one coordinator API and validate legacy recovery payloads in their owning adapters.
- Persist logical repository registrations with verified bindings and explicit capabilities. Share restore materialization across Git and Restic, require explicit empty-target replacement, and replay v1 and v2 journal lines with the v3 writer.
- Run the Linux opt-in matrix in parallel shards while preserving the required check names and exact inventory, pass counts and real-root cases.
- Add journaled Git restore through the Linux coordinator and a shared Git/Restic conformance suite for publication, restore and interruption recovery.
- Capture and restore Linux FIFOs and device nodes through manifest metadata. Report device creation denials by path as a partial restore. Record skipped Unix sockets in capture provenance ([#72](https://github.com/anderstvoss/dirt/issues/72)).
- Allow a caller-selected Git executable and discover its native helpers. Exercise authenticated SSH and HTTPS and interrupted HTTPS receive with live loopback fixtures.
- Publish, list, verify and restore independent level-2 captures in bare Git repositories on Linux. Journal complete and record refs, verify direct and network replication, and recover interrupted publication by capture and destination.
- Run opt-in Restic, namespace, and real-root xattr tests on hosted Linux amd64 and arm64, with explicit test requirements and a documented SELinux exclusion.
- Add a durable Linux operation journal and recovery for local capture, per-destination Restic publication and staged restore. Preserve capture identity on retry and rebuild the local catalog from store records.
- Frame filesystem and capture metadata as canonical UTF-8 sections with per-section and per-part digests. Keep existing content-tree and full-state digests.
- Record Linux acquisition provenance with the successful attempt's times, attempt count, exclusions and declared limits.
- Publish independent per-capture metadata in the local store and Restic level 2. Keep record-only catalog rebuild and recover Restic trees from the new bundles.
- Keep live scanning available when inotify resources run out and report the fallback to metadata checks.
- Estimate staging size up front, enforce space per new blob, and reuse duplicates even when staging space is low.
- Scan Linux trees through pinned descriptors, retry detected mutations under one capture ID, and report exclusions, limits and unreadable fields.
- Spool SHA-256 payloads during the scanner's read and publish Restic level-2 captures from the verified spool.
- Require the UTC `captured` timestamp at full available precision in the still-unfrozen v1 capture record. The record digest covers the recorded timestamp. The coordinator preserves the reservation time across retries and records acquisition times separately.
- Generate random UUIDv4 capture IDs ([issue #51, decision 13](https://github.com/anderstvoss/dirt/issues/51#decisions-owner-2026-12-10)).
- Reapply manifest mode bits safely after a successful ownership change on Linux.
- Add the Linux platform crate for OS randomness, owner name observations, birth time and raw xattrs.
- Store Linux Restic captures as level-2 digest-sharded blobs with manifest-authoritative restore, and include an independent Python recovery script.
- Verify raw Restic headers and tree metadata, mirror nanosecond capture time, and use independent snapshot and lock host tokens.
- Initialize and enroll neutral Restic installation keys, and report missing publications through a rebuildable local index.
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
