use std::{
    ffi::OsStr,
    fmt::Write as _,
    io::Seek as _,
    num::NonZeroU16,
    os::{
        fd::AsRawFd as _,
        unix::{
            ffi::OsStrExt as _,
            fs::{FileTypeExt as _, MetadataExt as _, symlink},
            net::UnixListener,
        },
    },
};

use dirt_backend::{
    fidelity::{CoverageIssue, Fidelity, IntegrityIssue},
    verify_tree::{self, Field, PlatformXattrs, Report, TreeIssue, Verification},
};
use dirt_core::{
    encoding::decode_manifest,
    manifest::EntryPath,
    part::Part,
    provenance::{Consistency, DeclaredLimit, Provenance, Provider},
    state::full_state_digest,
};

use super::*;
use dirt_restic::{PublicationTokens, SnapshotId};

struct NativePair {
    complete: Option<String>,
    marker: Option<String>,
}

trait Backend {
    fn attach<'a>(&'a self, id: RepositoryId, destinations: &mut TestBindings<'a>);

    fn restore(
        &self,
        local: &Local<'_>,
        record: &CaptureRecord,
        path: &Path,
    ) -> Result<Report, Error> {
        self.restore_to(local, record, destination(), path)
    }

    fn restore_to(
        &self,
        local: &Local<'_>,
        record: &CaptureRecord,
        repository: RepositoryId,
        path: &Path,
    ) -> Result<Report, Error>;

    fn restore_native(&self, record: &CaptureRecord, path: &Path) -> Result<Report, Box<Report>> {
        self.restore_native_with_allocation(record, path, SparsePolicy::Preserve)
    }

    fn restore_native_with_allocation(
        &self,
        record: &CaptureRecord,
        path: &Path,
        policy: SparsePolicy,
    ) -> Result<Report, Box<Report>>;
    fn damage_blob(&self, lab: &Lab, publication: &Publication, payload: &[u8]);

    fn native_pair(&self, local: &Local<'_>, record: &CaptureRecord) -> NativePair;

    fn verify_index(&self, _: &Lab, _: &Local<'_>) {}

    fn records(&self, dataset: Option<DatasetId>) -> Vec<CaptureRecord>;
    fn catalog(&self, dataset: DatasetId) -> Catalog;
    fn lose_complete(&self, lab: &Lab, record: &CaptureRecord, publication: Publication);
    fn foreign(&self, lab: &Lab) -> String;
    fn authorize_cleanup(
        &self,
        lab: &Lab,
        local: &Local<'_>,
        entry: &RecoveryEntry,
        again: &RecoveryEntry,
        foreign: &str,
    );
}

struct Fixture {
    name: &'static str,
    init: fn(&Lab) -> Box<dyn Backend>,
    reopen: fn(&Lab) -> Box<dyn Backend>,
    before_native: &'static [&'static str],
    after_native: &'static [&'static str],
    orphan_phase: &'static str,
    accepts_empty: bool,
    journals_missing_pair: bool,
}

impl Fixture {
    fn crash(&self, lab: &Lab, operation: &str, point: &str) {
        lab.crash(&format!("{}:{operation}", self.name), point);
    }
}

const GIT: Fixture = Fixture {
    name: "git",
    init: |lab| Box::new(dirt_git::Repository::init(&lab.0.join("main.git")).unwrap()),
    reopen: |lab| Box::new(dirt_git::Repository::open(&lab.0.join("main.git")).unwrap()),
    before_native: &[
        "intent",
        "git-before-blob",
        "git-after-blob",
        "git-native-complete",
        "git-complete",
        "git-before-capture-ref",
        "git-capture-ref-prepared",
    ],
    after_native: &[
        "git-after-capture-ref",
        "git-capture-ref",
        "verified",
        "git-before-record-ref",
        "git-record-ref-prepared",
        "git-after-record-ref",
        "git-record",
        "git-index-write",
        "git-index-sync",
        "git-index-rename",
        "indexed",
    ],
    orphan_phase: "git-after-capture-ref",
    accepts_empty: false,
    journals_missing_pair: true,
};

const RESTIC: Fixture = Fixture {
    name: "restic",
    init: |lab| Box::new(lab.new_restic()),
    reopen: |lab| Box::new(lab.restic()),
    before_native: &["intent"],
    after_native: &[
        "native-complete",
        "complete",
        "verified",
        "native-pending-record",
        "native-record",
        "record",
        "index-write",
        "index-sync",
        "index-rename",
        "native-index",
        "indexed",
    ],
    orphan_phase: "native-complete",
    accepts_empty: true,
    journals_missing_pair: false,
};

const FIXTURES: &[Fixture] = &[GIT, RESTIC];

impl Backend for dirt_git::Repository {
    fn attach<'a>(&'a self, id: RepositoryId, destinations: &mut TestBindings<'a>) {
        destinations.insert(
            id,
            Box::new(GitDestination {
                repository: self,
                remotes: BTreeMap::new(),
            }),
        );
    }

    fn restore_to(
        &self,
        local: &Local<'_>,
        record: &CaptureRecord,
        repository: RepositoryId,
        path: &Path,
    ) -> Result<Report, Error> {
        local.restore_from_repository(
            record.dataset(),
            record.id(),
            repository,
            path,
            RestorePolicy::NoReplace,
            &OsRandom,
        )
    }

    fn restore_native_with_allocation(
        &self,
        record: &CaptureRecord,
        path: &Path,
        policy: SparsePolicy,
    ) -> Result<Report, Box<Report>> {
        self.restore_capture_with_allocation(record.dataset(), record.id(), path, policy)
            .map_err(|error| Box::new(error.fidelity_report()))
    }

    fn damage_blob(&self, _: &Lab, publication: &Publication, _: &[u8]) {
        let tree = successful(
            Command::new("/usr/bin/git")
                .arg("--git-dir")
                .arg(self.path())
                .args(["ls-tree", "-r", publication.complete.as_str(), "data"]),
        );
        let (header, _) = tree.trim_end().split_once('\t').unwrap();
        let oid = header.split_whitespace().last().unwrap();
        let (shard, rest) = oid.split_at(2);
        damage(self.path().join("objects").join(shard).join(rest));
    }

    fn native_pair(&self, _: &Local<'_>, record: &CaptureRecord) -> NativePair {
        let pair = self.capture_refs(record.dataset(), record.id()).unwrap();
        NativePair {
            complete: pair.complete.map(|oid| oid.as_str().to_owned()),
            marker: pair.record.map(|oid| oid.as_str().to_owned()),
        }
    }

    fn records(&self, dataset: Option<DatasetId>) -> Vec<CaptureRecord> {
        self.list_records(dataset).unwrap()
    }

    fn catalog(&self, dataset: DatasetId) -> Catalog {
        self.rebuild_catalog(dataset).unwrap()
    }

    fn lose_complete(&self, _: &Lab, record: &CaptureRecord, publication: Publication) {
        let locators = publication;
        successful(
            Command::new("/usr/bin/git")
                .arg("--git-dir")
                .arg(self.path())
                .args(["update-ref", "-d"])
                .arg(format!(
                    "refs/dirt/datasets/{}/captures/{}",
                    record.dataset(),
                    record.id()
                ))
                .arg(locators.complete.as_str()),
        );
        let missing = self.missing_pairs().unwrap();
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0].capture, record.id());
        assert_eq!(missing[0].dataset, record.dataset());
        assert_eq!(
            missing[0].record.as_ref().map(dirt_git::Oid::as_str),
            Some(locators.record.as_str())
        );
        assert!(missing[0].complete.is_none());
    }

    fn foreign(&self, _: &Lab) -> String {
        String::from_utf8(add_foreign_ref(self)).unwrap()
    }

    fn authorize_cleanup(
        &self,
        _: &Lab,
        local: &Local<'_>,
        entry: &RecoveryEntry,
        again: &RecoveryEntry,
        foreign: &str,
    ) {
        let (RecoveryAction::Orphan(oid), RecoveryAction::Orphan(reported)) =
            (&entry.action, &again.action)
        else {
            panic!("{entry:?}, {again:?}")
        };
        assert_eq!(oid, reported);
        let unauthorized = NativeLocator::parse(foreign.trim()).unwrap();
        assert!(matches!(
            local.cleanup_orphan(entry.operation, &unauthorized),
            Err(Error::Backend(error)) if error.kind == ErrorKind::Unauthorized
        ));
        local.cleanup_orphan(entry.operation, oid).unwrap();
        assert!(self.missing_pairs().unwrap().is_empty());
        assert_eq!(
            fs::read_to_string(self.path().join("refs/heads/foreign")).unwrap(),
            foreign
        );
    }
}

impl Backend for Repository {
    fn attach<'a>(&'a self, id: RepositoryId, destinations: &mut TestBindings<'a>) {
        destinations.insert(id, Box::new(self));
    }

    fn restore_to(
        &self,
        local: &Local<'_>,
        record: &CaptureRecord,
        repository: RepositoryId,
        path: &Path,
    ) -> Result<Report, Error> {
        local.restore_from_repository(
            record.dataset(),
            record.id(),
            repository,
            path,
            RestorePolicy::NoReplace,
            &OsRandom,
        )
    }

    fn restore_native_with_allocation(
        &self,
        record: &CaptureRecord,
        path: &Path,
        policy: SparsePolicy,
    ) -> Result<Report, Box<Report>> {
        self.restore_capture_with_allocation(record.id(), path, policy)
            .map(|operation| operation.value)
            .map_err(|error| Box::new(error.fidelity_report()))
    }

    fn damage_blob(&self, lab: &Lab, _: &Publication, payload: &[u8]) {
        let mut hash = HASH.hasher(1);
        hash.update(payload);
        let digest = hash.finalize().to_string();
        let (_, hex) = digest.split_once(':').unwrap();
        // Mutate the encrypted blob at the index's offset. Other payload or
        // metadata blobs can share the same native data pack.
        successful(
            Command::new("python3")
                .current_dir(&lab.0)
                .arg("-c")
                .arg(
                    r#"
import json
import os
from pathlib import Path
import stat
import subprocess
import sys

restic = [os.environ["DIRT_TEST_RESTIC"], "--no-cache", "--repo", "repo",
          "--password-file", "password"]
matches = set()
for index in subprocess.check_output(restic + ["list", "index"], text=True).splitlines():
    data = json.loads(subprocess.check_output(restic + ["cat", "index", index]))
    for pack in data["packs"]:
        for blob in pack["blobs"]:
            if blob["id"] == sys.argv[1] and blob["type"] == "data":
                matches.add((pack["id"], blob["offset"]))
if not matches:
    raise SystemExit("payload blob absent from native indexes")
for pack, offset in matches:
    path = Path("repo", "data", pack[:2], pack)
    mode = stat.S_IMODE(path.stat().st_mode)
    path.chmod(mode | stat.S_IWUSR)
    try:
        with path.open("r+b") as stream:
            stream.seek(offset)
            value = stream.read(1)
            if not value:
                raise SystemExit("payload blob outside native pack")
            stream.seek(offset)
            stream.write(bytes([value[0] ^ 255]))
    finally:
        path.chmod(mode)
"#,
                )
                .arg(hex),
        );
    }

    fn native_pair(&self, local: &Local<'_>, record: &CaptureRecord) -> NativePair {
        let log = Journal::lock(&local.root).unwrap().read().unwrap();
        let (repository, tokens) = log
            .operations
            .values()
            .find_map(|op| {
                if op.capture == record.id()
                    && let Intent::Publish { recovery, .. } = &op.intent
                {
                    assert_eq!(recovery.adapter(), "restic");
                    let fields: Vec<_> = recovery.text().split(' ').collect();
                    let [repository, complete, marker] = fields.as_slice() else {
                        panic!("invalid Restic fixture payload")
                    };
                    return Some((
                        SnapshotId::parse(repository).unwrap(),
                        PublicationTokens::parse(complete, marker).unwrap(),
                    ));
                }
                None
            })
            .unwrap();
        let (complete, marker) = self
            .transaction_snapshots(&repository, record.id(), record.dataset(), &tokens)
            .unwrap()
            .value;
        NativePair {
            complete: complete.map(|id| id.as_str().to_owned()),
            marker: marker.map(|id| id.as_str().to_owned()),
        }
    }

    fn verify_index(&self, lab: &Lab, local: &Local<'_>) {
        verify_destination_indexes(lab, local, self);
    }

    fn records(&self, dataset: Option<DatasetId>) -> Vec<CaptureRecord> {
        self.list_records(dataset).unwrap().value
    }

    fn catalog(&self, dataset: DatasetId) -> Catalog {
        self.rebuild_catalog(dataset).unwrap().value
    }

    fn lose_complete(&self, lab: &Lab, _: &CaptureRecord, publication: Publication) {
        let locators = publication;
        successful(
            lab.native_restic()
                .args(["forget", locators.complete.as_str()]),
        );
    }

    fn foreign(&self, lab: &Lab) -> String {
        successful(
            lab.native_restic()
                .args(["backup", "--tag", "conformance-foreign", "source"]),
        );
        foreign_snapshots(lab)
    }

    fn authorize_cleanup(
        &self,
        lab: &Lab,
        local: &Local<'_>,
        entry: &RecoveryEntry,
        again: &RecoveryEntry,
        foreign: &str,
    ) {
        let (RecoveryAction::Orphan(snapshot), RecoveryAction::Orphan(reported)) =
            (&entry.action, &again.action)
        else {
            panic!("{entry:?}, {again:?}")
        };
        assert_eq!(snapshot, reported);
        let id = foreign
            .split_once("\"id\":\"")
            .unwrap()
            .1
            .split_once('"')
            .unwrap()
            .0;
        let unauthorized = NativeLocator::parse(id).unwrap();
        assert!(matches!(
            local.cleanup_orphan(entry.operation, &unauthorized),
            Err(Error::Backend(error)) if error.kind == ErrorKind::Unauthorized
        ));
        local.cleanup_orphan(entry.operation, snapshot).unwrap();
        assert_eq!(foreign_snapshots(lab), foreign);
    }
}

fn second() -> RepositoryId {
    RepositoryId::from_random_bytes([3; 16])
}

fn other_dataset() -> DatasetId {
    DatasetId::from_random_bytes([4; 16])
}

fn open<'a>(
    lab: &Lab,
    backends: impl IntoIterator<Item = (RepositoryId, &'a dyn Backend)>,
) -> Local<'a> {
    let mut destinations = TestBindings::default();
    for (id, backend) in backends {
        backend.attach(id, &mut destinations);
    }
    Local::open(&lab.0.join("state"), destinations, ORPHANS)
        .unwrap()
        .0
}

pub(super) fn child(lab: &Lab, kind: &str, operation: &str) {
    let fixture = FIXTURES
        .iter()
        .find(|fixture| fixture.name == kind)
        .unwrap();
    let backend = (fixture.reopen)(lab);
    let local = open(lab, [(destination(), backend.as_ref())]);
    let id = fs::read_to_string(lab.0.join("capture-id"))
        .unwrap()
        .parse()
        .unwrap();
    if operation == "cancel" {
        local.cancel_capture(id).unwrap();
        return;
    }
    let record = local.read_capture(id).unwrap().record;
    match operation {
        "publish" => {
            local.publish_to(id, destination(), &OsRandom).unwrap();
        }
        "preserve-root" => {
            local
                .restore_from_repository(
                    record.dataset(),
                    id,
                    destination(),
                    &lab.0.join("restored"),
                    RestorePolicy::PreserveEmptyRoot,
                    &OsRandom,
                )
                .unwrap();
        }
        "restore" => {
            let path = lab.0.join("restored");
            if fixture.accepts_empty && path.is_dir() {
                local
                    .restore_from_repository(
                        record.dataset(),
                        id,
                        destination(),
                        &path,
                        RestorePolicy::ReplaceEmpty,
                        &OsRandom,
                    )
                    .unwrap();
            } else {
                backend.restore(&local, &record, &path).unwrap();
            }
        }
        _ => panic!("unknown conformance operation {operation}"),
    }
}

fn select(lab: &Lab, record: &CaptureRecord) {
    fs::write(lab.0.join("capture-id"), record.id().to_string()).unwrap();
}

fn status(local: &Local<'_>, record: &CaptureRecord, id: RepositoryId) -> PublicationStatus {
    local.publication_status(record.id(), id).unwrap()
}

fn populated_source(lab: &Lab) {
    let source = lab.0.join("source");
    fs::create_dir(source.join("empty")).unwrap();
    fs::set_permissions(source.join("empty"), fs::Permissions::from_mode(0o750)).unwrap();
    fs::create_dir_all(source.join("nested/.git")).unwrap();
    fs::write(source.join("nested/.git/config"), b"opaque fixture bytes\n").unwrap();
    fs::write(source.join(OsStr::from_bytes(b"raw-\xff")), [0, 128, 255]).unwrap();
    fs::hard_link(source.join("file"), source.join("hardlink")).unwrap();
    symlink("file", source.join("symlink")).unwrap();
    fs::set_permissions(source.join("file"), fs::Permissions::from_mode(0o640)).unwrap();
    dirt_platform::set_xattr(&source.join("file"), b"user.fixture", b"\xff\0value").unwrap();
    successful(
        Command::new("/usr/bin/mkfifo")
            .args(["-m", "620"])
            .arg(source.join("fifo")),
    );
    let mut sparse = File::create(source.join("sparse")).unwrap();
    sparse.write_all(b"start").unwrap();
    sparse.seek(io::SeekFrom::Start(16 * 1024 * 1024)).unwrap();
    sparse.write_all(b"end").unwrap();
}

fn verify_tree(local: &Local<'_>, record: &CaptureRecord, path: &Path) {
    let stored = local.read_capture(record.id()).unwrap();
    assert_eq!(&stored.record, record);
    let report = verify_tree::verify(path, &stored.metadata.manifest, &PlatformXattrs).unwrap();
    assert!(report.is_match(), "{report:?}");
}

fn round_trip(fixture: &Fixture) {
    let lab = Lab::new();
    let other = Lab::new();
    let primary = (fixture.init)(&lab);
    let secondary = (fixture.init)(&other);
    let local = open(
        &lab,
        [
            (destination(), primary.as_ref()),
            (second(), secondary.as_ref()),
        ],
    );

    populated_source(&lab);
    let record = lab.capture(&local);
    let independent = local
        .capture(
            other_dataset(),
            &other.0.join("source"),
            &OsRandom,
            acquisition(&LinuxLive, &OsClock, &mut OsNameResolver::default()),
        )
        .unwrap();
    assert_eq!(
        status(&local, &record, destination()),
        PublicationStatus::Failed
    );
    let first = local
        .publish_to(record.id(), destination(), &OsRandom)
        .unwrap();
    assert_eq!(
        status(&local, &record, destination()),
        PublicationStatus::Available
    );
    assert_eq!(status(&local, &record, second()), PublicationStatus::Failed);
    local.publish_to(record.id(), second(), &OsRandom).unwrap();
    local
        .publish_to(independent.id(), destination(), &OsRandom)
        .unwrap();
    assert_eq!(
        status(&local, &independent, second()),
        PublicationStatus::Failed
    );
    assert_eq!(primary.records(Some(dataset())), vec![record.clone()]);
    assert_eq!(
        primary.records(Some(other_dataset())),
        vec![independent.clone()]
    );
    assert_eq!(secondary.records(None), vec![record.clone()]);

    let output = lab.0.join("output");
    assert!(
        primary
            .restore(&local, &record, &output)
            .unwrap()
            .is_match()
    );
    verify_tree(&local, &record, &output);
    assert!(
        matches!(primary.restore(&local, &record, &output), Err(Error::DestinationOccupied(path)) if path == output)
    );
    verify_tree(&local, &record, &output);

    primary.lose_complete(&lab, &record, first);
    assert_eq!(
        status(&local, &record, destination()),
        PublicationStatus::Partial
    );
    assert_eq!(
        status(&local, &record, second()),
        PublicationStatus::Available
    );
    assert_eq!(
        status(&local, &independent, destination()),
        PublicationStatus::Available
    );
    assert_eq!(
        primary.catalog(dataset()).record(record.id()),
        Some(&record)
    );
    assert_eq!(
        primary.catalog(other_dataset()).record(independent.id()),
        Some(&independent)
    );
    assert_missing_restore(fixture, &lab, primary.as_ref(), &local, &record);
    let fresh = Lab::new();
    let from_repository = open(&fresh, [(second(), secondary.as_ref())]);
    let surviving = lab.0.join("surviving-copy");
    assert!(
        secondary
            .restore_to(&from_repository, &record, second(), &surviving)
            .unwrap()
            .is_match()
    );
    verify_tree(&local, &record, &surviving);
    durable::remove_stage(&local.catalog_storage.store().payload_dir(record.id())).unwrap();
    local.rebuild().unwrap();
    assert_eq!(
        local.catalog(dataset()).unwrap().record(record.id()),
        Some(&record)
    );
    assert!(local.read_capture(record.id()).is_err());
    recover_clean(&local, &lab);
    recover_clean(&from_repository, &fresh);
}

fn assert_missing_restore(
    fixture: &Fixture,
    lab: &Lab,
    backend: &dyn Backend,
    local: &Local<'_>,
    record: &CaptureRecord,
) {
    let absent = lab.0.join("missing-pair-output");
    assert!(backend.restore(local, record, &absent).is_err());
    assert!(!absent.exists());
    let recovery = recover_after_inherited_lock(local, RESUME);
    if fixture.journals_missing_pair {
        let [entry] = recovery.operations.as_slice() else {
            panic!("{recovery:?}")
        };
        assert_eq!(entry.capture, record.id());
        assert!(matches!(entry.action, RecoveryAction::RestoreCancelled));
    } else {
        assert!(recovery.operations.is_empty(), "{recovery:?}");
    }
}

fn foreign_snapshots(lab: &Lab) -> String {
    successful(
        lab.native_restic()
            .args(["snapshots", "--json", "--tag", "conformance-foreign"]),
    )
}

fn orphan_cleanup(fixture: &Fixture) {
    let lab = Lab::new();
    let other = Lab::new();
    let primary = (fixture.init)(&lab);
    let secondary = (fixture.init)(&other);
    let local = open(
        &lab,
        [
            (destination(), primary.as_ref()),
            (second(), secondary.as_ref()),
        ],
    );
    let foreign = primary.foreign(&lab);
    let independent = local
        .capture(
            other_dataset(),
            &other.0.join("source"),
            &OsRandom,
            acquisition(&LinuxLive, &OsClock, &mut OsNameResolver::default()),
        )
        .unwrap();
    local
        .publish_to(independent.id(), destination(), &OsRandom)
        .unwrap();
    let record = lab.capture(&local);
    local.publish_to(record.id(), second(), &OsRandom).unwrap();
    select(&lab, &record);
    fixture.crash(&lab, "publish", fixture.orphan_phase);

    assert_eq!(
        status(&local, &record, destination()),
        PublicationStatus::Partial
    );
    assert_eq!(
        status(&local, &record, second()),
        PublicationStatus::Available
    );
    let report = recover_after_inherited_lock(&local, ORPHANS);
    let [entry] = report.operations.as_slice() else {
        panic!("{report:?}")
    };
    assert_eq!(entry.capture, record.id());
    assert_eq!(entry.dataset, record.dataset());
    let again = recover_after_inherited_lock(&local, ORPHANS);
    let [again] = again.operations.as_slice() else {
        panic!("{again:?}")
    };
    assert_eq!(entry.operation, again.operation);
    primary.authorize_cleanup(&lab, &local, entry, again, &foreign);
    assert_eq!(
        status(&local, &record, destination()),
        PublicationStatus::Failed
    );
    assert_eq!(
        status(&local, &record, second()),
        PublicationStatus::Available
    );
    assert_eq!(
        status(&local, &independent, destination()),
        PublicationStatus::Available
    );
    assert_eq!(primary.records(None), vec![independent]);
    assert_eq!(secondary.records(None), vec![record]);
    recover_clean(&local, &lab);
}

fn device_denial(fixture: &Fixture) {
    let lab = Lab::new();
    if fs::metadata(&lab.0).unwrap().uid() == 0 {
        require_or_skip("ordinary", "device denial requires an ordinary user");
        return;
    }
    let backend = (fixture.init)(&lab);
    let local = open(&lab, [(destination(), backend.as_ref())]);
    let manifest =
        decode_manifest("dirt-manifest 1\n/ d\nfifo p mode=640\nnode%20%FF c 1:3\n").unwrap();
    let filesystem = Part::filesystem(&manifest, None).unwrap();
    let record = CaptureRecord::try_new(
        new_capture_id(&OsRandom).unwrap(),
        dataset(),
        OsClock.now(),
        vec![],
        full_state_digest(&manifest, HASH).unwrap(),
        filesystem.digest(HASH),
    )
    .unwrap();
    local
        .catalog_storage
        .store()
        .put_capture(&record, &filesystem, None)
        .unwrap();
    durable::private_dir(&local.catalog_storage.store().payload_dir(record.id())).unwrap();
    local
        .publish_to(record.id(), destination(), &OsRandom)
        .unwrap();
    let direct = backend
        .restore(&local, &record, &lab.0.join("direct"))
        .unwrap();
    assert_device_denial(&direct);
    assert_device_denial(
        &backend
            .restore_native(&record, &lab.0.join("native-device"))
            .unwrap(),
    );

    select(&lab, &record);
    fixture.crash(&lab, "restore", "restore-rename");
    let recovered = recover_after_inherited_lock(&local, RESUME);
    let [entry] = recovered.operations.as_slice() else {
        panic!("{recovered:?}")
    };
    assert_eq!(entry.capture, record.id());
    let RecoveryAction::RestoreCompleted(report) = &entry.action else {
        panic!("{entry:?}")
    };
    assert_device_denial(report);
    assert!(
        fs::symlink_metadata(lab.0.join("restored/fifo"))
            .unwrap()
            .file_type()
            .is_fifo()
    );
    recover_clean(&local, &lab);
}

fn damage(path: PathBuf) {
    let mut bytes = fs::read(&path).unwrap();
    bytes[0] ^= 0xff;
    fs::remove_file(&path).unwrap();
    fs::write(path, bytes).unwrap();
}

fn coverage_path(name: &[u8]) -> EntryPath {
    EntryPath::new(vec![name.to_vec()]).unwrap()
}

fn fidelity_round_trips(fixture: &Fixture) {
    let lab = Lab::new();
    let backend = (fixture.init)(&lab);
    let local = open(&lab, [(destination(), backend.as_ref())]);
    let source = lab.0.join("source");
    // Identical payload reused by two independent inodes and one hardlink group.
    fs::write(source.join("duplicate"), PAYLOAD).unwrap();
    fs::hard_link(source.join("file"), source.join("file-link")).unwrap();
    dirt_platform::set_xattr(&source.join("file"), b"user.fixture", b"test").unwrap();
    let scan = dirt_capture::scan(
        &LinuxLive,
        &source,
        &lab.0,
        &dirt_capture::Options::default(),
        &OsClock,
        &OsRandom,
        &mut OsNameResolver::default(),
    )
    .unwrap();
    let filesystem = Part::filesystem(&scan.manifest, Some(&scan.observations)).unwrap();
    // Use a synthetic complete-coverage declaration to exercise the exact
    // state. The Linux live scanner always declares acquisition limitations.
    let no_limits = Part::capture(&Provenance {
        provider: Provider::LinuxLive,
        consistency: Consistency::FilesystemSnapshot,
        attempts: NonZeroU16::MIN,
        started: scan.provenance.started,
        finished: scan.provenance.finished,
        exclusions: BTreeSet::new(),
        limits: BTreeSet::new(),
    })
    .unwrap();
    let record = CaptureRecord::try_new(
        new_capture_id(&OsRandom).unwrap(),
        dataset(),
        OsClock.now(),
        vec![],
        full_state_digest(&scan.manifest, HASH).unwrap(),
        filesystem.digest(HASH),
    )
    .unwrap()
    .with_capture(no_limits.digest(HASH));
    let store = local.catalog_storage.store();
    store
        .put_capture(&record, &filesystem, Some(&no_limits))
        .unwrap();
    scan.spool
        .retain(&store.payload_dir(record.id()), |_| {})
        .unwrap();
    local
        .publish_to(record.id(), destination(), &OsRandom)
        .unwrap();

    for report in [
        backend
            .restore_native(&record, &lab.0.join("exact-native"))
            .unwrap(),
        backend
            .restore(&local, &record, &lab.0.join("exact-local"))
            .unwrap(),
    ] {
        assert_exact_tree(&report);
        assert_eq!(report.acquisition_coverage, Fidelity::Exact);
    }

    fs::write(source.join("excluded"), b"excluded").unwrap();
    // Bind through a short descriptor-relative pathname even when the
    // runner puts the source under a long scratch directory.
    let source_fd = File::open(&source).unwrap();
    let socket_path = format!("/proc/self/fd/{}/socket", source_fd.as_raw_fd());
    let _socket = UnixListener::bind(socket_path).unwrap();
    let mut names = OsNameResolver::default();
    let options = dirt_capture::Options {
        exclusions: dirt_capture::Exclusions::exact([b"excluded"]).unwrap(),
        ..dirt_capture::Options::default()
    };
    let request = Acquisition {
        options: &options,
        ..acquisition(&LinuxLive, &OsClock, &mut names)
    };
    let record = local
        .capture(dataset(), &source, &OsRandom, request)
        .unwrap();
    local
        .publish_to(record.id(), destination(), &OsRandom)
        .unwrap();

    let native = lab.0.join("coverage-native");
    let coordinated = lab.0.join("coverage-local");
    for (path, report) in [
        (&native, backend.restore_native(&record, &native).unwrap()),
        (
            &coordinated,
            backend.restore(&local, &record, &coordinated).unwrap(),
        ),
    ] {
        assert_exact_tree(&report);
        let Fidelity::Degraded(issues) = report.acquisition_coverage else {
            panic!("{report:?}");
        };
        assert!(issues.contains(&CoverageIssue::Excluded(coverage_path(b"excluded"))));
        assert!(
            issues.contains(&CoverageIssue::Declared(DeclaredLimit::SocketSkipped(
                coverage_path(b"socket")
            )))
        );
        assert!(!path.join("excluded").exists());
        assert!(!path.join("socket").exists());
    }
}

fn root_metadata(path: &Path) -> (u32, u32, u32, i64, i64, dirt_platform::Attributes) {
    let info = fs::metadata(path).unwrap();
    let attrs = dirt_platform::read_xattrs(path).unwrap();
    (
        info.mode() & 0o7777,
        info.uid(),
        info.gid(),
        info.mtime(),
        info.mtime_nsec(),
        attrs.attributes,
    )
}

fn metadata_schema(fixture: &Fixture) {
    let lab = Lab::new();
    let backend = (fixture.init)(&lab);
    let local = open(&lab, [(destination(), backend.as_ref())]);
    let source = lab.0.join("source");
    let captured_time = dirt_core::manifest::Timestamp {
        seconds: 1,
        nanoseconds: 123_456_789,
    };
    let mut acl = 2_u32.to_le_bytes().to_vec();
    for (tag, permission, id) in [
        (1_u16, 7_u16, u32::MAX),
        (2, 5, fs::metadata(&source).unwrap().uid() ^ 1),
        (4, 4, u32::MAX),
        (16, 5, u32::MAX),
        (32, 0, u32::MAX),
    ] {
        acl.extend_from_slice(&tag.to_le_bytes());
        acl.extend_from_slice(&permission.to_le_bytes());
        acl.extend_from_slice(&id.to_le_bytes());
    }
    dirt_platform::set_xattr(&source, b"system.posix_acl_access", &acl).unwrap();
    dirt_platform::set_xattr(&source, b"system.posix_acl_default", &acl).unwrap();
    dirt_platform::set_xattr(&source, b"user.fixture", b"source").unwrap();
    dirt_platform::set_mtime(&source, captured_time).unwrap();
    let expected = root_metadata(&source);
    let record = lab.capture(&local);
    local
        .publish_to(record.id(), destination(), &OsRandom)
        .unwrap();
    let restored = lab.0.join("root-round-trip");
    assert_exact_tree(&backend.restore(&local, &record, &restored).unwrap());
    assert_eq!(root_metadata(&restored), expected);
    let missing = lab.0.join("preserve-missing");
    assert_exact_tree(
        &local
            .restore_from_repository(
                record.dataset(),
                record.id(),
                destination(),
                &missing,
                RestorePolicy::PreserveEmptyRoot,
                &OsRandom,
            )
            .unwrap(),
    );
    assert_eq!(root_metadata(&missing), expected);

    select(&lab, &record);
    for boundary in ["restore-rename", "restore-clean"] {
        let target = lab.0.join("restored");
        fs::create_dir(&target).unwrap();
        dirt_platform::set_xattr(&target, b"user.fixture", b"target").unwrap();
        dirt_platform::set_mode(&target, 0o710).unwrap();
        dirt_platform::set_mtime(
            &target,
            dirt_core::manifest::Timestamp {
                seconds: 2,
                nanoseconds: 987_654_321,
            },
        )
        .unwrap();
        let kept = root_metadata(&target);
        fixture.crash(&lab, "preserve-root", boundary);
        let recovery = recover_after_inherited_lock(&local, RESUME);
        let [entry] = recovery.operations.as_slice() else {
            panic!("{recovery:?}");
        };
        let RecoveryAction::RestoreCompleted(report) = &entry.action else {
            panic!("{entry:?}");
        };
        let Fidelity::Degraded(issues) = report.filesystem_fidelity() else {
            panic!("{report:?}");
        };
        assert_eq!(issues.len(), 5, "{issues:?}");
        assert!(
            report
                .differences
                .iter()
                .all(|diff| diff.path.is_root() && matches!(diff.field, Field::PreservedRoot(_)))
        );
        assert_eq!(root_metadata(&target), kept);
        assert_eq!(fs::read(target.join("file")).unwrap(), PAYLOAD);
        fs::remove_dir_all(&target).unwrap();
    }

    fs::write(source.join("file"), ATTRIBUTE_PAYLOAD).unwrap();
    let scan = dirt_capture::scan(
        &LinuxLive,
        &source,
        &lab.0,
        &dirt_capture::Options::default(),
        &OsClock,
        &OsRandom,
        &mut OsNameResolver::default(),
    )
    .unwrap();
    assert_root_birth(&source, &scan.observations);
    attribute_schema(&lab, backend.as_ref(), &local, scan.spool);
}

fn assert_root_birth(source: &Path, observations: &dirt_core::observations::Observations) {
    if let Some(birth) = dirt_platform::birth_time(source).unwrap() {
        let dirt_core::observations::ObservationTable::Supported(times) = &observations.birth_times
        else {
            panic!("{observations:?}");
        };
        assert_eq!(times.get(&EntryPath::root()), Some(&birth));
    }
}

const ATTRIBUTE_PAYLOAD: &[u8] = b"synthetic attribute blob without a primary stream";

fn attribute_schema(
    lab: &Lab,
    backend: &dyn Backend,
    local: &Local<'_>,
    spool: dirt_capture::PayloadSpool,
) {
    let mut hasher = HASH.hasher(1);
    hasher.update(ATTRIBUTE_PAYLOAD);
    let blob = hasher.finalize();
    let publish = |token: &str, spool: Option<dirt_capture::PayloadSpool>| {
        let manifest = decode_manifest(&format!("dirt-manifest 1\n/ d {token}\n")).unwrap();
        let part = Part::filesystem(&manifest, None).unwrap();
        let record = CaptureRecord::try_new(
            new_capture_id(&OsRandom).unwrap(),
            dataset(),
            OsClock.now(),
            vec![],
            full_state_digest(&manifest, HASH).unwrap(),
            part.digest(HASH),
        )
        .unwrap();
        let store = local.catalog_storage.store();
        store.put_capture(&record, &part, None).unwrap();
        if let Some(spool) = spool {
            spool
                .retain(&store.payload_dir(record.id()), |_| {})
                .unwrap();
        } else {
            fs::create_dir_all(store.payload_dir(record.id())).unwrap();
        }
        let publication = local
            .publish_to(record.id(), destination(), &OsRandom)
            .unwrap();
        (record, publication)
    };
    let (record, _) = publish("!dirt.required=fixture", None);
    let output = lab.0.join("incompatible");
    let before = fs::read(lab.journal()).unwrap();
    let error = backend.restore(local, &record, &output).unwrap_err();
    let Fidelity::Incompatible(issues) = error.fidelity_report().filesystem_fidelity() else {
        panic!("{error:?}");
    };
    assert!(matches!(issues.as_slice(),
        [TreeIssue::Operation { path: Some(path), reason }] if path.is_root() && reason.contains("dirt.required")));
    assert_eq!(fs::read(lab.journal()).unwrap(), before);
    assert!(!output.exists());

    let (record, publication) = publish(
        &format!("dirt.payload@{},{blob}", ATTRIBUTE_PAYLOAD.len()),
        Some(spool),
    );
    let output = lab.0.join("ancillary");
    let report = backend.restore(local, &record, &output).unwrap();
    assert_eq!(report.repository_integrity, Fidelity::Exact);
    assert_eq!(report.byte_fidelity(), Fidelity::Exact);
    assert!(
        matches!(report.filesystem_fidelity(), Fidelity::Unverified(issues)
        if matches!(issues.as_slice(), [TreeIssue::Entry(diff)]
            if diff.path.is_root() && diff.field == (Field::ExtendedUnverified { key: "dirt.payload".into() })))
    );
    assert!(fs::read_dir(&output).unwrap().next().is_none());
    backend.damage_blob(lab, &publication, ATTRIBUTE_PAYLOAD);
    let output = lab.0.join("corrupt-reference");
    let error = backend.restore(local, &record, &output).unwrap_err();
    assert!(
        matches!(error, Error::Backend(ref error) if error.kind == ErrorKind::Integrity),
        "{error:?}"
    );
    assert!(!output.exists());
}

pub(super) fn sparse_source(lab: &Lab) -> Vec<u8> {
    use std::os::unix::fs::FileExt as _;
    let source = lab.0.join("source");
    let size = 64 * 1024;
    let sparse = File::create(source.join("sparse")).unwrap();
    sparse.set_len(size).unwrap();
    sparse.write_all_at(b"first", 8 * 1024).unwrap();
    // Preserve the second data range even though all its bytes are zero.
    sparse.write_all_at(&[0; 4096], 32 * 1024).unwrap();
    sparse.sync_all().unwrap();
    fs::hard_link(source.join("sparse"), source.join("sparse-alias")).unwrap();
    fs::read(source.join("sparse")).unwrap()
}

fn sparse_fidelity(fixture: &Fixture) {
    let lab = Lab::new();
    let backend = (fixture.init)(&lab);
    let local = open(&lab, [(destination(), backend.as_ref())]);
    let publish = || {
        let record = lab.capture(&local);
        local
            .publish_to(record.id(), destination(), &OsRandom)
            .unwrap();
        record
    };
    let legacy = publish();
    let legacy_tree = local
        .catalog_storage
        .store()
        .get_capture(legacy.id())
        .unwrap();
    assert!(
        legacy_tree
            .metadata
            .manifest
            .entries()
            .iter()
            .all(|entry| entry.metadata.extended.is_empty())
    );
    let legacy_output = lab.0.join("legacy");
    assert_exact_tree(&backend.restore_native(&legacy, &legacy_output).unwrap());
    assert_eq!(
        fs::read(legacy_output.join("file")).unwrap(),
        fs::read(lab.0.join("source/file")).unwrap()
    );

    let expected_bytes = sparse_source(&lab);
    let record = publish();
    let capture = local
        .catalog_storage
        .store()
        .get_capture(record.id())
        .unwrap();
    let manifest_entry = capture
        .metadata
        .manifest
        .entries()
        .iter()
        .find(|entry| entry.path == coverage_path(b"sparse"))
        .unwrap();
    let size = expected_bytes.len() as u64;
    let expected_ranges =
        dirt_core::attribute::linux_data(&manifest_entry.metadata.extended, size).unwrap();
    assert_eq!(expected_ranges, vec![8192..12288, 32768..36864]);

    for (case, policy) in [
        ("sparse", SparsePolicy::Preserve),
        ("dense", SparsePolicy::Dense),
    ] {
        let native = lab.0.join(format!("{case}-native"));
        let coordinated = lab.0.join(format!("{case}-coordinator"));
        for (output, report) in [
            (
                &native,
                backend
                    .restore_native_with_allocation(&record, &native, policy)
                    .unwrap(),
            ),
            (
                &coordinated,
                local
                    .restore_with_allocation(
                        record.dataset(),
                        record.id(),
                        destination(),
                        &coordinated,
                        RestorePolicy::NoReplace,
                        policy,
                        &OsRandom,
                    )
                    .unwrap(),
            ),
        ] {
            assert_sparse_restore(output, &report, policy, &expected_bytes, &expected_ranges);
        }
    }
    local
        .verify_repository_capture(destination(), record.dataset(), record.id())
        .unwrap();
    assert_eq!(
        local
            .catalog_storage
            .store()
            .get_capture(record.id())
            .unwrap()
            .filesystem,
        capture.filesystem
    );
}

fn assert_sparse_restore(
    output: &Path,
    report: &Report,
    policy: SparsePolicy,
    expected_bytes: &[u8],
    expected_ranges: &[std::ops::Range<u64>],
) {
    let size = expected_bytes.len() as u64;
    let restored = output.join("sparse");
    let alias = output.join("sparse-alias");
    assert_eq!(fs::read(&restored).unwrap(), expected_bytes);
    assert_eq!(
        fs::metadata(&restored).unwrap().ino(),
        fs::metadata(alias).unwrap().ino()
    );
    let observed = dirt_platform::sparse::data_ranges_at(&restored, size)
        .unwrap()
        .unwrap();
    if policy == SparsePolicy::Preserve {
        assert_eq!(observed, expected_ranges);
        assert_exact_tree(report);
    } else {
        assert_eq!(observed.as_slice(), std::slice::from_ref(&(0..size)));
        assert_eq!(report.repository_integrity, Fidelity::Exact);
        assert_eq!(report.byte_fidelity(), Fidelity::Exact);
        let Fidelity::Degraded(issues) = report.filesystem_fidelity() else {
            panic!("{report:?}")
        };
        for path in [b"sparse".as_slice(), b"sparse-alias"] {
            assert!(
                issues
                    .iter()
                    .any(|issue| matches!(issue, TreeIssue::Entry(diff)
                if diff.path == coverage_path(path) && diff.field == Field::SparseAllocation))
            );
        }
    }
}

fn assert_exact_tree(report: &Report) {
    assert_eq!(report.repository_integrity, Fidelity::Exact);
    assert_eq!(report.byte_fidelity(), Fidelity::Exact);
    assert_eq!(report.filesystem_fidelity(), Fidelity::Exact);
    assert_eq!(report.verification(), Verification::FullStateMatch);
}

fn fidelity_integrity_failure(fixture: &Fixture) {
    let lab = Lab::new();
    let backend = (fixture.init)(&lab);
    let local = open(&lab, [(destination(), backend.as_ref())]);
    let record = lab.capture(&local);
    let publication = local
        .publish_to(record.id(), destination(), &OsRandom)
        .unwrap();
    backend.damage_blob(&lab, &publication, PAYLOAD);

    let native = lab.0.join("damaged-native");
    let coordinated = lab.0.join("damaged-local");
    let error = backend.restore(&local, &record, &coordinated).unwrap_err();
    assert!(
        matches!(&error, Error::Backend(e) if e.kind == ErrorKind::Integrity),
        "{error:?}"
    );
    for report in [
        *backend.restore_native(&record, &native).unwrap_err(),
        error.fidelity_report(),
    ] {
        assert_eq!(report.verification(), Verification::Mismatch);
        assert!(
            matches!(&report.repository_integrity, Fidelity::Unverified(issues)
            if matches!(issues.as_slice(), [IntegrityIssue::Failed(reason)] if !reason.is_empty()))
        );
        assert_eq!(
            report.byte_fidelity(),
            Fidelity::Unverified(vec![TreeIssue::NotChecked])
        );
        assert_eq!(
            report.filesystem_fidelity(),
            Fidelity::Unverified(vec![TreeIssue::NotChecked])
        );
        assert_eq!(
            report.acquisition_coverage,
            Fidelity::Unverified(vec![CoverageIssue::NotChecked])
        );
        assert!(!report.can_install());
    }
    assert!(!native.exists());
    assert!(!coordinated.exists());
}

fn assert_device_denial(report: &Report) {
    assert_eq!(report.verification(), Verification::Partial);
    assert_eq!(report.repository_integrity, Fidelity::Exact);
    assert_eq!(report.byte_fidelity(), Fidelity::Exact);
    assert_eq!(
        report.filesystem_fidelity(),
        Fidelity::Degraded(vec![TreeIssue::Entry(report.differences[0].clone())])
    );
    assert_eq!(
        report.acquisition_coverage,
        Fidelity::Unverified(vec![CoverageIssue::NoProvenance])
    );
    assert_eq!(report.differences.len(), 1);
    assert_eq!(report.differences[0].field, Field::DeviceNotRestored);
    assert_eq!(
        report.differences[0].path,
        EntryPath::new(vec![b"node \xff".to_vec()]).unwrap()
    );
}

fn recover_clean(local: &Local<'_>, lab: &Lab) {
    let report = recover_after_inherited_lock(local, RESUME);
    assert!(report.operations.is_empty(), "{report:?}");
    lab.assert_work_empty();
    assert!(!fs::read_dir(&lab.0).unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .as_encoded_bytes()
            .starts_with(b".dirt-stage-")
    }));
}

fn write_v3_publish_fixture(lab: &Lab, capture: CaptureId) {
    let path = lab.journal();
    let mut fixture = String::new();
    for line in fs::read_to_string(&path).unwrap().lines() {
        let fields: Vec<_> = line.split(' ').collect();
        if fields[1] == "4" && fields[4] == "publish" && fields[5] == capture.to_string() {
            let payload = ["3", &fields[2..10].join(" "), &fields[11..].join(" ")].join(" ");
            writeln!(
                fixture,
                "{} {payload}",
                journal::checksum(payload.as_bytes())
            )
            .unwrap();
        } else {
            fixture.push_str(line);
            fixture.push('\n');
        }
    }
    fs::write(path, fixture).unwrap();
}

fn publish_matrix(fixture: &Fixture, lab: &Lab, backend: &dyn Backend, local: &Local<'_>) {
    let mut dataset_seed = 10;

    for (points, expected) in [
        (fixture.before_native, PublicationStatus::Failed),
        (fixture.after_native, PublicationStatus::Partial),
        (&["done"][..], PublicationStatus::Available),
    ] {
        for &point in points {
            let record = local
                .capture(
                    DatasetId::from_random_bytes([dataset_seed; 16]),
                    &lab.0.join("source"),
                    &OsRandom,
                    acquisition(&LinuxLive, &OsClock, &mut OsNameResolver::default()),
                )
                .unwrap();
            dataset_seed += 1;
            select(lab, &record);
            fixture.crash(lab, "publish", point);
            fs::write(
                lab.0.join("source/file"),
                b"changed after native interruption",
            )
            .unwrap();
            assert_eq!(status(local, &record, destination()), expected, "{point}");
            let before = backend.native_pair(local, &record);
            assert_eq!(
                before.complete.is_some(),
                expected != PublicationStatus::Failed,
                "{point}"
            );
            if matches!(point, "git-capture-ref" | "complete") {
                write_v3_publish_fixture(lab, record.id());
            }
            let report = recover_after_inherited_lock(local, RESUME);
            if point == "done" {
                assert!(report.operations.is_empty(), "{report:?}");
            } else {
                let [entry] = report.operations.as_slice() else {
                    panic!("{point}: {report:?}")
                };
                assert_eq!(entry.capture, record.id(), "{point}");
                assert_eq!(entry.dataset, record.dataset(), "{point}");
                assert!(
                    matches!(entry.action, RecoveryAction::PublicationCompleted),
                    "{point}: {entry:?}"
                );
            }
            assert_eq!(
                status(local, &record, destination()),
                PublicationStatus::Available,
                "{point}"
            );
            let after = backend.native_pair(local, &record);
            assert!(
                after.complete.is_some() && after.marker.is_some(),
                "{point}"
            );
            if before.complete.is_some() {
                assert_eq!(before.complete, after.complete, "{point}");
            }
            if before.marker.is_some() {
                assert_eq!(before.marker, after.marker, "{point}");
            }
            assert_eq!(
                local.read_capture(record.id()).unwrap().record,
                record,
                "{point}"
            );
            if matches!(point, "intent" | "git-after-record-ref" | "native-record") {
                local
                    .verify_repository_capture(destination(), record.dataset(), record.id())
                    .unwrap();
            }
            fs::write(lab.0.join("source/file"), PAYLOAD).unwrap();
            recover_clean(local, lab);
        }
    }
}

fn restore_matrix(fixture: &Fixture, lab: &Lab, local: &Local<'_>) {
    let record = lab.capture(local);
    local
        .publish_to(record.id(), destination(), &OsRandom)
        .unwrap();
    select(lab, &record);
    let output = lab.0.join("restored");
    for point in [
        "intent",
        "restore-mkdir",
        "restore-reserved",
        "restored",
        "restore-sealed",
        "materialized",
        "restore-rename",
        "moved",
        "restore-clean",
        "done",
    ] {
        let moved = matches!(point, "restore-rename" | "moved" | "restore-clean" | "done");
        // Exercise the pre-existing Restic empty-target path in the same matrix.
        let replace_empty = moved && fixture.accepts_empty;
        if replace_empty {
            fs::create_dir(&output).unwrap();
        }
        fixture.crash(lab, "restore", point);
        if moved {
            verify_tree(local, &record, &output);
        } else {
            assert!(!output.exists(), "{point}");
            fs::create_dir(&output).unwrap();
            fs::write(output.join("unmanaged"), b"keep").unwrap();
        }
        let report = recover_after_inherited_lock(local, RESUME);
        if point == "done" {
            assert!(report.operations.is_empty(), "{report:?}");
        } else {
            let [entry] = report.operations.as_slice() else {
                panic!("{point}: {report:?}")
            };
            assert_eq!(entry.capture, record.id(), "{point}");
            if moved {
                assert!(
                    matches!(&entry.action, RecoveryAction::RestoreCompleted(report) if report.is_match()),
                    "{point}: {entry:?}"
                );
            } else {
                assert!(
                    matches!(entry.action, RecoveryAction::RestoreCancelled),
                    "{point}: {entry:?}"
                );
            }
        }
        if moved {
            verify_tree(local, &record, &output);
        } else {
            assert_eq!(
                fs::read(output.join("unmanaged")).unwrap(),
                b"keep",
                "{point}"
            );
            assert!(!output.join("file").exists(), "{point}");
        }
        assert_eq!(
            status(local, &record, destination()),
            PublicationStatus::Available
        );
        recover_clean(local, lab);
        durable::remove_stage(&output).unwrap();
    }
}

fn register(local: &Local<'_>, id: RepositoryId) {
    let backend = local.repository_backend(id).unwrap();
    local
        .register_repository(Registration {
            id,
            backend: backend.kind().into(),
            locator: backend.locator().to_owned(),
            endpoint: EndpointKind::Local,
            executor: ExecutorKind::Direct,
            label: None,
            capabilities: backend.capabilities(),
            fingerprint: backend.fingerprint().unwrap(),
        })
        .unwrap();
}

fn sealed_capture_replays_after_source_change(fixture: &Fixture) {
    let lab = Lab::new();
    let backend = (fixture.init)(&lab);
    let local = open(&lab, [(destination(), backend.as_ref())]);
    lab.crash("capture", "sealed");
    let op = interrupted_capture(&lab);
    let staged = local.staging.staged_store(op.id);
    let accepted = staged.get_capture(op.capture).unwrap();
    let original = fs::read(staged.capture_dir(op.capture).join("seal")).unwrap();
    assert!(matches!(
        local.publish_to(op.capture, destination(), &OsRandom),
        Err(Error::Store(_))
    ));
    fs::write(lab.0.join("source/file"), b"changed after seal").unwrap();
    let report = recover_after_inherited_lock(&local, RESUME);
    assert!(
        matches!(report.operations.as_slice(), [entry] if matches!(entry.action, RecoveryAction::CaptureCompleted))
    );
    assert_eq!(local.read_capture(op.capture).unwrap(), accepted);
    assert_eq!(
        fs::read(
            local
                .catalog_storage
                .store()
                .capture_dir(op.capture)
                .join("seal")
        )
        .unwrap(),
        original
    );
    let replay = local
        .retry_capture(
            op.id,
            acquisition(&NoSpace, &OsClock, &mut OsNameResolver::default()),
        )
        .unwrap();
    assert_eq!(replay, accepted.record);
    local
        .publish_to(op.capture, destination(), &OsRandom)
        .unwrap();
    local
        .verify_repository_capture(destination(), op.dataset, op.capture)
        .unwrap();
}

fn explicit_cancellation(fixture: &Fixture) {
    let lab = Lab::new();
    let backend = (fixture.init)(&lab);
    let local = open(&lab, [(destination(), backend.as_ref())]);
    register(&local, destination());
    // A seal replacement alone is scratch until its digest is journaled.
    lab.crash("capture", "seal-rename");
    let before = interrupted_capture(&lab);
    local.cancel_capture(before.capture).unwrap();
    assert_eq!(local.find(before.id).unwrap().phase(), &Phase::Cancelled);
    assert!(
        local
            .catalog_storage
            .store()
            .record_ids()
            .unwrap()
            .is_empty()
    );
    recover_clean(&local, &lab);

    let record = lab.capture(&local);
    let id = record.id();
    select(&lab, &record);
    let partial = if fixture.name == "restic" {
        "native-pending-record"
    } else {
        fixture.orphan_phase
    };
    fixture.crash(&lab, "publish", partial);
    assert_eq!(
        status(&local, &record, destination()),
        PublicationStatus::Partial
    );
    assert_eq!(
        local.placement(dataset(), record.id()).unwrap(),
        CapturePlacement {
            local: true,
            repositories: BTreeSet::new(),
        }
    );
    fixture.crash(&lab, "cancel", "cancel-store-rename");
    let report = recover_after_inherited_lock(&local, RESUME);
    assert!(
        matches!(report.operations.as_slice(), [entry] if matches!(entry.action, RecoveryAction::CaptureCancelled))
    );
    local.cancel_capture(id).unwrap();
    assert!(
        local
            .catalog(dataset())
            .unwrap()
            .record(record.id())
            .is_none()
    );
    assert_eq!(
        status(&local, &record, destination()),
        PublicationStatus::Failed
    );
    assert_eq!(
        local
            .repository_presence(destination(), dataset(), record.id())
            .unwrap(),
        PairPresence {
            complete: false,
            record: false
        }
    );
    assert_eq!(
        local.placement(dataset(), record.id()).unwrap(),
        CapturePlacement::default()
    );
    recover_clean(&local, &lab);

    cancellation_after_native_marker(fixture, &local, &lab);
}

fn cancellation_after_native_marker(fixture: &Fixture, local: &Local<'_>, lab: &Lab) {
    let record = lab.capture(local);
    select(lab, &record);
    let marker = if fixture.name == "restic" {
        "native-record"
    } else {
        "git-after-record-ref"
    };
    fixture.crash(lab, "publish", marker);
    let id = record.id();
    assert_eq!(
        status(local, &record, destination()),
        PublicationStatus::Partial
    );
    assert_eq!(
        local.placement(dataset(), record.id()).unwrap(),
        CapturePlacement {
            local: true,
            repositories: BTreeSet::from([destination()]),
        }
    );
    assert!(matches!(
        local.cancel_capture(id),
        Err(Error::CaptureAlreadyPublished { capture, destinations })
            if capture == record.id() && destinations == [destination()]
    ));
    let report = recover_after_inherited_lock(local, RESUME);
    assert!(
        matches!(report.operations.as_slice(), [entry] if matches!(entry.action, RecoveryAction::PublicationCompleted))
    );
    local.compact().unwrap();
    assert!(matches!(
        local.cancel_capture(id),
        Err(Error::CaptureAlreadyPublished { .. })
    ));
    recover_clean(local, lab);
}

fn same_id_conflict(fixture: &Fixture) {
    let lab = Lab::new();
    let backend = (fixture.init)(&lab);
    let local = open(&lab, [(destination(), backend.as_ref())]);
    let record = lab.capture(&local);
    local
        .publish_to(record.id(), destination(), &OsRandom)
        .unwrap();

    let other = Lab::new();
    let conflict = open(&other, [(destination(), backend.as_ref())]);
    fs::write(
        other.0.join("source/file"),
        b"different payload for the same ID",
    )
    .unwrap();
    let scan = scan_started(
        &LinuxLive,
        &other.0.join("source"),
        &other.0,
        &Options::default(),
        &OsClock,
        CaptureStart::recorded(record.id(), record.captured()),
        &mut OsNameResolver::default(),
    )
    .unwrap();
    let (bad, filesystem, capture) = scan.metadata(dataset(), Vec::new()).unwrap();
    conflict
        .catalog_storage
        .store()
        .put_capture(&bad, &filesystem, Some(&capture))
        .unwrap();
    scan.spool
        .retain(
            &conflict.catalog_storage.store().payload_dir(record.id()),
            |_| {},
        )
        .unwrap();
    assert!(matches!(
        conflict.publish_to(record.id(), destination(), &OsRandom),
        Err(Error::Backend(error)) if error.kind == ErrorKind::Integrity
    ));
    let wrong_target = other.0.join("output");
    assert!(
        matches!(backend.restore(&conflict, &record, &wrong_target), Err(Error::CaptureMismatch(id)) if id == record.id())
    );
    assert!(!wrong_target.exists());
    local
        .verify_repository_capture(destination(), record.dataset(), record.id())
        .unwrap();
    assert_eq!(backend.records(None), [record]);
}

fn interruption_matrix(fixture: &Fixture) {
    let lab = Lab::new();
    let backend = (fixture.init)(&lab);
    let local = open(&lab, [(destination(), backend.as_ref())]);
    publish_matrix(fixture, &lab, backend.as_ref(), &local);
    sparse_source(&lab);
    restore_matrix(fixture, &lab, &local);
    backend.verify_index(&lab, &local);
    sealed_capture_replays_after_source_change(fixture);
    explicit_cancellation(fixture);
    same_id_conflict(fixture);
}

#[test]
fn git_conformance_interruption_matrix() {
    interruption_matrix(&GIT);
}

#[test]
#[ignore = "requires DIRT_TEST_RESTIC and private Linux namespaces"]
fn restic_conformance_interruption_matrix() {
    interruption_matrix(&RESTIC);
}

#[test]
fn git_conformance_round_trip_orphans_and_device_denial() {
    round_trip(&GIT);
    orphan_cleanup(&GIT);
    device_denial(&GIT);
}

#[test]
#[ignore = "requires DIRT_TEST_RESTIC and private Linux namespaces"]
fn restic_conformance_round_trip_orphans_and_device_denial() {
    round_trip(&RESTIC);
    orphan_cleanup(&RESTIC);
    device_denial(&RESTIC);
}

#[test]
fn git_conformance_fidelity_report() {
    fidelity_round_trips(&GIT);
    fidelity_integrity_failure(&GIT);
    metadata_schema(&GIT);
    sparse_fidelity(&GIT);
}

#[test]
#[ignore = "requires DIRT_TEST_RESTIC and private Linux namespaces"]
fn restic_conformance_fidelity_report() {
    fidelity_round_trips(&RESTIC);
    fidelity_integrity_failure(&RESTIC);
    metadata_schema(&RESTIC);
    sparse_fidelity(&RESTIC);
}

#[test]
#[ignore = "requires DIRT_TEST_RESTIC and private Linux namespaces"]
fn git_and_restic_conformance_equivalence() {
    let lab = Lab::new();
    let git = (GIT.init)(&lab);
    let restic = (RESTIC.init)(&lab);
    let local = open(
        &lab,
        [(destination(), git.as_ref()), (second(), restic.as_ref())],
    );
    populated_source(&lab);
    let record = lab.capture(&local);
    for (id, backend, name) in [
        (destination(), git.as_ref(), "git-output"),
        (second(), restic.as_ref(), "restic-output"),
    ] {
        local.publish_to(record.id(), id, &OsRandom).unwrap();
        let output = lab.0.join(name);
        assert!(
            backend
                .restore_to(&local, &record, id, &output)
                .unwrap()
                .is_match()
        );
        verify_tree(&local, &record, &output);
        assert_eq!(backend.records(None), vec![record.clone()]);
    }
}

#[test]
fn restore_validates_the_destination_before_looking_up_the_repository() {
    let lab = Lab::new();
    let (local, _) = lab.open();
    let capture = new_capture_id(&OsRandom).unwrap();
    let result = local.restore_from_repository(
        dataset(),
        capture,
        destination(),
        Path::new("/"),
        RestorePolicy::NoReplace,
        &OsRandom,
    );
    assert!(matches!(result, Err(Error::Io(error)) if error.kind() == io::ErrorKind::InvalidInput));
}

#[test]
fn git_restore_recovery_requires_the_journaled_repository() {
    let lab = Lab::new();
    let other = Lab::new();
    let backend = (GIT.init)(&lab);
    let wrong_backend = (GIT.init)(&other);
    let local = open(&lab, [(destination(), backend.as_ref())]);
    let wrong = open(&lab, [(destination(), wrong_backend.as_ref())]);

    let record = lab.capture(&local);
    local
        .publish_to(record.id(), destination(), &OsRandom)
        .unwrap();
    select(&lab, &record);
    GIT.crash(&lab, "restore", "restore-rename");

    let report = recover_after_inherited_lock(&wrong, RESUME);
    let [entry] = report.operations.as_slice() else {
        panic!("{report:?}")
    };
    assert_eq!(entry.capture, record.id());
    assert!(matches!(
        entry.action,
        RecoveryAction::Failed(Error::DestinationBinding(id)) if id == destination()
    ));
    verify_tree(&local, &record, &lab.0.join("restored"));

    let report = recover_after_inherited_lock(&local, RESUME);
    let [entry] = report.operations.as_slice() else {
        panic!("{report:?}")
    };
    assert!(matches!(&entry.action, RecoveryAction::RestoreCompleted(report) if report.is_match()));
    recover_clean(&local, &lab);
}
