# Linux opt-in and privileged tests

The Linux matrix runs on GitHub-hosted Ubuntu 24.04 amd64 and arm64. It uses
Restic 0.20.0, util-linux, GNU Time, an ext4 loop mount with xattrs and ACLs,
Git, and an ordinary runner user with a secondary group. Setup enables private
user namespaces on the disposable runner and restores the previous AppArmor
sysctl value during cleanup. The root lane uses the same unprivileged build
and runs three exact test names with a minimal environment.

Each architecture runs three parallel shards. The Restic interruption matrix
runs by itself, the local shard runs the remaining coordinator tests, and
the platform shard runs every other Rust binary, the Python tests and the
three real-root cases. Each runner checks that the executable inventories
partition exactly across these assignments and the listed hosted exclusions.
Both required check names are preserved and require the whole shard matrix
to succeed.

The [pre-split run](https://github.com/anderstvoss/dirt/actions/runs/48967531854)
took 17m 57s on amd64 and 23m 05s on arm64. The `dirt_local` binary accounted
for 12m 33s and 17m 07s respectively. These timings are elapsed times from
the preceding binary's pass line to this binary's pass line. The sharded
driver records elapsed time alongside the exact pass count for each invocation.

## Gated test inventory

| Gated tests | Requirements | Coverage on both Ubuntu architectures |
| --- | --- | --- |
| `publish_list_restore_round_trip`, `real_exit_three_never_publishes`, `exit_three_during_marker_backup_stays_pending`, `catalog_rebuild_and_missing_complete`, `restore_refuses_occupied_destination_and_forget_refuses_published_snapshot` | Restic and private user, mount and UTS namespaces via util-linux. The first case also runs the embedded Python recovery script. | Runner user. Restic is checksum-pinned and installed on PATH. |
| `non_root_restore_reports_numeric_ownership`, `unavailable_xattr_is_reported_with_its_name` (soft skip) | Ordinary user, Restic and private namespaces. The denial fixture also checks that an unprivileged restore reports a `trusted.*` xattr it cannot set. | Runner user with strict `ordinary` requirement. |
| `unavailable_namespace_fails_closed_for_writes_and_reads` | Restic and the fixture's deliberately failing namespace launcher. Positive setup cases use real namespaces. | Runner user. Deliberate denial remains part of the test. |
| `restore_reapplies_manifest_mode_after_a_successful_chown`, `foreign_group_round_trips_on_a_non_root_capture` | Ordinary user with a secondary group, `chgrp`, Restic and private namespaces. | Setup creates a fixture group, then starts a fresh group session and selects that group for the fixture. |
| `mismatched_stored_ownership_prevents_publication`, `restore_leaves_destination_empty_on_content_mismatch`, `unexpected_pending_record_account_prevents_promotion`, `private_backups_reuse_one_cache_without_archiving_or_recording_it`, `deduplication_and_default_shared_store_retention`, `initializes_and_enrolls_neutral_installation_keys`, `old_layout_returns_a_typed_error`, `concurrent_namespaced_reads_keep_each_others_locks` | Restic, private namespaces and standard Ubuntu utilities. | Runner user. |
| `read_only_file_and_directory_round_trip_with_xattrs`, `manifest_round_trips_raw_xattr_names_and_named_acls` (soft skip) | Restic, xattrs, ordinary user, private namespaces and POSIX ACLs for the named-ACL case. | Runner user on ext4. The namespace scanner also verifies that trusted xattrs may be hidden. |
| `sparse_zero_runs_survive_blob_restore_and_materialization`, `scanner_store_publish_restore_and_rescan_agree` | Restic, ext4 scratch, sparse files and private namespaces. The scanner fixture also uses xattrs, hardlinks and ACLs. | Runner user on the ext4 loop mount. |
| `restic_orphan_forget_requires_exact_authorization_and_preserves_other_data`, `restic_reported_incomplete_backup_stays_unpublished`, `publication_intent_alone_has_no_backend_objects_and_can_resume` | Restic, private namespaces, subprocess abort and ext4 scratch for local durability and restore staging. | Runner user. |
| `device_denial_is_reported_by_restic_and_python_recovery` | Ordinary user without `CAP_MKNOD`, Restic and private namespaces. | The Rust and Python paths restore a FIFO and report the uncreated device. |
| `restic_conformance_interruption_matrix`, `restic_conformance_round_trip_orphans_and_device_denial`, `restic_conformance_fidelity_report`, `git_and_restic_conformance_equivalence` | Ordinary user without `CAP_MKNOD`, Restic, Git, private namespaces and ext4 with xattrs. | Shared coordinator publication and restore phase matrix, catalogs and inventory, foreign-object preservation, journaled device denial, root preservation, typed attributes, exact sparse allocation and reported dense allocation through both Git and Restic. |
| `real_same_device_bind_mount_is_refused` | Private user and mount namespaces and util-linux. | Runner user with a real bind mount inside the test namespace. |
| `reports_all_unreadable_fields_and_accepts_only_predeclared_exclusions`, `permission_denied_state_is_typed` (soft skips) | Ordinary user so filesystem permission checks can fail. | Runner user with strict `ordinary` requirement. |
| `xattrs_are_raw_and_never_follow_the_final_symlink`, `trailing_separator_cannot_redirect_no_follow_operations_to_a_directory` (soft skips) | Filesystem that accepts user xattrs. | Runner user on ext4 with strict `xattr` requirement. |
| `root_trusted_xattr_round_trip` (ignored and soft-skipped without root) | Real UID 0 outside a user namespace, `CAP_SYS_ADMIN`, `trusted.*` xattrs, ext4 and Restic. | Exact prebuilt test under sudo. |
| `root_security_capability_round_trip` (ignored and soft-skipped without root) | Real UID 0 outside a user namespace, `CAP_SETFCAP`, capability xattrs, ext4 and Restic. | Exact prebuilt test under sudo. |
| `root_device_round_trip` (ignored and soft-skipped without root) | Real UID 0 outside a user namespace, `CAP_MKNOD`, ext4 scratch and Restic. | Exact prebuilt test under sudo. A synthetic character node is created only in scratch. |
| `root_security_selinux_round_trip` (ignored and soft-skipped without root) | Real UID 0, Restic, a labeled filesystem, an active SELinux policy that permits relabeling, and an alternate valid `DIRT_TEST_SELINUX_LABEL`. | **Hosted platform exclusion.** Stock Ubuntu uses AppArmor. A separate SELinux environment is required. |
| `StateDigest.test_invalid_utf8_filename_is_distinct` (Python skip) | Linux byte filenames and xattrs. | Runner user on ext4. |
| `CommandMeasurement.test_binary_input_and_nonzero_status`, `CommandMeasurement.test_signal_status` (Python skips) | Linux and GNU Time. | Runner user using Ubuntu's GNU Time. |

The test-only `DIRT_TEST_REQUIRE` variable accepts comma-separated
requirements. The runner declares `linux,ordinary,ext4,userns,group,restic,xattr,gnu-time,git,ssh,https`
for the ordinary lane and `root` for the three exact privileged cases.
A declared missing requirement fails the test. The hosted driver checks
harness counts and rejects unexpected skips. With the variable unset,
ordinary Cargo and Python test commands retain their normal skip behavior.

The ordinary test set includes Git object and publication recovery cases.
Git must be available at `/usr/bin/git`. The direct transfer fixtures use bare
repositories in the ext4 scratch directory. The opt-in Git transports also
require OpenSSH server and client, OpenSSL, Python, and private user and UTS
namespaces. Set DIRT_TEST_SSHD to an absolute executable path if using an
archive-extracted server.

## Reproduce

Prepare an ext4 scratch directory outside the checkout. Use an ordinary
Linux user with a supplementary group, private namespaces, util-linux,
GNU Time and Python. The workflow shows the Ubuntu setup commands.
Place the checksum-verified Restic 0.20.0 binary on PATH.

```sh
ulimit -c 0
export TMPDIR=/path/to/ext4-scratch
export DIRT_TEST_RESTIC="$(command -v restic)"
export DIRT_TEST_REQUIRE=linux,ordinary,ext4,userns,group,restic,xattr,gnu-time,git,ssh,https
python3 scripts/linux-opt-in.py build "$TMPDIR/test-plan.json"
python3 scripts/linux-opt-in.py unprivileged "$TMPDIR/test-plan.json"
```

Pass `--shard restic-matrix`, `--shard local` or `--shard platform` to
`unprivileged` to reproduce a single hosted shard.

The 256 MiB storage role measurement is a separate manual workload because
it exceeds the required shard budget. With the same strict environment, run

```sh
cargo test --locked -p dirt-local tests::storage_peak::peak_storage_roles -- --ignored --exact --nocapture
```

Set `DIRT_TEST_PEAK_SPARSE=1` to add a 64 MiB logical file with two
4 KiB data runs to the same workload. The fixture runs both adapters,
including a direct Git transfer to a second local bare repository. The storage roles and VM observations are in the
[architecture](../ARCHITECTURE.md#local-storage-roles).

On a machine with real root and the required capabilities, set
`DIRT_TEST_ROOT_HOME` to a root-owned private scratch directory. Invoke
`python3 scripts/linux-opt-in.py root "$TMPDIR/test-plan.json"` as the ordinary
user. The driver uses sudo only for the three prebuilt Rust tests and passes
`DIRT_TEST_REQUIRE=root` to them. For the SELinux fixture, prepare a labeled
filesystem and alternate label on an appropriate test host, then run
`root_security_selinux_round_trip` by exact name with the same root requirement.

The workflow pins the archive digests from Restic's signed
[0.20.0 release](https://github.com/restic/restic/releases/tag/v0.20.0).
Verify the detached signature on `SHA256SUMS` using the release key
fingerprint `CF8F18F2844575973F79D4E191A6868BD3F7A907` before changing the pins.
