#![cfg(target_os = "linux")]

use std::{
    env,
    ffi::OsStr,
    fs::{self, DirBuilder, Permissions},
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, MetadataExt, PermissionsExt, symlink},
    },
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::atomic::{AtomicUsize, Ordering},
};

use dirt_core::{
    digest::ContentDigest,
    encoding::{digest_parts, encode_manifest, encode_record},
    graph::{CaptureRecord, Catalog},
    hash::HashAlgorithm,
    identity::{CaptureId, DatasetId},
    manifest::{
        Entry, EntryKind, EntryMetadata, EntryPath, HardlinkGroup, Manifest, ManifestBuilder,
        Ownership, Timestamp,
    },
    observations::{ObservationTable, Observations},
    state::{full_state_digest, observations_digest, record_digest},
};
use dirt_restic::{Error, Exit, Location, PasswordSource, Repository, SnapshotId, tree::Field};

struct Lab {
    root: PathBuf,
    restic: PathBuf,
}

impl Lab {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = env::temp_dir().join(format!(
            "dirt-restic-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        DirBuilder::new().mode(0o700).create(&root).unwrap();
        let restic = PathBuf::from(
            env::var_os("DIRT_TEST_RESTIC")
                .expect("set DIRT_TEST_RESTIC to an absolute binary path"),
        );
        assert!(restic.is_absolute());
        let lab = Self { root, restic };
        fs::write(lab.root.join("password"), b"synthetic-repository-test\n").unwrap();
        lab.run(&["init"]);
        lab
    }

    fn command(&self, program: &Path) -> Command {
        let mut command = Command::new(program);
        command
            .env_remove("RESTIC_PASSWORD")
            .env_remove("RESTIC_PASSWORD_COMMAND")
            .env_remove("RESTIC_REPOSITORY_FILE")
            .env("RESTIC_REPOSITORY", self.root.join("repository"))
            .env("RESTIC_PASSWORD_FILE", self.root.join("password"))
            .env("RESTIC_CACHE_DIR", self.root.join("cache"))
            .current_dir(&self.root);
        command
    }

    fn run(&self, args: &[&str]) -> Output {
        successful(self.command(&self.restic).args(args))
    }

    fn adapter(&self, binary: &Path) -> Repository {
        Repository::new(
            binary,
            Location::Local(self.root.join("repository")),
            PasswordSource::File(self.root.join("password")),
            &self.root,
        )
        .unwrap()
        .with_cache_dir(self.root.join("cache"))
    }

    fn sample(&self) -> (PathBuf, Manifest, CaptureRecord, Observations) {
        let src = self.root.join("source");
        fs::create_dir(&src).unwrap();
        fs::create_dir(src.join("empty")).unwrap();
        fs::create_dir(src.join("nested")).unwrap();
        fs::write(src.join("nested/raw-�"), b"fixture").unwrap();
        fs::write(src.join(OsStr::from_bytes(b"nested/raw-\xff")), b"fixture").unwrap();
        let raw_file = OsStr::from_bytes(b"raw-%\xff");
        fs::write(src.join(raw_file), b"file\r\n").unwrap();
        fs::hard_link(src.join(raw_file), src.join("hardlink")).unwrap();
        fs::set_permissions(src.join(raw_file), Permissions::from_mode(0o640)).unwrap();
        symlink(raw_file, src.join("symlink")).unwrap();
        let mut builder = ManifestBuilder::default();
        for (name, kind) in [
            (OsStr::new("empty"), EntryKind::Directory),
            (OsStr::new("nested"), EntryKind::Directory),
            (OsStr::new("nested/raw-�"), regular(b"fixture")),
            (OsStr::from_bytes(b"nested/raw-\xff"), regular(b"fixture")),
            (raw_file, regular(b"file\r\n")),
            (OsStr::new("hardlink"), regular(b"file\r\n")),
            (
                OsStr::new("symlink"),
                EntryKind::Symlink {
                    target: raw_file.as_bytes().to_vec(),
                },
            ),
        ] {
            let meta = fs::symlink_metadata(src.join(name)).unwrap();
            builder.push(Entry {
                path: EntryPath::new(
                    name.as_bytes()
                        .split(|byte| *byte == b'/')
                        .map(<[u8]>::to_vec)
                        .collect(),
                )
                .unwrap(),
                metadata: EntryMetadata {
                    mode: Some(meta.mode() & 0o7777),
                    owner: Some(Ownership {
                        uid: meta.uid(),
                        gid: meta.gid(),
                    }),
                    mtime: Some(Timestamp {
                        seconds: meta.mtime(),
                        nanoseconds: u32::try_from(meta.mtime_nsec()).unwrap(),
                    }),
                    xattrs: None,
                    hardlink_group: (name == raw_file || name == "hardlink")
                        .then(|| HardlinkGroup(b"pair".to_vec())),
                },
                kind,
            });
        }
        let manifest = builder.build().unwrap();
        let observations = Observations {
            users: ObservationTable::Unsupported,
            groups: ObservationTable::Unsupported,
            birth_times: ObservationTable::Unsupported,
        };
        let record = record(&manifest)
            .with_observations(observations_digest(&observations, HashAlgorithm::Sha256).unwrap());
        (src, manifest, record, observations)
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.root).unwrap();
    }
}

fn successful(command: &mut Command) -> Output {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "Restic command failed with {}",
        output.status
    );
    output
}

fn ids() -> (CaptureId, DatasetId) {
    (
        "01930000-0000-7000-8000-000000000001".parse().unwrap(),
        "00000000-0000-4000-8000-000000000002".parse().unwrap(),
    )
}

fn regular(bytes: &[u8]) -> EntryKind {
    let mut hash = HashAlgorithm::Sha256.hasher(1);
    hash.update(bytes);
    EntryKind::RegularFile {
        size: bytes.len() as u64,
        digest: ContentDigest(hash.finalize()),
    }
}

const CAPTURED: Timestamp = Timestamp {
    seconds: -1,
    nanoseconds: 123_456_789,
};

fn record(manifest: &Manifest) -> CaptureRecord {
    let (id, dataset) = ids();
    CaptureRecord::try_new(
        id,
        dataset,
        CAPTURED,
        Vec::new(),
        full_state_digest(manifest, HashAlgorithm::Sha256).unwrap(),
    )
    .unwrap()
}

fn seed_record(meta: &Path, record: &CaptureRecord) {
    fs::create_dir_all(meta).unwrap();
    fs::write(meta.join("record"), encode_record(record).unwrap()).unwrap();
    let digest = record_digest(record, HashAlgorithm::Sha256).unwrap();
    let (tag, hex) = digest_parts(&digest.0).unwrap();
    fs::write(meta.join("record.digest"), format!("{tag}:{hex}\n")).unwrap();
}

fn tags(role: &str) -> String {
    let (capture, dataset) = ids();
    format!("dirt-v1,dirt-capture={capture},dirt-dataset={dataset},dirt-role={role}")
}

#[test]
#[ignore = "requires DIRT_TEST_RESTIC"]
fn publish_list_restore_round_trip() {
    let lab = Lab::new();
    let (source, manifest, record, observations) = lab.sample();
    let adapter = lab.adapter(&lab.restic);
    let publication = adapter
        .publish_capture(&source, &record, &manifest, Some(&observations))
        .unwrap();
    assert!(publication.restic_version.starts_with("restic "));
    let complete = publication.value.complete.as_str();
    let listing = lab.run(&["ls", "--json", complete]).stdout;
    let listing = String::from_utf8(listing).unwrap();
    assert!(listing.contains(r#""path":"/data""#) && listing.contains(r#""path":"/meta""#));
    let marker = lab
        .run(&["ls", "--json", publication.value.record.as_str()])
        .stdout;
    let marker = String::from_utf8(marker).unwrap();
    assert!(!marker.contains(r#""path":"/data""#));
    assert!(!marker.contains(r#""parent":"#));
    for id in [complete, publication.value.record.as_str()] {
        let snapshot = String::from_utf8(lab.run(&["snapshots", "--json", id]).stdout).unwrap();
        assert!(snapshot.contains(r#""paths":["/srv"]"#));
        assert!(snapshot.contains(r#""username":"dirt""#));
        assert!(snapshot.contains(r#""hostname":"dirt""#));
        assert!(!snapshot.contains(r#""excludes":"#));
        assert_eq!(snapshot.matches("Z\"").count(), 3);
        let native = String::from_utf8(lab.run(&["cat", "snapshot", id]).stdout).unwrap();
        assert!(native.contains(r#""username": "dirt""#));
        assert!(native.contains(r#""hostname": "dirt""#));
        assert!(!snapshot.contains(lab.root.to_str().unwrap()));
    }
    // Compare a regular node's numeric owner independently of adapter readback.
    let hardlink = fs::metadata(source.join("hardlink")).unwrap();
    let uid = format!(r#""uid":{}"#, hardlink.uid());
    let gid = format!(r#""gid":{}"#, hardlink.gid());
    let node = listing
        .lines()
        .find(|line| line.contains(r#""path":"/data/hardlink""#))
        .unwrap();
    assert!(node.contains(&uid) && node.contains(&gid));
    assert!(!listing.contains(r#""parent":"#));
    assert_eq!(
        adapter.list_records(Some(record.dataset())).unwrap().value,
        std::slice::from_ref(&record)
    );
    let destination = lab.root.join("destination");
    fs::create_dir(&destination).unwrap();
    let read_only = adapter.with_unshare_program(lab.root.join("missing-unshare"));
    assert!(
        read_only
            .restore_capture(record.id(), &destination)
            .unwrap()
            .value
            .is_match()
    );
    assert_eq!(fs::read(destination.join("hardlink")).unwrap(), b"file\r\n");
    assert!(destination.join("empty").is_dir());
    assert!(!destination.join("meta").exists());
}

fn failing_backup(lab: &Lab, role: &str) -> PathBuf {
    let wrapper = lab.root.join("restic-wrapper");
    symlink(&lab.restic, lab.root.join("real-restic")).unwrap();
    fs::write(
        &wrapper,
        format!(
            r#"#!/bin/sh
real="$(dirname "$0")/real-restic"
case " $* " in
    *" dirt-v1,"*",dirt-role={role} "*) exec "$real" "$@" absent-fixture ;;
    *) exec "$real" "$@" ;;
esac
"#
        ),
    )
    .unwrap();
    fs::set_permissions(&wrapper, Permissions::from_mode(0o700)).unwrap();
    wrapper
}

#[test]
#[ignore = "requires DIRT_TEST_RESTIC"]
fn real_exit_three_never_publishes() {
    let lab = Lab::new();
    let (source, manifest, record, observations) = lab.sample();
    let wrapper = failing_backup(&lab, "complete");
    let adapter = lab.adapter(&wrapper);
    let error = adapter
        .publish_capture(&source, &record, &manifest, Some(&observations))
        .unwrap_err();
    let Error::Restic {
        exit: Exit::Incomplete,
        snapshot: Some(snapshot),
        ..
    } = error.error
    else {
        panic!("expected real Restic exit 3 and a complete snapshot ID: {error}");
    };
    assert!(adapter.list_records(None).unwrap().value.is_empty());
    assert_eq!(
        lab.run(&["snapshots", "--json", "--tag", "dirt-role=record"])
            .stdout,
        b"[]\n"
    );
    adapter.forget_unpublished(&snapshot).unwrap();
}

#[test]
#[ignore = "requires DIRT_TEST_RESTIC"]
fn exit_three_during_marker_backup_stays_pending() {
    let lab = Lab::new();
    let (source, manifest, record, observations) = lab.sample();
    let wrapper = failing_backup(&lab, "pending-record");
    let adapter = lab.adapter(&wrapper);
    let error = adapter
        .publish_capture(&source, &record, &manifest, Some(&observations))
        .unwrap_err();
    assert!(matches!(
        error.error,
        Error::Restic {
            exit: Exit::Incomplete,
            snapshot: Some(_),
            ..
        }
    ));
    assert!(adapter.list_records(None).unwrap().value.is_empty());
    assert_eq!(
        lab.run(&["snapshots", "--json", "--tag", "dirt-role=record"])
            .stdout,
        b"[]\n"
    );
}

#[test]
#[ignore = "requires DIRT_TEST_RESTIC"]
fn catalog_rebuild_and_missing_complete() {
    let lab = Lab::new();
    let manifest = ManifestBuilder::default().build().unwrap();
    let record = record(&manifest);
    seed_record(&lab.root.join("meta"), &record);
    lab.run(&["backup", "--force", "--tag", &tags("record"), "meta"]);
    lab.run(&["backup", "--force", "--tag", &tags("record"), "meta"]);
    let adapter = lab.adapter(&lab.restic);
    let expected = Catalog::rebuild(record.dataset(), [record.clone()]).unwrap();
    let restored = adapter.rebuild_catalog(record.dataset()).unwrap().value;
    assert_eq!(restored.topological_order(), expected.topological_order());
    assert_eq!(restored.record(record.id()), expected.record(record.id()));
    assert!(
        matches!(adapter.restore_capture(record.id(), &lab.root.join("destination")).unwrap_err().error,
        Error::MissingCapture(id) if id == record.id())
    );
    let conflicting = CaptureRecord::try_new(
        record.id(),
        record.dataset(),
        record.captured(),
        vec!["01930000-0000-7000-8000-000000000009".parse().unwrap()],
        record.state().clone(),
    )
    .unwrap();
    seed_record(&lab.root.join("meta"), &conflicting);
    lab.run(&["backup", "--force", "--tag", &tags("record"), "meta"]);
    assert!(
        matches!(adapter.list_records(None).unwrap_err().error, Error::ConflictingRecord(id) if id == record.id())
    );
}

#[test]
#[ignore = "requires DIRT_TEST_RESTIC"]
fn restore_refuses_occupied_destination_and_forget_refuses_published_snapshot() {
    let lab = Lab::new();
    let (source, manifest, record, observations) = lab.sample();
    let adapter = lab.adapter(&lab.restic);
    let destination = lab.root.join("destination");
    fs::create_dir(&destination).unwrap();
    fs::write(destination.join("keep"), b"fixture").unwrap();
    assert!(matches!(
        adapter
            .restore_capture(record.id(), &destination)
            .unwrap_err()
            .error,
        Error::DestinationOccupied
    ));
    let locators = adapter
        .publish_capture(&source, &record, &manifest, Some(&observations))
        .unwrap()
        .value;
    for id in [locators.complete, locators.record] {
        assert!(
            matches!(adapter.forget_unpublished(&id).unwrap_err().error, Error::CleanupRefused(found) if found == id)
        );
    }
    assert!(SnapshotId::parse("latest").is_none());
    assert_eq!(fs::read(destination.join("keep")).unwrap(), b"fixture");
}

#[test]
#[ignore = "requires DIRT_TEST_RESTIC and unprivileged Linux user namespaces"]
fn non_root_restore_reports_numeric_ownership() {
    let lab = Lab::new();
    let data = lab.root.join("data");
    fs::create_dir(&data).unwrap();
    fs::write(data.join("file"), b"fixture").unwrap();
    let original = fs::metadata(data.join("file")).unwrap();
    assert_ne!(original.uid(), 0, "run as a non-root user");
    let mut builder = ManifestBuilder::default();
    builder.push(Entry {
        path: EntryPath::new(vec![b"file".to_vec()]).unwrap(),
        kind: regular(b"fixture"),
        metadata: EntryMetadata {
            owner: Some(Ownership { uid: 0, gid: 0 }),
            ..EntryMetadata::default()
        },
    });
    let manifest = builder.build().unwrap();
    let record = record(&manifest);
    let meta = lab.root.join("meta");
    seed_record(&meta, &record);
    lab.run(&["backup", "--force", "--tag", &tags("record"), "meta"]);
    fs::write(meta.join("manifest"), encode_manifest(&manifest).unwrap()).unwrap();
    successful(
        lab.command(Path::new("unshare"))
            .args(["--map-root-user", "--"])
            .arg(&lab.restic)
            .args([
                "backup",
                "--force",
                "--tag",
                &tags("complete"),
                "data",
                "meta",
            ]),
    );
    let adapter = lab.adapter(&lab.restic);
    let destination = lab.root.join("destination");
    let report = adapter
        .restore_capture(record.id(), &destination)
        .unwrap()
        .value;
    assert_eq!(report.differences.len(), 1);
    assert_eq!(
        report.differences[0].field,
        Field::Ownership {
            expected: Ownership { uid: 0, gid: 0 },
            actual: Ownership {
                uid: original.uid(),
                gid: original.gid()
            },
        }
    );
    assert_eq!(fs::read(destination.join("file")).unwrap(), b"fixture");
}

#[test]
#[ignore = "requires DIRT_TEST_RESTIC"]
fn unavailable_namespace_fails_closed_and_visible_path_requires_opt_in() {
    let lab = Lab::new();
    let (source, manifest, record, observations) = lab.sample();
    let adapter = lab
        .adapter(&lab.restic)
        .with_unshare_program(lab.root.join("missing-unshare"));
    assert!(matches!(
        adapter
            .publish_capture(&source, &record, &manifest, Some(&observations))
            .unwrap_err()
            .error,
        Error::NamespaceUnavailable
    ));
    assert_eq!(lab.run(&["snapshots", "--json"]).stdout, b"[]\n");
    let outcome = adapter
        .allow_visible_backup_identity(true)
        .publish_capture(&source, &record, &manifest, Some(&observations))
        .unwrap()
        .value;
    let native = String::from_utf8(successful(Command::new("id").arg("-un")).stdout).unwrap();
    let account = format!(r#""username":"{}""#, native.trim());
    for snapshot in [outcome.complete, outcome.record] {
        let output = lab.run(&["snapshots", "--json", snapshot.as_str()]).stdout;
        let output = String::from_utf8(output).unwrap();
        assert!(output.contains(lab.root.to_str().unwrap()));
        assert!(
            output.contains(&account),
            "visible backup should retain the native account"
        );
        assert!(output.contains(r#""hostname":"dirt""#));
    }
}

fn secondary_group(primary: u32) -> u32 {
    let groups = successful(Command::new("id").arg("-G"));
    String::from_utf8(groups.stdout)
        .unwrap()
        .split_whitespace()
        .map(|id| id.parse::<u32>().unwrap())
        .find(|&gid| gid != primary)
        .expect("a secondary group is needed")
}

#[test]
#[ignore = "requires DIRT_TEST_RESTIC and a secondary group for the synthetic fixture"]
fn restore_reapplies_manifest_mode_after_a_successful_chown() {
    let lab = Lab::new();
    let data = lab.root.join("data");
    fs::create_dir(&data).unwrap();
    let file = data.join("file");
    fs::write(&file, b"fixture").unwrap();
    let owner = fs::metadata(&file).unwrap();
    assert_ne!(owner.uid(), 0, "run as a non-root user");
    let mode = 0o6640;
    fs::set_permissions(&file, Permissions::from_mode(mode)).unwrap();
    let expected = Ownership {
        uid: owner.uid(),
        gid: secondary_group(owner.gid()),
    };
    let mut builder = ManifestBuilder::default();
    builder.push(Entry {
        path: EntryPath::new(vec![b"file".to_vec()]).unwrap(),
        kind: regular(b"fixture"),
        metadata: EntryMetadata {
            owner: Some(expected),
            mode: Some(mode),
            ..EntryMetadata::default()
        },
    });
    let manifest = builder.build().unwrap();
    let record = record(&manifest);
    let meta = lab.root.join("meta");
    seed_record(&meta, &record);
    lab.run(&["backup", "--force", "--tag", &tags("record"), "meta"]);
    fs::write(meta.join("manifest"), encode_manifest(&manifest).unwrap()).unwrap();
    lab.run(&[
        "backup",
        "--force",
        "--tag",
        &tags("complete"),
        "data",
        "meta",
    ]);

    let destination = lab.root.join("destination");
    let report = lab
        .adapter(&lab.restic)
        .restore_capture(record.id(), &destination)
        .unwrap()
        .value;
    assert!(report.is_match());
    let restored = fs::metadata(destination.join("file")).unwrap();
    assert_eq!(
        (restored.uid(), restored.gid()),
        (expected.uid, expected.gid)
    );
    assert_eq!(restored.mode() & 0o7777, mode);
}

#[test]
#[ignore = "requires DIRT_TEST_RESTIC and a secondary group for the synthetic fixture"]
fn foreign_group_fails_before_backup_on_a_non_root_capture() {
    let lab = Lab::new();
    let source = lab.root.join("source");
    fs::create_dir(&source).unwrap();
    let file = source.join("file");
    fs::write(&file, b"fixture").unwrap();
    let owner = fs::metadata(&file).unwrap();
    assert_ne!(owner.uid(), 0, "run as a non-root user");
    let secondary = secondary_group(owner.gid());
    successful(Command::new("chgrp").arg(secondary.to_string()).arg(&file));
    let mut builder = ManifestBuilder::default();
    builder.push(Entry {
        path: EntryPath::new(vec![b"file".to_vec()]).unwrap(),
        kind: regular(b"fixture"),
        metadata: EntryMetadata {
            owner: Some(Ownership {
                uid: owner.uid(),
                gid: secondary,
            }),
            ..EntryMetadata::default()
        },
    });
    let manifest = builder.build().unwrap();
    let error = lab
        .adapter(&lab.restic)
        .publish_capture(&source, &record(&manifest), &manifest, None)
        .unwrap_err();
    assert!(
        matches!(error.error, Error::UnmappedOwnership { owner, .. } if owner.gid == secondary)
    );
    assert_eq!(lab.run(&["snapshots", "--json"]).stdout, b"[]\n");
}

#[test]
#[ignore = "requires DIRT_TEST_RESTIC"]
fn mismatched_stored_ownership_prevents_publication() {
    let lab = Lab::new();
    let (source, manifest, record, observations) = lab.sample();
    let wrapper = lab.root.join("restic-wrapper");
    symlink(&lab.restic, lab.root.join("real-restic")).unwrap();
    fs::write(&wrapper, r#"#!/bin/sh
real="$(dirname "$0")/real-restic"
case " $* " in
    *" ls --json "*) "$real" "$@" | sed '/"path":"\/data\/hardlink"/s/"uid":[0-9][0-9]*/"uid":4294967294/' ;;
    *) exec "$real" "$@" ;;
esac
"#).unwrap();
    fs::set_permissions(&wrapper, Permissions::from_mode(0o700)).unwrap();
    let adapter = lab.adapter(&wrapper);
    let error = adapter
        .publish_capture(&source, &record, &manifest, Some(&observations))
        .unwrap_err();
    let Error::Tree {
        phase: "stored ownership",
        report,
        snapshot: Some(_),
        ..
    } = error.error
    else {
        panic!("expected a stored ownership report");
    };
    assert_eq!(
        report.differences[0].path.components(),
        &[b"hardlink".to_vec()]
    );
    assert!(matches!(
        report.differences[0].field,
        Field::Ownership { .. }
    ));
    assert!(adapter.list_records(None).unwrap().value.is_empty());
}

#[test]
#[ignore = "requires DIRT_TEST_RESTIC"]
fn restore_leaves_destination_empty_on_content_mismatch() {
    let lab = Lab::new();
    let data = lab.root.join("data");
    fs::create_dir(&data).unwrap();
    fs::write(data.join("file"), b"wrong").unwrap();
    let mut builder = ManifestBuilder::default();
    builder.push(Entry {
        path: EntryPath::new(vec![b"file".to_vec()]).unwrap(),
        kind: regular(b"right"),
        metadata: EntryMetadata::default(),
    });
    let manifest = builder.build().unwrap();
    let record = record(&manifest);
    let meta = lab.root.join("meta");
    seed_record(&meta, &record);
    lab.run(&["backup", "--force", "--tag", &tags("record"), "meta"]);
    fs::write(meta.join("manifest"), encode_manifest(&manifest).unwrap()).unwrap();
    lab.run(&[
        "backup",
        "--force",
        "--tag",
        &tags("complete"),
        "data",
        "meta",
    ]);
    let destination = lab.root.join("destination");
    fs::create_dir(&destination).unwrap();
    let error = lab
        .adapter(&lab.restic)
        .restore_capture(record.id(), &destination)
        .unwrap_err();
    let Error::Tree { report, .. } = error.error else {
        panic!("expected a content report")
    };
    assert_eq!(report.differences.len(), 1);
    assert_eq!(report.differences[0].field, Field::Digest);
    assert_eq!(fs::read_dir(destination).unwrap().count(), 0);
}

#[test]
#[ignore = "requires DIRT_TEST_RESTIC"]
fn unexpected_pending_record_account_prevents_promotion() {
    let lab = Lab::new();
    let (source, manifest, record, observations) = lab.sample();
    let wrapper = lab.root.join("restic-wrapper");
    symlink(&lab.restic, lab.root.join("real-restic")).unwrap();
    fs::write(&wrapper, r#"#!/bin/sh
real="$(dirname "$0")/real-restic"
case " $* " in
    *" snapshots --json "*)
        result=$("$real" "$@") || exit
        case "$result" in
            *dirt-role=pending-record*) printf '%s\n' "$result" | sed 's/"username":"dirt"/"username":"fixture-account"/g' ;;
            *) printf '%s\n' "$result" ;;
        esac ;;
    *) exec "$real" "$@" ;;
esac
"#).unwrap();
    fs::set_permissions(&wrapper, Permissions::from_mode(0o700)).unwrap();
    let adapter = lab.adapter(&wrapper).allow_visible_backup_identity(true);
    let error = adapter
        .publish_capture(&source, &record, &manifest, Some(&observations))
        .unwrap_err();
    assert!(matches!(error.error, Error::SnapshotMetadata(_)));
    assert_eq!(
        lab.run(&["snapshots", "--json", "--tag", "dirt-role=record"])
            .stdout,
        b"[]\n"
    );
}

#[test]
#[ignore = "requires DIRT_TEST_RESTIC"]
fn private_backups_reuse_one_cache_without_archiving_or_recording_it() {
    let lab = Lab::new();
    let (source, manifest, record, observations) = lab.sample();
    let cache = lab.root.join("persistent-cache");
    let adapter = lab.adapter(&lab.restic).with_cache_dir(&cache);
    let second = CaptureRecord::try_new(
        "01930000-0000-7000-8000-000000000002".parse().unwrap(),
        record.dataset(),
        CAPTURED,
        vec![record.id()],
        record.state().clone(),
    )
    .unwrap()
    .with_observations(record.observations().unwrap().clone());

    assert!(!cache.exists());
    for record in [&record, &second] {
        let published = adapter
            .publish_capture(&source, record, &manifest, Some(&observations))
            .unwrap()
            .value;
        assert!(cache.join("CACHEDIR.TAG").is_file());
        let repo_cache = fs::read_dir(&cache)
            .unwrap()
            .map(Result::unwrap)
            .find(|entry| entry.file_type().unwrap().is_dir())
            .unwrap()
            .path();
        assert!(fs::read_dir(&repo_cache).unwrap().next().is_some());
        let marker = repo_cache.join("reuse-fixture");
        if record.id() == second.id() {
            assert_eq!(fs::read(marker).unwrap(), b"persistent cache");
        } else {
            fs::write(marker, b"persistent cache").unwrap();
        }
        for id in [published.complete, published.record] {
            let path = cache.to_str().unwrap();
            let snapshot =
                String::from_utf8(lab.run(&["snapshots", "--json", id.as_str()]).stdout).unwrap();
            let native =
                String::from_utf8(lab.run(&["cat", "snapshot", id.as_str()]).stdout).unwrap();
            for (json, separator) in [(&snapshot, ":"), (&native, ": ")] {
                assert!(!json.contains(path));
                assert!(json.contains(&format!(r#""username"{separator}"dirt""#)));
                assert!(json.contains(&format!(r#""hostname"{separator}"dirt""#)));
            }
            assert!(snapshot.contains(r#""paths":["/srv"]"#));
            let listing =
                String::from_utf8(lab.run(&["ls", "--json", id.as_str()]).stdout).unwrap();
            assert!(!listing.contains("persistent-cache") && !listing.contains("CACHEDIR.TAG"));
        }
    }
    assert_eq!(
        adapter
            .list_records(Some(record.dataset()))
            .unwrap()
            .value
            .len(),
        2
    );
}

#[test]
#[ignore = "requires DIRT_TEST_RESTIC"]
fn cache_under_source_is_refused_before_cache_creation() {
    let lab = Lab::new();
    let (source, manifest, record, observations) = lab.sample();
    let cache = source.join("cache-inside");
    let adapter = lab.adapter(&lab.restic).with_cache_dir(&cache);
    let error = adapter
        .publish_capture(&source, &record, &manifest, Some(&observations))
        .unwrap_err();
    assert!(matches!(error.error, Error::CacheInsideSource));
    assert!(!cache.exists());
}

fn observed_metadata(path: &Path) -> EntryMetadata {
    let meta = fs::symlink_metadata(path).unwrap();
    EntryMetadata {
        mode: Some(meta.mode() & 0o7777),
        owner: Some(Ownership {
            uid: meta.uid(),
            gid: meta.gid(),
        }),
        mtime: Some(Timestamp {
            seconds: meta.mtime(),
            nanoseconds: u32::try_from(meta.mtime_nsec()).unwrap(),
        }),
        xattrs: Some(dirt_platform::read_xattrs(path).unwrap().attributes),
        ..EntryMetadata::default()
    }
}

fn named_acl(uid: u32, user: u16, group: u16, other: u16) -> Vec<u8> {
    // Linux v2 ACL fixture: owner, named user, owning group, mask and other.
    let mut bytes = 2_u32.to_le_bytes().to_vec();
    for (tag, permission, id) in [
        (1_u16, user, u32::MAX),
        (2, group, uid),
        (4, group, u32::MAX),
        (16, group, u32::MAX),
        (32, other, u32::MAX),
    ] {
        bytes.extend(tag.to_le_bytes());
        bytes.extend(permission.to_le_bytes());
        bytes.extend(id.to_le_bytes());
    }
    bytes
}

#[test]
#[ignore = "requires DIRT_TEST_RESTIC, ext4 and an ordinary user with private namespaces"]
fn manifest_round_trips_raw_xattr_names_and_named_acls() {
    let lab = Lab::new();
    let source = lab.root.join("source");
    let folder = source.join("folder");
    let file = folder.join("file");
    fs::create_dir_all(&folder).unwrap();
    fs::write(&file, b"fixture").unwrap();
    let uid = fs::metadata(&file).unwrap().uid();
    if uid == 0 {
        eprintln!("skipped named-ACL namespace fixture: requires an ordinary user");
        return;
    }
    let foreign = if uid == 12345 { 12346 } else { 12345 };
    let file_acl = named_acl(foreign, 6, 4, 0);
    let default_acl = named_acl(foreign, 7, 5, 0);
    let raw_name = b"user.raw/equals=\xff";
    let raw_value = b"fixture\0\xff";
    dirt_platform::set_xattr(&file, raw_name, raw_value).unwrap();
    dirt_platform::set_xattr(&file, b"system.posix_acl_access", &file_acl).unwrap();
    dirt_platform::set_xattr(&folder, b"system.posix_acl_default", &default_acl).unwrap();
    let time = Timestamp {
        seconds: 1_600_000_001,
        nanoseconds: 123_456_789,
    };
    dirt_platform::set_mtime(&file, time).unwrap();
    dirt_platform::set_mtime(&folder, time).unwrap();
    let mut builder = ManifestBuilder::default();
    builder.push(Entry {
        path: EntryPath::new(vec![b"folder".to_vec()]).unwrap(),
        kind: EntryKind::Directory,
        metadata: observed_metadata(&folder),
    });
    builder.push(Entry {
        path: EntryPath::new(vec![b"folder".to_vec(), b"file".to_vec()]).unwrap(),
        kind: regular(b"fixture"),
        metadata: observed_metadata(&file),
    });
    let manifest = builder.build().unwrap();
    let record = record(&manifest);
    let adapter = lab.adapter(&lab.restic);
    let published = adapter
        .publish_capture(&source, &record, &manifest, None)
        .unwrap();
    assert!(
        published
            .value
            .limits
            .contains(&dirt_platform::Limit::TrustedXattrsMayBeHidden)
    );
    let destination = lab.root.join("destination");
    let report = adapter
        .restore_capture(record.id(), &destination)
        .unwrap()
        .value;
    assert!(report.is_match());
    let actual_file = observed_metadata(&destination.join("folder/file"));
    let actual_dir = observed_metadata(&destination.join("folder"));
    let attrs = actual_file.xattrs.unwrap();
    assert_eq!(
        attrs.get(raw_name.as_slice()).unwrap().as_slice(),
        raw_value
    );
    assert_eq!(
        attrs.get(b"system.posix_acl_access".as_slice()),
        Some(&file_acl)
    );
    assert_eq!(
        actual_dir
            .xattrs
            .unwrap()
            .get(b"system.posix_acl_default".as_slice()),
        Some(&default_acl)
    );
    assert_eq!(actual_file.mtime, Some(time));
    assert_eq!(actual_dir.mtime, Some(time));
}

#[test]
#[ignore = "requires DIRT_TEST_RESTIC and an unprivileged user"]
fn unavailable_xattr_is_reported_with_its_name() {
    let lab = Lab::new();
    let data = lab.root.join("data");
    fs::create_dir(&data).unwrap();
    let path = data.join("file");
    fs::write(&path, b"fixture").unwrap();
    if fs::metadata(&path).unwrap().uid() == 0 {
        eprintln!("skipped trusted xattr denial fixture: requires an ordinary user");
        return;
    }
    let name = b"trusted.fixture".to_vec();
    let mut builder = ManifestBuilder::default();
    builder.push(Entry {
        path: EntryPath::new(vec![b"file".to_vec()]).unwrap(),
        kind: regular(b"fixture"),
        metadata: EntryMetadata {
            xattrs: Some([(name.clone(), b"fixture".to_vec())].into()),
            ..EntryMetadata::default()
        },
    });
    let manifest = builder.build().unwrap();
    let record = record(&manifest);
    let meta = lab.root.join("meta");
    seed_record(&meta, &record);
    lab.run(&["backup", "--force", "--tag", &tags("record"), "meta"]);
    fs::write(meta.join("manifest"), encode_manifest(&manifest).unwrap()).unwrap();
    lab.run(&[
        "backup",
        "--force",
        "--tag",
        &tags("complete"),
        "data",
        "meta",
    ]);
    let destination = lab.root.join("destination");
    let report = lab
        .adapter(&lab.restic)
        .restore_capture(record.id(), &destination)
        .unwrap()
        .value;
    assert!(!report.is_match());
    assert!(
        report
            .differences
            .iter()
            .any(|diff| diff.field == Field::Xattr { name: name.clone() })
    );
    assert!(report.differences.iter().any(|diff| matches!(&diff.field,
        Field::XattrApplication { name: reported, reason: std::io::ErrorKind::PermissionDenied, .. } if reported == &name)));
    assert_eq!(fs::read(destination.join("file")).unwrap(), b"fixture");
}

fn real_root() -> bool {
    fs::read_to_string("/proc/self/status")
        .ok()
        .is_some_and(|status| {
            status
                .lines()
                .find_map(|line| line.strip_prefix("Uid:"))
                .is_some_and(|uids| uids.split_ascii_whitespace().take(2).eq(["0", "0"]))
        })
        && fs::read_to_string("/proc/self/uid_map")
            .ok()
            .is_some_and(|map| map.split_ascii_whitespace().eq(["0", "0", "4294967295"]))
}

fn privileged_xattr_round_trip(name: &[u8], fixture: impl FnOnce(&Path) -> Vec<u8>) {
    if !real_root() {
        eprintln!(
            "skipped {}: requires real root outside a user namespace",
            String::from_utf8_lossy(name)
        );
        return;
    }
    let lab = Lab::new();
    let source = lab.root.join("source");
    fs::create_dir(&source).unwrap();
    let file = source.join("file");
    fs::write(&file, b"fixture").unwrap();
    fs::set_permissions(&file, Permissions::from_mode(0o600)).unwrap();
    let value = fixture(&file);
    dirt_platform::set_xattr(&file, name, &value).unwrap();
    let mut builder = ManifestBuilder::default();
    builder.push(Entry {
        path: EntryPath::new(vec![b"file".to_vec()]).unwrap(),
        kind: regular(b"fixture"),
        metadata: observed_metadata(&file),
    });
    let manifest = builder.build().unwrap();
    let record = record(&manifest);
    let adapter = lab.adapter(&lab.restic);
    adapter
        .publish_capture(&source, &record, &manifest, None)
        .unwrap();
    let destination = lab.root.join("destination");
    assert!(
        adapter
            .restore_capture(record.id(), &destination)
            .unwrap()
            .value
            .is_match()
    );
    let restored = observed_metadata(&destination.join("file"));
    assert_eq!(restored.xattrs.unwrap().get(name), Some(&value));
}

#[test]
#[ignore = "requires DIRT_TEST_RESTIC and real root with CAP_SYS_ADMIN"]
fn root_trusted_xattr_round_trip() {
    privileged_xattr_round_trip(b"trusted.fixture", |_| b"fixture\0\xff".to_vec());
}

#[test]
#[ignore = "requires DIRT_TEST_RESTIC and real root with CAP_SETFCAP"]
fn root_security_capability_round_trip() {
    privileged_xattr_round_trip(b"security.capability", |_| {
        // Linux v2 capability xattr. The synthetic, non-executable file has
        // empty permitted and inheritable sets.
        let mut value = 0x0200_0000_u32.to_le_bytes().to_vec();
        value.extend([0; 16]);
        value
    });
}

#[test]
#[ignore = "requires DIRT_TEST_RESTIC, real root and an SELinux policy permitting relabel"]
fn root_security_selinux_round_trip() {
    privileged_xattr_round_trip(b"security.selinux", |file| {
        let label =
            env::var("DIRT_TEST_SELINUX_LABEL").expect("set a valid alternate SELinux test label");
        let default = dirt_platform::read_xattrs(file)
            .unwrap()
            .attributes
            .remove(b"security.selinux".as_slice())
            .expect("the test filesystem must be SELinux labeled");
        let mut label = label.into_bytes();
        label.push(0);
        assert_ne!(
            label, default,
            "test requires a label different from the fixture default"
        );
        label
    });
}

#[test]
fn native_acquisition_preserves_tree_metadata_and_sparse_extents() {
    use dirt_restic::{
        Acquisition as _, LinuxCopy,
        tree::{PlatformXattrs, verify},
    };
    use std::{fs::File, os::unix::fs::FileExt as _};

    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }
    let nonce = std::process::id();
    let root = env::temp_dir().join(format!("dirt-native-copy-fixture-{nonce}"));
    DirBuilder::new().mode(0o700).create(&root).unwrap();
    let _cleanup = Cleanup(root.clone());
    let source = root.join("source");
    fs::create_dir_all(source.join("empty")).unwrap();
    fs::create_dir(source.join("nested")).unwrap();
    let sparse = source.join("nested/fixture");
    let file = File::create_new(&sparse).unwrap();
    file.set_len(4 * 1024 * 1024).unwrap();
    file.write_all_at(b"fixture", 1024 * 1024).unwrap();
    fs::set_permissions(&sparse, Permissions::from_mode(0o640)).unwrap();
    fs::hard_link(&sparse, source.join("alias")).unwrap();
    symlink(
        OsStr::from_bytes(b"nested/fixture\xff"),
        source.join("link"),
    )
    .unwrap();
    dirt_platform::set_xattr(&sparse, b"user.bin/=", b"fixture\0\xff").unwrap();
    let time = Timestamp {
        seconds: 1_600_000_001,
        nanoseconds: 987_654_321,
    };
    for name in ["empty", "nested", "nested/fixture", "link"] {
        dirt_platform::set_mtime(&source.join(name), time).unwrap();
    }
    let mut builder = ManifestBuilder::default();
    for (parts, kind) in [
        (vec![b"empty".to_vec()], EntryKind::Directory),
        (vec![b"nested".to_vec()], EntryKind::Directory),
        (
            vec![b"nested".to_vec(), b"fixture".to_vec()],
            regular(&fs::read(&sparse).unwrap()),
        ),
        (
            vec![b"alias".to_vec()],
            regular(&fs::read(&sparse).unwrap()),
        ),
        (
            vec![b"link".to_vec()],
            EntryKind::Symlink {
                target: b"nested/fixture\xff".to_vec(),
            },
        ),
    ] {
        let path = parts.iter().fold(source.clone(), |path, component| {
            path.join(OsStr::from_bytes(component))
        });
        let mut metadata = observed_metadata(&path);
        if matches!(kind, EntryKind::RegularFile { .. }) {
            metadata.hardlink_group = Some(HardlinkGroup(b"pair".to_vec()));
        }
        builder.push(Entry {
            path: EntryPath::new(parts).unwrap(),
            kind,
            metadata,
        });
    }
    let manifest = builder.build().unwrap();
    let destination = root.join("destination");
    let report = LinuxCopy.stage(&source, &destination).unwrap();
    assert!(report.differences.is_empty());
    assert!(
        verify(&destination, &manifest, &PlatformXattrs)
            .unwrap()
            .is_match()
    );
    let restored = fs::metadata(destination.join("nested/fixture")).unwrap();
    assert!(restored.blocks() < 128);
    assert_eq!(
        restored.ino(),
        fs::metadata(destination.join("alias")).unwrap().ino()
    );
}
