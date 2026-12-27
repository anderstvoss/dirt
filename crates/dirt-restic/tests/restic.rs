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

use dirt_capture::{LinuxLive, Options, Scanned, scan};
use dirt_platform::{OsClock, OsNameResolver, OsRandom};

use dirt_core::{
    digest::ContentDigest,
    encoding::{digest_parts, encode_record},
    graph::{CaptureRecord, Catalog},
    hash::HashAlgorithm,
    identity::{CaptureId, DatasetId},
    manifest::{
        Entry, EntryKind, EntryMetadata, EntryPath, HardlinkGroup, Manifest, ManifestBuilder,
        Ownership, Timestamp,
    },
    observations::{ObservationTable, Observations},
    part::{Part, PartForm, PartKind, StoredPart},
    state::{full_state_digest, record_digest},
};
use dirt_restic::{Error, Exit, Location, PasswordSource, Repository, SnapshotId, tree::Field};

fn scanned(source: &Path) -> Scanned {
    scan(
        &LinuxLive,
        source,
        source.parent().unwrap(),
        &Options::default(),
        &OsClock,
        &OsRandom,
        &mut OsNameResolver::default(),
    )
    .unwrap()
}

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
            &self.root.join("published"),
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
                    extended: std::collections::BTreeMap::new(),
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
        let record = record_with_observations(&manifest, Some(&observations));
        (src, manifest, record, observations)
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        fn writable(path: &Path) {
            if fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir()) {
                let _ = fs::set_permissions(path, Permissions::from_mode(0o700));
                if let Ok(children) = fs::read_dir(path) {
                    for child in children.flatten() {
                        writable(&child.path());
                    }
                }
            }
        }
        writable(&self.root);
        let _ = fs::remove_dir_all(&self.root);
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

fn captured() -> Timestamp {
    use dirt_platform::{Clock as _, OsClock};
    OsClock.now()
}

fn filesystem(manifest: &Manifest, observations: Option<&Observations>) -> Part {
    Part::filesystem(manifest, observations).unwrap()
}

fn record(manifest: &Manifest) -> CaptureRecord {
    record_with_observations(manifest, None)
}

fn record_with_observations(
    manifest: &Manifest,
    observations: Option<&Observations>,
) -> CaptureRecord {
    let (id, dataset) = ids();
    CaptureRecord::try_new(
        id,
        dataset,
        captured(),
        Vec::new(),
        full_state_digest(manifest, HashAlgorithm::Sha256).unwrap(),
        filesystem(manifest, observations).digest(HashAlgorithm::Sha256),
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
    format!(
        "dirt,dirt-layout=2,dirt-v1,dirt-capture={capture},dirt-dataset={dataset},dirt-role={role}"
    )
}

#[test]
#[ignore = "requires DIRT_TEST_RESTIC"]
fn publish_list_restore_round_trip() {
    let lab = Lab::new();
    let (source, manifest, record, observations) = lab.sample();
    let adapter = lab.adapter(&lab.restic);
    let publication = adapter
        .publish_capture(
            &scanned(&source).spool,
            &record,
            &filesystem(&manifest, Some(&observations)),
            None,
        )
        .unwrap();
    assert!(publication.restic_version.starts_with("restic "));
    let complete = publication.value.complete.as_str();
    let marker = publication.value.record.as_str();
    let mut hosts = Vec::new();
    for id in [complete, marker] {
        let snapshot = String::from_utf8(lab.run(&["snapshots", "--json", id]).stdout).unwrap();
        assert!(snapshot.contains(r#""paths":["/data","/meta"]"#));
        assert!(snapshot.contains(r#""username":"dirt""#));
        assert!(!snapshot.contains(r#""excludes":"#));
        assert!(!snapshot.contains(r#""uid":"#));
        assert!(!snapshot.contains(r#""gid":"#));
        assert!(!snapshot.contains(lab.root.to_str().unwrap()));
        let host = snapshot
            .split_once(r#""hostname":"dirt-"#)
            .unwrap()
            .1
            .split('"')
            .next()
            .unwrap();
        assert_eq!(host.len(), 32);
        hosts.push(host.to_owned());
    }
    assert_ne!(hosts[0], hosts[1]);
    let native = String::from_utf8(lab.run(&["ls", "--json", complete]).stdout).unwrap();
    assert!(
        !native.contains("hardlink") && !native.contains("symlink") && !native.contains("raw-")
    );
    assert_eq!(native.matches(r#""type":"file""#).count(), 6); // two unique blobs and four metadata files
    assert_eq!(
        adapter.list_records(Some(record.dataset())).unwrap().value,
        std::slice::from_ref(&record)
    );
    let destination = lab.root.join("destination");
    fs::create_dir(&destination).unwrap();
    assert_legacy_tree_match(
        &adapter
            .restore_capture(record.id(), &destination)
            .unwrap()
            .value,
    );
    assert_eq!(fs::read(destination.join("hardlink")).unwrap(), b"file\r\n");
    assert!(destination.join("empty").is_dir());
    assert!(!destination.join("meta").exists());

    let recovered = lab.root.join("recovered");
    run_recovery(&lab, complete, &recovered);
    assert_eq!(fs::read(recovered.join("hardlink")).unwrap(), b"file\r\n");
    assert_eq!(
        fs::metadata(recovered.join("hardlink")).unwrap().ino(),
        fs::metadata(recovered.join(OsStr::from_bytes(b"raw-%\xff")))
            .unwrap()
            .ino()
    );
}

fn run_recovery(lab: &Lab, complete: &str, recovered: &Path) -> Output {
    let readme = String::from_utf8(lab.run(&["dump", complete, "/meta/README"]).stdout).unwrap();
    let script = readme
        .split_once("--- BEGIN PYTHON ---\n")
        .unwrap()
        .1
        .split_once("--- END PYTHON ---")
        .unwrap()
        .0;
    let python = lab.root.join("recover.py");
    fs::write(&python, script).unwrap();
    successful(
        lab.command(Path::new("python3"))
            .arg(python)
            .arg(complete)
            .arg(recovered),
    )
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
    *" dirt,dirt-layout=2,dirt-v1,"*",dirt-role={role} "*) exec "$real" "$@" absent-fixture ;;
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
        .publish_capture(
            &scanned(&source).spool,
            &record,
            &filesystem(&manifest, Some(&observations)),
            None,
        )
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
        .publish_capture(
            &scanned(&source).spool,
            &record,
            &filesystem(&manifest, Some(&observations)),
            None,
        )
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
    let (source, manifest, record, observations) = lab.sample();
    let adapter = lab.adapter(&lab.restic);
    let locators = adapter
        .publish_capture(
            &scanned(&source).spool,
            &record,
            &filesystem(&manifest, Some(&observations)),
            None,
        )
        .unwrap()
        .value;
    fs::remove_file(lab.root.join("published")).unwrap();
    assert_eq!(
        adapter.rebuild_published_index().unwrap().value,
        [record.id()].into()
    );
    let expected = Catalog::rebuild(record.dataset(), [record.clone()]).unwrap();
    let catalog = adapter.rebuild_catalog(record.dataset()).unwrap().value;
    assert_eq!(catalog.topological_order(), expected.topological_order());
    assert_eq!(catalog.record(record.id()), expected.record(record.id()));
    lab.run(&["forget", locators.complete.as_str()]);
    let error = adapter.list_records(None).unwrap_err();
    assert!(matches!(error.error, Error::MissingPublished(ref losses)
        if losses.len() == 1 && losses[0].capture == record.id() && losses[0].complete_missing && !losses[0].record_missing));
    let retried = adapter
        .publish_capture(
            &scanned(&source).spool,
            &record,
            &filesystem(&manifest, Some(&observations)),
            None,
        )
        .unwrap_err();
    assert!(matches!(retried.error, Error::MissingPublished(_)));
    assert!(
        matches!(adapter.restore_capture(record.id(), &lab.root.join("destination")).unwrap_err().error,
        Error::MissingCapture(id) if id == record.id())
    );
    lab.run(&["forget", locators.record.as_str()]);
    let error = adapter.list_records(None).unwrap_err();
    assert!(matches!(error.error, Error::MissingPublished(ref losses)
        if losses.len() == 1 && losses[0].capture == record.id() && losses[0].complete_missing && losses[0].record_missing));
    assert!(adapter.rebuild_published_index().unwrap().value.is_empty());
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
        .publish_capture(
            &scanned(&source).spool,
            &record,
            &filesystem(&manifest, Some(&observations)),
            None,
        )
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
    seed_level2(&lab, &record, &manifest, b"fixture");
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
fn unavailable_namespace_fails_closed_for_writes_and_reads() {
    let lab = Lab::new();
    let (source, manifest, record, observations) = lab.sample();
    let adapter = lab
        .adapter(&lab.restic)
        .with_unshare_program(lab.root.join("missing-unshare"));
    assert!(matches!(
        adapter
            .publish_capture(
                &scanned(&source).spool,
                &record,
                &filesystem(&manifest, Some(&observations)),
                None,
            )
            .unwrap_err()
            .error,
        Error::NamespaceUnavailable
    ));
    assert_eq!(lab.run(&["snapshots", "--json"]).stdout, b"[]\n");
    assert!(matches!(
        adapter.list_records(None).unwrap_err().error,
        Error::NamespaceUnavailable
    ));
}

fn secondary_group(primary: u32) -> u32 {
    let groups = successful(Command::new("id").arg("-G"));
    let groups = String::from_utf8(groups.stdout).unwrap();
    let fixture = env::var("DIRT_TEST_SECONDARY_GID")
        .ok()
        .map(|gid| gid.parse::<u32>().expect("invalid fixture group ID"));
    groups
        .split_whitespace()
        .map(|id| id.parse::<u32>().unwrap())
        .find(|&gid| gid != primary && fixture.is_none_or(|expected| expected == gid))
        .expect("the fixture requires membership in a secondary group")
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
    successful(
        Command::new("chgrp")
            .arg(expected.gid.to_string())
            .arg(&file),
    );
    fs::set_permissions(&file, Permissions::from_mode(mode)).unwrap();
    lab.adapter(&lab.restic)
        .publish_capture(
            &scanned(&data).spool,
            &record,
            &filesystem(&manifest, None),
            None,
        )
        .unwrap();
    let destination = lab.root.join("destination");
    let report = lab
        .adapter(&lab.restic)
        .restore_capture(record.id(), &destination)
        .unwrap()
        .value;
    assert_legacy_tree_match(&report);
    let restored = fs::metadata(destination.join("file")).unwrap();
    assert_eq!(
        (restored.uid(), restored.gid()),
        (expected.uid, expected.gid)
    );
    assert_eq!(restored.mode() & 0o7777, mode);
}

#[test]
#[ignore = "requires DIRT_TEST_RESTIC and a secondary group for the synthetic fixture"]
fn foreign_group_round_trips_on_a_non_root_capture() {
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
    let record = record(&manifest);
    let adapter = lab.adapter(&lab.restic);
    adapter
        .publish_capture(
            &scanned(&source).spool,
            &record,
            &filesystem(&manifest, None),
            None,
        )
        .unwrap();
    let destination = lab.root.join("destination");
    assert_legacy_tree_match(
        &adapter
            .restore_capture(record.id(), &destination)
            .unwrap()
            .value,
    );
    assert_eq!(
        fs::metadata(destination.join("file")).unwrap().gid(),
        secondary
    );
}

#[test]
#[ignore = "requires DIRT_TEST_RESTIC"]
fn mismatched_stored_ownership_prevents_publication() {
    let lab = Lab::new();
    let (source, manifest, record, observations) = lab.sample();
    let wrapper = lab.root.join("restic-wrapper");
    symlink(&lab.restic, lab.root.join("real-restic")).unwrap();
    fs::write(
        &wrapper,
        r#"#!/bin/sh
real="$(dirname "$0")/real-restic"
case " $* " in
    *" cat blob "*) "$real" "$@" | sed 's/"uid":0/"uid":4294967294/g' ;;
    *) exec "$real" "$@" ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&wrapper, Permissions::from_mode(0o700)).unwrap();
    let adapter = lab.adapter(&wrapper);
    let error = adapter
        .publish_capture(
            &scanned(&source).spool,
            &record,
            &filesystem(&manifest, Some(&observations)),
            None,
        )
        .unwrap_err();
    assert!(matches!(error.error, Error::Corruption { field, .. } if field == "uid"));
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
    seed_level2(&lab, &record, &manifest, b"wrong");
    let destination = lab.root.join("destination");
    fs::create_dir(&destination).unwrap();
    let error = lab
        .adapter(&lab.restic)
        .restore_capture(record.id(), &destination)
        .unwrap_err();
    assert!(matches!(error.error, Error::BlobDigest { .. }));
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
    *" cat snapshot "*)
        result=$("$real" "$@") || exit
        case "$result" in
            *dirt-role=pending-record*) printf '%s\n' "$result" | sed 's/"username": "dirt"/"username": "fixture-account"/g' ;;
            *) printf '%s\n' "$result" ;;
        esac ;;
    *) exec "$real" "$@" ;;
esac
"#).unwrap();
    fs::set_permissions(&wrapper, Permissions::from_mode(0o700)).unwrap();
    let adapter = lab.adapter(&wrapper);
    let error = adapter
        .publish_capture(
            &scanned(&source).spool,
            &record,
            &filesystem(&manifest, Some(&observations)),
            None,
        )
        .unwrap_err();
    assert!(matches!(error.error, Error::Corruption { field, .. } if field == "username"));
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
        captured(),
        vec![record.id()],
        record.state().clone(),
        record.filesystem().clone(),
    )
    .unwrap();

    assert!(!cache.exists());
    for record in [&record, &second] {
        let published = adapter
            .publish_capture(
                &scanned(&source).spool,
                record,
                &filesystem(&manifest, Some(&observations)),
                None,
            )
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
                assert!(json.contains(&format!(r#""hostname"{separator}"dirt-"#)));
            }
            assert!(snapshot.contains(r#""paths":["/data","/meta"]"#));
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
#[ignore = "requires DIRT_TEST_RESTIC and Linux xattr support"]
fn read_only_file_and_directory_round_trip_with_xattrs() {
    let lab = Lab::new();
    let source = lab.root.join("source");
    let folder = source.join("folder");
    let file = folder.join("file");
    fs::create_dir_all(&folder).unwrap();
    fs::write(&file, b"fixture").unwrap();
    let time = Timestamp {
        seconds: 1_600_000_001,
        nanoseconds: 123_456_789,
    };
    for (path, mode, value) in [
        (&file, 0o400, b"file".as_slice()),
        (&folder, 0o500, b"folder"),
    ] {
        dirt_platform::set_xattr(path, b"user.fixture", value).unwrap();
        dirt_platform::set_mode(path, mode).unwrap();
        dirt_platform::set_mtime(path, time).unwrap();
    }
    let file_metadata = observed_metadata(&file);
    let folder_metadata = observed_metadata(&folder);
    let mut builder = ManifestBuilder::default();
    builder.push(Entry {
        path: EntryPath::new(vec![b"folder".to_vec()]).unwrap(),
        kind: EntryKind::Directory,
        metadata: folder_metadata.clone(),
    });
    builder.push(Entry {
        path: EntryPath::new(vec![b"folder".to_vec(), b"file".to_vec()]).unwrap(),
        kind: regular(b"fixture"),
        metadata: file_metadata.clone(),
    });
    let manifest = builder.build().unwrap();
    let capture = record(&manifest);
    let adapter = lab.adapter(&lab.restic);
    adapter
        .publish_capture(
            &scanned(&source).spool,
            &capture,
            &filesystem(&manifest, None),
            None,
        )
        .unwrap();
    let destination = lab.root.join("destination");
    let report = adapter
        .restore_capture(capture.id(), &destination)
        .unwrap()
        .value;
    assert_legacy_tree_match(&report);
    assert_eq!(
        observed_metadata(&destination.join("folder")),
        folder_metadata
    );
    assert_eq!(
        observed_metadata(&destination.join("folder/file")),
        file_metadata
    );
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
        require_or_skip(
            "ordinary",
            "named-ACL namespace fixture: requires an ordinary user",
        );
        return;
    }
    let foreign = if uid == 12345 { 12346 } else { 12345 };
    let file_acl = named_acl(foreign, 4, 5, 0);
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
    let capture = scanned(&source);
    assert!(
        capture
            .report
            .limits
            .contains(&dirt_capture::DeclaredLimit::TrustedXattrsMayBeHidden)
    );
    adapter
        .publish_capture(&capture.spool, &record, &filesystem(&manifest, None), None)
        .unwrap();
    let destination = lab.root.join("destination");
    let report = adapter
        .restore_capture(record.id(), &destination)
        .unwrap()
        .value;
    assert_legacy_tree_match(&report);
    let actual_file = observed_metadata(&destination.join("folder/file"));
    let actual_dir = observed_metadata(&destination.join("folder"));
    assert_eq!(actual_file.mode, Some(0o450));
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
        require_or_skip(
            "ordinary",
            "trusted xattr denial fixture: requires an ordinary user",
        );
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
    seed_level2(&lab, &record, &manifest, b"fixture");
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
        require_or_skip(
            "root",
            &format!(
                "{}: requires real root outside a user namespace",
                String::from_utf8_lossy(name)
            ),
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
        .publish_capture(
            &scanned(&source).spool,
            &record,
            &filesystem(&manifest, None),
            None,
        )
        .unwrap();
    let destination = lab.root.join("destination");
    assert_legacy_tree_match(
        &adapter
            .restore_capture(record.id(), &destination)
            .unwrap()
            .value,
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
#[ignore = "requires DIRT_TEST_RESTIC and real root with CAP_MKNOD"]
fn root_device_round_trip() {
    if !real_root() {
        require_or_skip("root", "device fixture requires real root");
        return;
    }
    let lab = Lab::new();
    let source = lab.root.join("source");
    fs::create_dir(&source).unwrap();
    let device = source.join("device");
    successful(Command::new("mknod").arg(&device).args(["c", "1", "3"]));
    dirt_platform::set_mode(&device, 0o640).unwrap();
    dirt_platform::set_mtime(
        &device,
        Timestamp {
            seconds: 1_700_000_000,
            nanoseconds: 987_654_321,
        },
    )
    .unwrap();
    let capture = scanned(&source);
    assert!(matches!(
        capture.manifest.entries()[0].kind,
        EntryKind::Device {
            kind: dirt_core::manifest::DeviceKind::Character,
            major: 1,
            minor: 3
        }
    ));
    let (record, filesystem, provenance) = capture
        .metadata(DatasetId::from_random_bytes([2; 16]), vec![])
        .unwrap();
    let adapter = lab.adapter(&lab.restic);
    adapter
        .publish_capture(&capture.spool, &record, &filesystem, Some(&provenance))
        .unwrap();
    let output = lab.root.join("output");
    assert!(
        adapter
            .restore_capture(record.id(), &output)
            .unwrap()
            .value
            .is_match()
    );
    assert_eq!(scanned(&output).manifest, capture.manifest);
}

#[test]
#[ignore = "requires DIRT_TEST_RESTIC and an ordinary user without CAP_MKNOD"]
fn device_denial_is_reported_by_restic_and_python_recovery() {
    use dirt_restic::tree::{PlatformXattrs, Verification, verify};

    if real_root() {
        require_or_skip(
            "ordinary",
            "device denial fixture requires an ordinary user",
        );
        return;
    }
    let lab = Lab::new();
    let source = lab.root.join("source");
    fs::create_dir(&source).unwrap();
    successful(Command::new("mkfifo").arg(source.join("fifo")));
    let capture = scanned(&source);
    let mut builder = ManifestBuilder::default();
    for entry in capture.manifest.all_entries() {
        builder.push(entry.clone());
    }
    let device = EntryPath::new(vec![b"device node".to_vec()]).unwrap();
    builder.push(Entry {
        path: device.clone(),
        kind: EntryKind::Device {
            kind: dirt_core::manifest::DeviceKind::Character,
            major: 1,
            minor: 3,
        },
        metadata: EntryMetadata::default(),
    });
    let manifest = builder.build().unwrap();
    let record = record(&manifest);
    let adapter = lab.adapter(&lab.restic);
    let pair = adapter
        .publish_capture(&capture.spool, &record, &filesystem(&manifest, None), None)
        .unwrap()
        .value;
    let output = lab.root.join("output");
    let report = adapter.restore_capture(record.id(), &output).unwrap().value;
    assert_eq!(report.verification(), Verification::Partial);
    assert_eq!(
        report.differences,
        [dirt_restic::tree::Difference {
            path: device.clone(),
            field: Field::DeviceNotRestored
        }]
    );
    assert!(!output.join("device node").exists());
    assert_eq!(scanned(&output).manifest, capture.manifest);
    let plain = verify(&output, &manifest, &PlatformXattrs).unwrap();
    assert_eq!(plain.verification(), Verification::Mismatch);
    assert_eq!(plain.differences[0].field, Field::Missing);

    let recovered = lab.root.join("recovered");
    let output = run_recovery(&lab, pair.complete.as_str(), &recovered);
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("b'device node': device not restored (EPERM)")
    );
    assert!(!recovered.join("device node").exists());
    assert_eq!(scanned(&recovered).manifest, capture.manifest);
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

fn normalize_seed(stage: &Path) {
    for base in ["data", "meta"] {
        let dir = stage.join(base);
        for child in fs::read_dir(&dir).unwrap().map(Result::unwrap) {
            let path = child.path();
            if path.is_dir() {
                for file in fs::read_dir(&path).unwrap().map(Result::unwrap) {
                    fs::set_permissions(file.path(), Permissions::from_mode(0o400)).unwrap();
                    dirt_platform::set_mtime(
                        &file.path(),
                        Timestamp {
                            seconds: 0,
                            nanoseconds: 0,
                        },
                    )
                    .unwrap();
                }
                fs::set_permissions(&path, Permissions::from_mode(0o500)).unwrap();
            } else {
                fs::set_permissions(&path, Permissions::from_mode(0o400)).unwrap();
            }
            dirt_platform::set_mtime(
                &path,
                Timestamp {
                    seconds: 0,
                    nanoseconds: 0,
                },
            )
            .unwrap();
        }
        fs::set_permissions(&dir, Permissions::from_mode(0o500)).unwrap();
        dirt_platform::set_mtime(
            &dir,
            Timestamp {
                seconds: 0,
                nanoseconds: 0,
            },
        )
        .unwrap();
    }
}

// Seed valid native containers independently of the adapter. The logical
// metadata or payload may deliberately be unrestorable in these fixtures.
fn seed_level2(lab: &Lab, record: &CaptureRecord, manifest: &Manifest, bytes: &[u8]) {
    let stage = lab.root.join("seed");
    fs::create_dir(&stage).unwrap();
    for name in ["etc", "dev", "tmp", "data", "repo"] {
        fs::create_dir(stage.join(name)).unwrap();
    }
    fs::copy(&lab.restic, stage.join("restic")).unwrap();
    fs::copy(lab.root.join("password"), stage.join("password")).unwrap();
    fs::write(stage.join("dev/null"), []).unwrap();
    fs::write(stage.join("etc/passwd"), b"dirt:x:0:0:dirt:/:/bin/false\n").unwrap();
    fs::write(stage.join("etc/group"), b"dirt:x:0:\n").unwrap();
    let meta = stage.join("meta");
    seed_record(&meta, record);
    let captured = record.captured();
    let time = successful(Command::new("date").args([
        "-u",
        "-d",
        &format!("@{}.{:09}", captured.seconds, captured.nanoseconds),
        "+%Y-%m-%d %H:%M:%S.%N",
    ]));
    let time = String::from_utf8(time.stdout).unwrap();
    let backup = |role, host| {
        normalize_seed(&stage);
        let mut command = Command::new("unshare");
        if fs::metadata(&stage).unwrap().uid() != 0 {
            command.arg("--map-root-user");
        }
        successful(
            command
                .env("TZ", "UTC")
                .env("TMPDIR", "/tmp")
                .args([
                    "--mount",
                    "--propagation",
                    "private",
                    "--",
                    "/bin/sh",
                    "-eu",
                    "-c",
                    r#"mount -in --bind "$2" "$1/repo"
mount -in --bind /dev/null "$1/dev/null"
jail=$1
shift 2
exec /usr/sbin/chroot "$jail" /restic --no-cache -r /repo -p /password backup "$@" /data /meta"#,
                    "sh",
                ])
                .arg(&stage)
                .arg(lab.root.join("repository"))
                .args(["--time", time.trim(), "--tag", &tags(role), "--host", host]),
        );
        for name in ["data", "meta"] {
            fs::set_permissions(stage.join(name), Permissions::from_mode(0o700)).unwrap();
        }
    };
    backup("record", "dirt-00000000000000000000000000000001");
    let StoredPart::Bundle(bundle) = filesystem(manifest, None).store(PartForm::Bundle) else {
        panic!("expected bundle");
    };
    fs::write(meta.join("filesystem"), bundle).unwrap();
    fs::write(meta.join("README"), b"synthetic fixture").unwrap();
    let EntryKind::RegularFile { digest, .. } = &manifest.entries()[0].kind else {
        panic!("fixture file");
    };
    let (_, hex) = digest_parts(&digest.0).unwrap();
    let shard = stage.join("data").join(&hex[..2]);
    fs::create_dir(&shard).unwrap();
    fs::write(shard.join(hex), bytes).unwrap();
    backup("complete", "dirt-00000000000000000000000000000002");
    fs::set_permissions(shard, Permissions::from_mode(0o700)).unwrap();
}

#[test]
#[ignore = "requires DIRT_TEST_RESTIC"]
fn deduplication_and_default_shared_store_retention() {
    let lab = Lab::new();
    let adapter = lab.adapter(&lab.restic);
    let source = lab.root.join("source");
    fs::create_dir(&source).unwrap();
    let mut unchanged = vec![0; 4 * 1024 * 1024];
    dirt_platform::random_bytes(&mut unchanged).unwrap();
    fs::write(source.join("large"), &unchanged).unwrap();
    let manifest = |small: &[u8]| {
        fs::write(source.join("small"), small).unwrap();
        let mut builder = ManifestBuilder::default();
        for (name, payload) in [("large", unchanged.as_slice()), ("small", small)] {
            builder.push(Entry {
                path: EntryPath::new(vec![name.as_bytes().to_vec()]).unwrap(),
                kind: regular(payload),
                metadata: EntryMetadata::default(),
            });
        }
        builder.build().unwrap()
    };
    let first = manifest(b"first contents");
    let first_record = record(&first);
    let initial = adapter
        .publish_capture(
            &scanned(&source).spool,
            &first_record,
            &filesystem(&first, None),
            None,
        )
        .unwrap()
        .value;
    let second = manifest(b"second contents");
    let next = CaptureRecord::try_new(
        "00000000-0000-4000-8000-000000000010".parse().unwrap(),
        first_record.dataset(),
        captured(),
        vec![first_record.id()],
        full_state_digest(&second, HashAlgorithm::Sha256).unwrap(),
        filesystem(&second, None).digest(HashAlgorithm::Sha256),
    )
    .unwrap();
    let added = adapter
        .publish_capture(
            &scanned(&source).spool,
            &next,
            &filesystem(&second, None),
            None,
        )
        .unwrap()
        .value;
    let header = |id: &SnapshotId| {
        String::from_utf8(lab.run(&["cat", "snapshot", id.as_str()]).stdout).unwrap()
    };
    let first = header(&initial.complete);
    let second = header(&added.complete);
    assert!(!second.contains(initial.complete.as_str()));
    assert!(!second.contains(r#""parent""#));
    let packed = |header: &str| {
        header
            .split_once("\"data_added_packed\":")
            .unwrap()
            .1
            .trim_start()
            .split(|ch: char| !ch.is_ascii_digit())
            .next()
            .unwrap()
            .parse::<usize>()
            .unwrap()
    };
    let marker_size = packed(&header(&added.record));
    eprintln!(
        "dedup fixture: initial complete {} packed bytes; changed complete {} packed bytes; changed record {} packed bytes",
        packed(&first),
        packed(&second),
        marker_size
    );
    assert!(packed(&first) >= unchanged.len());
    assert!(packed(&second) < 64 * 1024);
    fs::write(lab.root.join("foreign"), b"unrelated fixture").unwrap();
    lab.run(&["backup", "--host", "fixture-foreign", "foreign"]);
    lab.run(&["forget", "--keep-last", "1"]);
    for id in [
        &initial.complete,
        &initial.record,
        &added.complete,
        &added.record,
    ] {
        assert!(
            !lab.run(&["snapshots", "--json", id.as_str()])
                .stdout
                .eq(b"[]\n")
        );
    }
    assert_eq!(adapter.list_records(None).unwrap().value.len(), 2);
}

fn random_credential_text() -> String {
    use std::{fmt::Write as _, io::Read as _};
    let mut bytes = Vec::with_capacity(32);
    fs::File::open("/dev/urandom")
        .unwrap()
        .take(32)
        .read_to_end(&mut bytes)
        .unwrap();
    assert_eq!(bytes.len(), 32);
    let mut text = String::new();
    for byte in bytes {
        write!(text, "{byte:02x}").unwrap();
    }
    text
}

#[test]
#[ignore = "requires DIRT_TEST_RESTIC"]
fn initializes_and_enrolls_neutral_installation_keys() {
    let lab = Lab::new();
    let local = lab.root.join("new-repository");
    let bootstrap = lab.root.join("password");
    let temporary_file = successful(
        Command::new("mktemp")
            .arg("--")
            .arg(lab.root.join("installation-XXXXXXXX")),
    );
    let next = PathBuf::from(OsStr::from_bytes(
        temporary_file.stdout.strip_suffix(b"\n").unwrap(),
    ));
    fs::write(&next, random_credential_text()).unwrap();
    let adapter = |password: &Path, location: &Path| {
        Repository::new(
            &lab.restic,
            Location::Local(location.to_owned()),
            PasswordSource::File(password.to_owned()),
            &lab.root,
            &lab.root.join("published"),
        )
        .unwrap()
    };
    let key_path = lab.root.join("installation-id");
    let result = adapter(&bootstrap, &local)
        .init(&next, &key_path)
        .unwrap()
        .value;
    assert!(result.non_neutral_keys.is_empty());
    assert_eq!(
        fs::read_to_string(key_path).unwrap().trim(),
        result.installation_key.as_str()
    );
    assert!(
        adapter(&next, &local)
            .key_warnings()
            .unwrap()
            .value
            .is_empty()
    );
    assert!(matches!(
        adapter(&bootstrap, &local)
            .key_warnings()
            .unwrap_err()
            .error,
        Error::Restic {
            exit: Exit::WrongPassword,
            ..
        }
    ));
    let result = lab
        .adapter(&lab.restic)
        .enroll(&next, &lab.root.join("enrolled-id"))
        .unwrap()
        .value;
    assert_eq!(result.non_neutral_keys.len(), 1);
    assert!(
        adapter(&next, &lab.root.join("repository"))
            .key_warnings()
            .unwrap()
            .value
            .contains(&result.non_neutral_keys[0])
    );
    assert!(
        lab.adapter(&lab.restic)
            .key_warnings()
            .unwrap()
            .value
            .contains(&result.non_neutral_keys[0])
    );
}

#[test]
#[ignore = "requires DIRT_TEST_RESTIC"]
fn old_layout_returns_a_typed_error() {
    let lab = Lab::new();
    fs::write(lab.root.join("legacy"), b"synthetic level-1 fixture").unwrap();
    lab.run(&["backup", "--tag", "dirt-v1,dirt-role=record", "legacy"]);
    assert!(matches!(
        lab.adapter(&lab.restic)
            .list_records(None)
            .unwrap_err()
            .error,
        Error::UnsupportedLayout(_)
    ));
}

#[test]
#[ignore = "requires DIRT_TEST_RESTIC and ext4 scratch"]
fn sparse_zero_runs_survive_blob_restore_and_materialization() {
    let lab = Lab::new();
    let source = lab.root.join("source");
    fs::create_dir(&source).unwrap();
    let mut contents = vec![0; 4 * 1024 * 1024];
    contents[..5].copy_from_slice(b"begin");
    let end = contents.len();
    contents[end - 3..].copy_from_slice(b"end");
    let path = source.join("zero-run");
    fs::write(&path, &contents).unwrap();
    let mut builder = ManifestBuilder::default();
    builder.push(Entry {
        path: EntryPath::new(vec![b"zero-run".to_vec()]).unwrap(),
        kind: regular(&contents),
        metadata: EntryMetadata::default(),
    });
    let manifest = builder.build().unwrap();
    let capture = record(&manifest);
    let adapter = lab.adapter(&lab.restic);
    adapter
        .publish_capture(
            &scanned(&source).spool,
            &capture,
            &filesystem(&manifest, None),
            None,
        )
        .unwrap();
    let destination = lab.root.join("destination");
    assert_legacy_tree_match(
        &adapter
            .restore_capture(capture.id(), &destination)
            .unwrap()
            .value,
    );
    let restored = destination.join("zero-run");
    assert_eq!(fs::read(&restored).unwrap(), contents);
    let original_blocks = fs::metadata(&path).unwrap().blocks();
    let restored_blocks = fs::metadata(&restored).unwrap().blocks();
    eprintln!(
        "sparse fixture: {} logical bytes, {} source blocks and {} restored blocks (512-byte units)",
        contents.len(),
        original_blocks,
        restored_blocks
    );
    assert!(restored_blocks < original_blocks / 2);
}

fn scanner_fixture(source: &Path) -> Vec<u8> {
    use std::os::unix::fs::FileExt;
    let dir = source.join("readonly");
    fs::create_dir_all(&dir).unwrap();
    let raw = OsStr::from_bytes(b"file-\xff");
    let file = dir.join(raw);
    fs::write(&file, b"the synthetic capture payload").unwrap();
    let uid = fs::metadata(&file).unwrap().uid();
    dirt_platform::set_xattr(&file, b"user.fixture", b"x\0\xff").unwrap();
    dirt_platform::set_xattr(&dir, b"user.fixture", b"directory").unwrap();
    let acl = named_acl(uid, 4, 4, 0);
    dirt_platform::set_xattr(&file, b"system.posix_acl_access", &acl).unwrap();
    fs::set_permissions(&file, Permissions::from_mode(0o440)).unwrap();
    fs::hard_link(&file, source.join("alias")).unwrap();
    fs::write(source.join("empty"), []).unwrap();
    let sparse = fs::File::create_new(source.join("sparse")).unwrap();
    sparse.set_len(4 * 1024 * 1024).unwrap();
    sparse.write_all_at(b"synthetic", 2 * 1024 * 1024).unwrap();
    sparse.write_all_at(&[0; 4096], 3 * 1024 * 1024).unwrap();
    sparse.sync_all().unwrap();
    fs::File::create(source.join("all-hole"))
        .unwrap()
        .set_len(64 * 1024)
        .unwrap();
    symlink(raw, dir.join("link")).unwrap();
    fs::set_permissions(&dir, Permissions::from_mode(0o500)).unwrap();
    let fifo = source.join("fifo");
    successful(Command::new("mkfifo").arg(&fifo));
    let fifo_acl = named_acl(12345, 4, 4, 0);
    dirt_platform::set_xattr(&fifo, b"system.posix_acl_access", &fifo_acl).unwrap();
    let time = Timestamp {
        seconds: 1_600_000_003,
        nanoseconds: 456_789_123,
    };
    for path in [
        &dir,
        &file,
        &dir.join("link"),
        &source.join("empty"),
        &source.join("sparse"),
        &fifo,
    ] {
        dirt_platform::set_mtime(path, time).unwrap();
    }
    acl
}

#[test]
#[ignore = "requires DIRT_TEST_RESTIC and ext4 scratch"]
fn scanner_store_publish_restore_and_rescan_agree() {
    use dirt_core::capture::validate_capture;
    use dirt_restic::tree::{PlatformXattrs, verify};

    let lab = Lab::new();
    let source = lab.root.join("source");
    let acl = scanner_fixture(&source);
    let raw = OsStr::from_bytes(b"file-\xff");
    let capture = scanned(&source);
    assert_eq!(capture.report.attempts.len(), 1);
    let dataset = DatasetId::from_random_bytes([2; 16]);
    let (record, filesystem, capture_part) = capture.metadata(dataset, vec![]).unwrap();
    let capture_part = Part::from_sections(
        PartKind::Capture,
        [
            ("extra-evidence", "future 1\nfixture résumé\n"),
            ("provenance", capture_part.section("provenance").unwrap()),
        ],
    )
    .unwrap();
    let record = record.with_capture(capture_part.digest(HashAlgorithm::Sha256));
    assert_eq!(record.captured(), capture.start.captured());
    validate_capture(&record, &filesystem, Some(&capture_part)).unwrap();
    let store = dirt_store::Store::new(lab.root.join("store"), HashAlgorithm::Sha256);
    store
        .put_capture(&record, &filesystem, Some(&capture_part))
        .unwrap();
    let stored = store.get_capture(record.id()).unwrap();
    assert_eq!(stored.record, record);
    assert_eq!(stored.metadata.manifest, capture.manifest);
    assert_eq!(
        stored.metadata.observations.as_ref(),
        Some(&capture.observations)
    );
    assert_eq!(
        stored.metadata.provenance.as_ref(),
        Some(&capture.provenance)
    );

    // Publish with the original source path absent.
    fs::rename(&source, lab.root.join("unavailable-source")).unwrap();
    let adapter = lab.adapter(&lab.restic);
    let locators = adapter
        .publish_capture(
            &capture.spool,
            &stored.record,
            &stored.filesystem,
            stored.capture.as_ref(),
        )
        .unwrap()
        .value;
    assert_eq!(
        adapter.read_metadata(record.id()).unwrap().value,
        (record.clone(), filesystem, Some(capture_part))
    );
    let complete = locators.complete.as_str();
    let names = String::from_utf8(lab.run(&["ls", "--json", complete]).stdout).unwrap();
    for name in ["record", "record.digest", "filesystem", "capture", "README"] {
        assert!(names.contains(&format!("\"path\":\"/meta/{name}\"")));
    }
    run_recovery(&lab, complete, &lab.root.join("script-restore"));
    assert!(
        verify(
            &lab.root.join("script-restore"),
            &capture.manifest,
            &PlatformXattrs
        )
        .unwrap()
        .is_match()
    );
    let destination = lab.root.join("fresh-destination");
    assert!(!destination.exists());
    assert!(
        adapter
            .restore_capture(record.id(), &destination)
            .unwrap()
            .value
            .is_match()
    );
    assert!(
        verify(&destination, &capture.manifest, &PlatformXattrs)
            .unwrap()
            .is_match()
    );
    let restored = scanned(&destination);
    assert_eq!(
        full_state_digest(&restored.manifest, HashAlgorithm::Sha256).unwrap(),
        *record.state()
    );
    assert_eq!(
        observed_metadata(&destination.join("readonly").join(raw))
            .xattrs
            .unwrap()[b"system.posix_acl_access".as_slice()],
        acl
    );
}

fn require_or_skip(requirement: &str, reason: &str) {
    let required = std::env::var("DIRT_TEST_REQUIRE").unwrap_or_default();
    assert!(
        !required.split(',').any(|item| item == requirement),
        "required {requirement}: {reason}"
    );
    eprintln!("skipped {reason}");
}

fn assert_legacy_tree_match(report: &dirt_backend::FidelityReport) {
    use dirt_backend::verify_tree::{Difference, Field};
    assert!(
        report.tree_checked && report.differences.is_empty(),
        "{report:?}"
    );
    assert_eq!(
        report.unverified,
        [Difference {
            path: EntryPath::root(),
            field: Field::RootMetadata
        }]
    );
}
