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
    }

    fn sample(&self) -> (PathBuf, Manifest, CaptureRecord, Observations) {
        let src = self.root.join("source");
        fs::create_dir(&src).unwrap();
        fs::create_dir(src.join("empty")).unwrap();
        let raw_file = OsStr::from_bytes(b"raw-%\xff");
        fs::write(src.join(raw_file), b"file\r\n").unwrap();
        fs::hard_link(src.join(raw_file), src.join("hardlink")).unwrap();
        fs::set_permissions(src.join(raw_file), Permissions::from_mode(0o640)).unwrap();
        symlink(raw_file, src.join("symlink")).unwrap();
        let mut builder = ManifestBuilder::default();
        for (name, kind) in [
            (OsStr::new("empty"), EntryKind::Directory),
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
                path: EntryPath::new(vec![name.as_bytes().to_vec()]).unwrap(),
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
                    hardlink_group: meta.is_file().then(|| HardlinkGroup(b"pair".to_vec())),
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

fn record(manifest: &Manifest) -> CaptureRecord {
    let (id, dataset) = ids();
    CaptureRecord::try_new(
        id,
        dataset,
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
    assert!(!listing.contains(r#""parent":"#));
    assert_eq!(
        adapter.list_records(Some(record.dataset())).unwrap().value,
        std::slice::from_ref(&record)
    );
    let destination = lab.root.join("destination");
    fs::create_dir(&destination).unwrap();
    adapter.restore_capture(record.id(), &destination).unwrap();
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
    let err = adapter
        .restore_capture(record.id(), &destination)
        .unwrap_err();
    let Error::Tree { report, .. } = err.error else {
        panic!("expected tree mismatch: {err}")
    };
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
    assert!(!destination.exists());
}
