use std::{
    collections::BTreeSet,
    env,
    os::unix::{
        fs::{MetadataExt as _, PermissionsExt as _},
        process::ExitStatusExt as _,
    },
    process::{Child, Command, ExitStatus},
};

use dirt_capture::{AcquiredView, Capabilities, FailedCapture, LinuxLive, RelativePath};
use dirt_core::manifest::Timestamp;
use dirt_platform::{OsClock, OsNameResolver, OsRandom, source::Stage};
use dirt_restic::{Location, PasswordSource};

use super::*;

const RESUME: RecoveryMode = RecoveryMode::ResumePublication;
const ORPHANS: RecoveryMode = RecoveryMode::ReportOrphans;
const PAYLOAD: &[u8] = b"synthetic capture payload\n";

fn dataset() -> DatasetId {
    DatasetId::from_random_bytes([1; 16])
}
fn destination() -> RepositoryId {
    RepositoryId::from_random_bytes([2; 16])
}

struct Lab(PathBuf);

impl Lab {
    fn new() -> Self {
        let root = env::temp_dir().canonicalize().unwrap().join(format!(
            "dirt-local-test-{}",
            new_capture_id(&OsRandom).unwrap()
        ));
        durable::private_dir(&root).unwrap();
        fs::create_dir(root.join("source")).unwrap();
        fs::write(root.join("source/file"), PAYLOAD).unwrap();
        Self(root)
    }

    fn open(&self) -> (Local<'static>, RecoveryReport) {
        Local::open(&self.0.join("state"), BTreeMap::new(), RESUME).unwrap()
    }

    fn capture(&self, local: &Local<'_>) -> CaptureRecord {
        local
            .capture(
                dataset(),
                &self.0.join("source"),
                &OsRandom,
                acquisition(&LinuxLive, &OsClock, &mut OsNameResolver::default()),
            )
            .unwrap()
    }

    fn command(&self, action: &str, point: &str) -> Command {
        let mut child = Command::new("/proc/self/exe");
        child
            .args(["--exact", "tests::child_entry", "--nocapture"])
            .env("DIRT_LOCAL_TEST_ROOT", &self.0)
            .env("DIRT_LOCAL_TEST_ACTION", action)
            .env("DIRT_LOCAL_TEST_ABORT", point);
        child
    }

    fn spawn(&self, action: &str, point: &str) -> Child {
        self.command(action, point).spawn().unwrap()
    }

    fn crash(&self, action: &str, point: &str) {
        expect_abort(self.spawn(action, point).wait().unwrap(), point);
    }

    fn new_restic(&self) -> Repository {
        fs::write(
            self.0.join("password"),
            b"synthetic-journal-test-password
",
        )
        .unwrap();
        successful(self.native_restic().arg("init"));
        self.restic()
    }

    fn native_restic(&self) -> Command {
        let mut command = Command::new(env::var_os("DIRT_TEST_RESTIC").unwrap());
        command
            .args(["--no-cache", "--repo"])
            .arg(self.0.join("repo"))
            .arg("--password-file")
            .arg(self.0.join("password"))
            .current_dir(&self.0);
        command
    }

    fn restic(&self) -> Repository {
        self.adapter(&PathBuf::from(env::var_os("DIRT_TEST_RESTIC").unwrap()))
    }

    fn adapter(&self, binary: &Path) -> Repository {
        Repository::new(
            binary,
            Location::Local(self.0.join("repo")),
            PasswordSource::File(self.0.join("password")),
            &self.0,
            &self.0.join("published"),
        )
        .unwrap()
        .with_cache_dir(self.0.join("cache"))
    }

    fn with_restic<'a>(
        &self,
        restic: &'a Repository,
        mode: RecoveryMode,
    ) -> (Local<'a>, RecoveryReport) {
        Local::open(
            &self.0.join("state"),
            BTreeMap::from([(destination(), restic)]),
            mode,
        )
        .unwrap()
    }

    fn journal(&self) -> PathBuf {
        self.0.join("state/journal")
    }

    fn restorable(&self, local: &Local<'_>) -> CaptureId {
        let id = self.capture(local).id();
        local.publish(id, destination(), &OsRandom).unwrap();
        id
    }

    fn assert_work_empty(&self) {
        assert_eq!(fs::read_dir(self.0.join("state/work")).unwrap().count(), 0);
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        let _ = durable::remove_stage(&self.0);
    }
}

fn acquisition<'a, P>(
    provider: &'a P,
    clock: &'a dyn Clock,
    resolver: &'a mut dyn NameResolver,
) -> Acquisition<'a, P> {
    static OPTIONS: std::sync::LazyLock<Options> = std::sync::LazyLock::new(Options::default);
    Acquisition {
        provider,
        clock,
        options: &OPTIONS,
        resolver,
        parents: Vec::new(),
    }
}

fn successful(command: &mut Command) -> String {
    let output = command.output().unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

fn expect_abort(status: ExitStatus, point: &str) {
    assert_eq!(status.signal(), Some(6), "{point}: {status}");
}

#[test]
fn child_entry() {
    let Some(root) = env::var_os("DIRT_LOCAL_TEST_ROOT") else {
        return;
    };
    let lab = std::mem::ManuallyDrop::new(Lab(root.into()));
    let action = env::var("DIRT_LOCAL_TEST_ACTION").unwrap();
    if matches!(
        action.as_str(),
        "publish" | "restore" | "forget" | "restore-empty"
    ) {
        child_restic(&lab, &action);
        return;
    }
    let (local, _) = lab.open();
    match action.as_str() {
        "capture" => {
            lab.capture(&local);
        }
        "catalog" => local.rebuild().unwrap(),
        "compact" => local.compact().unwrap(),
        _ => panic!("unknown child action {action}"),
    }
}

fn child_restic(lab: &Lab, action: &str) {
    let restic = lab.restic();
    let (local, report) = lab.with_restic(&restic, ORPHANS);
    let capture = fs::read_to_string(lab.0.join("capture-id"))
        .unwrap()
        .parse()
        .unwrap();
    match action {
        "publish" => {
            local.publish(capture, destination(), &OsRandom).unwrap();
        }
        "restore" | "restore-empty" => {
            let path = lab.0.join("restored");
            if action == "restore-empty" {
                assert!(path.is_dir());
            }
            local
                .restore(capture, destination(), &path, &OsRandom)
                .unwrap();
        }
        "forget" => {
            let entry = &report.operations[0];
            let RecoveryAction::Orphan(id) = &entry.action else {
                panic!("expected orphan, got {:?}", entry.action);
            };
            local.forget_unpublished(entry.operation, id).unwrap();
        }
        _ => unreachable!(),
    }
}

#[test]
fn capture_crash_matrix_and_stable_retry() {
    struct Later;
    impl Clock for Later {
        fn now(&self) -> Timestamp {
            Timestamp {
                seconds: 2_000_000_000,
                nanoseconds: 42,
            }
        }
    }
    for (point, committed) in [
        ("intent", false),
        ("journal-write", false),
        ("journal-sync", false),
        ("acquired", false),
        ("validated", false),
        ("store-staged", false),
        ("payload-write", false),
        ("payload-sync", false),
        ("payload-rename", false),
        ("payload-retained", false),
        ("store-rename", true),
        ("store-installed", true),
        ("store-published", true),
        ("done", true),
    ] {
        let lab = Lab::new();
        lab.crash("capture", point);
        let (local, recovered) = lab.open();
        assert_eq!(
            local.store.record_ids().unwrap().len(),
            usize::from(committed),
            "{point}"
        );
        lab.assert_work_empty();
        if !committed {
            let [entry] = recovered.operations.as_slice() else {
                panic!("{point}: {recovered:?}")
            };
            let RecoveryAction::CaptureRetryable(start) = entry.action else {
                panic!("{point}: {entry:?}")
            };
            let second = local.recover(RESUME).unwrap();
            assert!(
                matches!(second.operations[0].action, RecoveryAction::CaptureRetryable(s)
                if s.id() == start.id() && s.captured() == start.captured())
            );
            let record = local
                .retry_capture(
                    entry.operation,
                    acquisition(&LinuxLive, &Later, &mut OsNameResolver::default()),
                )
                .unwrap();
            assert_eq!(record.id(), start.id());
            assert_eq!(record.captured(), start.captured());
        } else if point != "done" {
            assert!(
                matches!(
                    recovered.operations[0].action,
                    RecoveryAction::CaptureCompleted
                ),
                "{point}"
            );
        }
        let [id] = local.store.record_ids().unwrap()[..] else {
            panic!("{point}")
        };
        local
            .verify_capture_payload(&local.store.get_capture(id).unwrap())
            .unwrap();
        assert!(
            local.recover(RESUME).unwrap().operations.is_empty(),
            "{point}"
        );
        assert!(!local.recover(RESUME).unwrap().catalog_rebuilt, "{point}");
    }
}

#[test]
fn torn_tail_is_reported_and_complete_corruption_is_rejected() {
    let lab = Lab::new();
    let (local, _) = lab.open();
    let record = lab.capture(&local);
    let valid = fs::read(lab.journal()).unwrap();
    lab.crash("capture", "journal-torn");
    let length = fs::metadata(lab.journal()).unwrap().len();
    let (_, recovered) = lab.open();
    assert_eq!(
        recovered.ignored_tail_bytes as u64,
        length - valid.len() as u64
    );
    assert_eq!(fs::read(lab.journal()).unwrap(), valid);
    assert_eq!(local.recover(RESUME).unwrap().ignored_tail_bytes, 0);
    assert_eq!(local.store.record_ids().unwrap(), [record.id()]);

    let mut corrupt = valid;
    corrupt[0] = b'X';
    fs::write(lab.journal(), corrupt).unwrap();
    assert!(matches!(
        Local::open(&lab.0.join("state"), BTreeMap::new(), RESUME),
        Err(Error::CorruptJournal { line: 1 })
    ));
}

#[test]
fn concurrent_processes_keep_dataset_phases_contiguous() {
    let lab = Lab::new();
    let mut children: Vec<_> = (0..6).map(|_| lab.spawn("capture", "")).collect();
    for child in &mut children {
        assert!(child.wait().unwrap().success());
    }
    let (local, report) = lab.open();
    assert!(report.operations.is_empty());
    assert_eq!(local.store.record_ids().unwrap().len(), 6);
    let contents = fs::read_to_string(lab.journal()).unwrap();
    let operations: Vec<_> = contents
        .lines()
        .map(|line| line.split(' ').nth(2).unwrap())
        .collect();
    assert_eq!(operations.len(), 30);
    assert_eq!(operations.iter().collect::<BTreeSet<_>>().len(), 6);
    for group in operations.chunks_exact(5) {
        assert!(group.iter().all(|id| id == &group[0]));
    }
    lab.assert_work_empty();
}

#[test]
fn catalog_repair_and_compaction_survive_atomic_replace_boundaries() {
    let lab = Lab::new();
    let (local, _) = lab.open();
    let record = lab.capture(&local);
    let catalog = lab.0.join("state/catalog");
    let canonical = fs::read(&catalog).unwrap();
    for point in ["catalog-write", "catalog-sync", "catalog-rename"] {
        lab.crash("catalog", point);
        let (_, report) = lab.open();
        assert!(!report.catalog_rebuilt);
        assert_eq!(fs::read(&catalog).unwrap(), canonical);
    }
    for current in [None, Some(b"corrupt\n".as_slice())] {
        if let Some(bytes) = current {
            fs::write(&catalog, bytes).unwrap();
        } else {
            fs::remove_file(&catalog).unwrap();
        }
        assert!(local.recover(RESUME).unwrap().catalog_rebuilt);
        assert_eq!(fs::read(&catalog).unwrap(), canonical);
    }
    lab.crash("capture", "acquired");
    let (_, report) = lab.open();
    let op = report.operations[0].operation;
    for point in ["compact-write", "compact-sync", "compact-rename"] {
        lab.crash("compact", point);
        let (_, report) = lab.open();
        assert_eq!(report.operations[0].operation, op);
        assert_eq!(local.store.record_ids().unwrap(), [record.id()]);
    }
    let log = Journal::lock(&local.root).unwrap().read().unwrap();
    assert_eq!(log.operations.keys().copied().collect::<Vec<_>>(), [op]);
}

#[test]
fn permission_denied_state_is_typed() {
    if fs::metadata("/proc/self").unwrap().uid() == 0 {
        require_or_skip(
            "ordinary",
            "state permission checks: run as an ordinary user",
        );
        return;
    }
    let lab = Lab::new();
    let state = lab.0.join("state");
    fs::create_dir(&state).unwrap();
    fs::set_permissions(&state, fs::Permissions::from_mode(0o500)).unwrap();
    assert!(matches!(Local::open(&state, BTreeMap::new(), RESUME),
        Err(Error::Io(error)) if error.kind() == io::ErrorKind::PermissionDenied));
}

struct NoSpace;

impl Provider for NoSpace {
    type View = NoSpaceView;
    fn capabilities(&self) -> Capabilities {
        LinuxLive.capabilities()
    }
    fn acquire(&self, source: &Path) -> Result<Self::View, PlatformError> {
        LinuxLive.acquire(source).map(NoSpaceView)
    }
}

struct NoSpaceView(<LinuxLive as Provider>::View);

impl AcquiredView for NoSpaceView {
    type Node = <<LinuxLive as Provider>::View as AcquiredView>::Node;
    fn root(&self) -> Result<Self::Node, PlatformError> {
        self.0.root()
    }
    fn check_staging(&self, parent: &Path) -> Result<(), PlatformError> {
        self.0.check_staging(parent)
    }
    fn available(&self, _: &Stage) -> io::Result<u64> {
        Ok(0)
    }
    fn trusted_xattrs_visible(&self) -> bool {
        self.0.trusted_xattrs_visible()
    }
    fn changes(&self) -> Result<BTreeSet<RelativePath>, PlatformError> {
        self.0.changes()
    }
}

#[test]
fn staging_exhaustion_leaves_a_retryable_intent() {
    let lab = Lab::new();
    let (local, _) = lab.open();
    let result = local.capture(
        dataset(),
        &lab.0.join("source"),
        &OsRandom,
        acquisition(&NoSpace, &OsClock, &mut OsNameResolver::default()),
    );
    assert!(matches!(result, Err(Error::Scan(error)) if matches!(*error,
        ScanError::Failed { reason: FailedCapture::InsufficientStagingSpace { available: 0, .. }, .. })));
    let report = local.recover(RESUME).unwrap();
    let entry = &report.operations[0];
    assert!(matches!(entry.action, RecoveryAction::CaptureRetryable(_)));
    assert!(local.store.record_ids().unwrap().is_empty());
    lab.assert_work_empty();
    let retry = local
        .retry_capture(
            entry.operation,
            acquisition(&LinuxLive, &OsClock, &mut OsNameResolver::default()),
        )
        .unwrap();
    assert_eq!(retry.id(), entry.capture);
}

#[test]
#[ignore = "requires DIRT_TEST_RESTIC and private Linux namespaces"]
fn restic_publish_crash_matrix_resumes_same_snapshots() {
    let lab = Lab::new();
    let backend = lab.new_restic();
    let (local, _) = lab.with_restic(&backend, ORPHANS);
    for point in [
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
        "done",
    ] {
        let id = lab.capture(&local).id();
        fs::write(lab.0.join("capture-id"), id.to_string()).unwrap();
        lab.crash("publish", point);
        let log = Journal::lock(&local.root).unwrap().read().unwrap();
        let operation = log
            .operations
            .values()
            .find(|op| op.capture == id && matches!(op.intent, Intent::Publish { .. }))
            .unwrap();
        let Intent::Publish {
            repository, tokens, ..
        } = &operation.intent
        else {
            unreachable!()
        };
        let before = backend
            .transaction_snapshots(repository, id, dataset(), tokens)
            .unwrap()
            .value;
        assert!(before.0.is_some(), "{point}");
        let status = local.publication_status(id, destination()).unwrap();
        assert_eq!(
            status,
            if point == "done" {
                PublicationStatus::Available
            } else {
                PublicationStatus::Partial
            },
            "{point}"
        );
        let report = local.recover(RESUME).unwrap();
        if point == "done" {
            assert!(report.operations.is_empty());
        } else {
            assert!(
                matches!(
                    report.operations[0].action,
                    RecoveryAction::PublicationCompleted
                ),
                "{point}: {report:?}"
            );
        }
        let after = backend
            .transaction_snapshots(repository, id, dataset(), tokens)
            .unwrap()
            .value;
        assert_eq!(after.0, before.0);
        assert!(after.1.is_some());
        if before.1.is_some() {
            assert_eq!(after.1, before.1);
        }
        assert_eq!(
            local.publication_status(id, destination()).unwrap(),
            PublicationStatus::Available
        );
        assert!(local.recover(RESUME).unwrap().operations.is_empty());
        lab.assert_work_empty();
    }
    verify_destination_indexes(&lab, &local, &backend);
}

fn verify_destination_indexes(lab: &Lab, local: &Local<'_>, backend: &Repository) {
    local.compact().unwrap();
    let other = RepositoryId::from_random_bytes([3; 16]);
    let (aliased, _) = Local::open(
        &local.root,
        BTreeMap::from([(destination(), backend), (other, backend)]),
        RESUME,
    )
    .unwrap();
    let id = fs::read_to_string(lab.0.join("capture-id"))
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(
        local.publication_status(id, destination()).unwrap(),
        PublicationStatus::Available
    );
    assert_eq!(
        aliased.publication_status(id, other).unwrap(),
        PublicationStatus::Failed
    );
    let index = local
        .root
        .join("destinations")
        .join(destination().to_string())
        .join("published");
    fs::remove_file(index).unwrap();
    assert_eq!(
        local.publication_status(id, destination()).unwrap(),
        PublicationStatus::Partial
    );
}

#[test]
#[ignore = "requires DIRT_TEST_RESTIC and private Linux namespaces"]
fn restic_orphan_forget_requires_exact_authorization_and_preserves_other_data() {
    let lab = Lab::new();
    let backend = lab.new_restic();
    let (local, _) = lab.with_restic(&backend, ORPHANS);
    let independent = lab.restorable(&local);
    successful(
        lab.native_restic()
            .args(["backup", "--tag", "synthetic-unmanaged", "source"]),
    );
    let foreign_snapshots = || {
        successful(lab.native_restic().args([
            "snapshots",
            "--json",
            "--tag",
            "synthetic-unmanaged",
        ]))
    };
    let before = foreign_snapshots();
    let foreign = SnapshotId::parse(
        before
            .split_once("\"id\":\"")
            .unwrap()
            .1
            .split_once('"')
            .unwrap()
            .0,
    )
    .unwrap();
    let id = lab.capture(&local).id();
    fs::write(lab.0.join("capture-id"), id.to_string()).unwrap();
    lab.crash("publish", "native-complete");
    let report = local.recover(ORPHANS).unwrap();
    let entry = &report.operations[0];
    let RecoveryAction::Orphan(snapshot) = &entry.action else {
        panic!("{report:?}")
    };
    assert!(
        matches!(&local.recover(ORPHANS).unwrap().operations[0].action, RecoveryAction::Orphan(id) if id == snapshot)
    );
    assert!(matches!(
        local.forget_unpublished(entry.operation, &foreign),
        Err(Error::NoOwnedOrphan(_))
    ));
    lab.crash("forget", "native-forget");
    assert!(
        matches!(&local.recover(ORPHANS).unwrap().operations[0].action, RecoveryAction::OrphanForgotten(id) if id == snapshot)
    );
    assert_eq!(
        local.publication_status(id, destination()).unwrap(),
        PublicationStatus::Failed
    );
    assert_eq!(
        local
            .publication_status(independent, destination())
            .unwrap(),
        PublicationStatus::Available
    );
    assert_eq!(foreign_snapshots(), before);
    lab.assert_work_empty();
}

#[test]
#[ignore = "requires DIRT_TEST_RESTIC and private Linux namespaces"]
fn restic_restore_crash_matrix_only_installs_verified_output() {
    let lab = Lab::new();
    let backend = lab.new_restic();
    let (local, _) = lab.with_restic(&backend, ORPHANS);
    let id = lab.restorable(&local);
    fs::write(lab.0.join("capture-id"), id.to_string()).unwrap();
    let path = lab.0.join("restored");
    for (point, moved) in [
        ("intent", false),
        ("restore-mkdir", false),
        ("restore-reserved", false),
        ("restored", false),
        ("materialized", false),
        ("restore-rename", true),
        ("moved", true),
        ("done", true),
    ] {
        if moved {
            fs::create_dir(&path).unwrap();
        }
        lab.crash(if moved { "restore-empty" } else { "restore" }, point);
        if !moved {
            fs::create_dir(&path).unwrap();
            fs::write(path.join("unmanaged"), b"keep").unwrap();
        }
        let report = local.recover(RESUME).unwrap();
        if moved {
            assert_eq!(fs::read(path.join("file")).unwrap(), PAYLOAD, "{point}");
            if point != "done" {
                assert!(
                    matches!(&report.operations[0].action, RecoveryAction::RestoreCompleted(report) if report.is_match()),
                    "{point}: {report:?}"
                );
            }
        } else {
            assert!(
                matches!(
                    report.operations[0].action,
                    RecoveryAction::RestoreCancelled
                ),
                "{point}: {report:?}"
            );
            assert_eq!(fs::read(path.join("unmanaged")).unwrap(), b"keep");
            assert!(!path.join("file").exists());
        }
        assert!(local.recover(RESUME).unwrap().operations.is_empty());
        assert!(!fs::read_dir(&lab.0).unwrap().any(|e| {
            e.unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".dirt-stage-")
        }));
        lab.assert_work_empty();
        durable::remove_stage(&path).unwrap();
    }
}

#[test]
#[ignore = "requires DIRT_TEST_RESTIC and private Linux namespaces"]
fn restic_reported_incomplete_backup_stays_unpublished() {
    let lab = Lab::new();
    let _ = lab.new_restic();
    let wrapper = lab.0.join("restic-exit-three");
    fs::write(
        &wrapper,
        br#"#!/bin/sh
for arg do
  if [ "$arg" = backup ]; then
    "$DIRT_TEST_RESTIC" "$@" || exit $?
    exit 3
  fi
done
exec "$DIRT_TEST_RESTIC" "$@"
"#,
    )
    .unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o700)).unwrap();
    let backend = lab.adapter(&wrapper);
    let (local, _) = lab.with_restic(&backend, ORPHANS);
    let id = lab.capture(&local).id();
    assert!(matches!(
        local.publish(id, destination(), &OsRandom),
        Err(Error::Restic(error)) if matches!(error.error, dirt_restic::Error::Restic {
            exit: dirt_restic::Exit::Incomplete, ..
        })
    ));
    let report = local.recover(RESUME).unwrap();
    let entry = &report.operations[0];
    let RecoveryAction::Orphan(snapshot) = &entry.action else {
        panic!("{report:?}")
    };
    assert_eq!(
        local.publication_status(id, destination()).unwrap(),
        PublicationStatus::Partial
    );
    assert!(backend.read_metadata(id).is_err());
    local.forget_unpublished(entry.operation, snapshot).unwrap();
    assert_eq!(
        local.publication_status(id, destination()).unwrap(),
        PublicationStatus::Failed
    );
}

#[test]
fn missing_file_data_cannot_be_read_as_a_complete_capture() {
    let lab = Lab::new();
    let (local, _) = lab.open();
    let record = lab.capture(&local);
    let payload = fs::read_dir(local.store.payload_dir(record.id()))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    fs::remove_file(payload).unwrap();
    assert!(
        matches!(local.read_capture(record.id()), Err(Error::Io(e)) if e.kind() == io::ErrorKind::NotFound)
    );
    assert_eq!(
        local.catalog(dataset()).unwrap().record(record.id()),
        Some(&record)
    );
}

#[test]
#[ignore = "requires DIRT_TEST_RESTIC and private Linux namespaces"]
fn publication_intent_alone_has_no_backend_objects_and_can_resume() {
    let lab = Lab::new();
    let backend = lab.new_restic();
    let (local, _) = lab.with_restic(&backend, ORPHANS);
    let capture = lab.capture(&local).id();
    fs::write(lab.0.join("capture-id"), capture.to_string()).unwrap();
    lab.crash("publish", "intent");
    let report = local.recover(ORPHANS).unwrap();
    assert!(matches!(
        report.operations[0].action,
        RecoveryAction::PublicationPending
    ));
    assert_eq!(
        local.publication_status(capture, destination()).unwrap(),
        PublicationStatus::Failed
    );
    assert_eq!(
        successful(lab.native_restic().args(["snapshots", "--json"])).trim(),
        "[]"
    );
    let resumed = local.recover(RESUME).unwrap();
    assert_eq!(
        resumed.operations[0].operation,
        report.operations[0].operation
    );
    assert!(matches!(
        resumed.operations[0].action,
        RecoveryAction::PublicationCompleted
    ));
    assert_eq!(
        local.publication_status(capture, destination()).unwrap(),
        PublicationStatus::Available
    );
    assert!(local.recover(RESUME).unwrap().operations.is_empty());
}

fn require_or_skip(requirement: &str, reason: &str) {
    let required = std::env::var("DIRT_TEST_REQUIRE").unwrap_or_default();
    assert!(
        !required.split(',').any(|item| item == requirement),
        "required {requirement}: {reason}"
    );
    eprintln!("skipped {reason}");
}
