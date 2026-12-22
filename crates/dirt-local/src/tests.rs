mod conformance;
mod registry;
mod storage_peak;

use std::{
    collections::BTreeSet,
    env,
    io::{BufRead as _, BufReader, Write as _},
    os::unix::{
        fs::{MetadataExt as _, PermissionsExt as _},
        process::ExitStatusExt as _,
    },
    process::{Child, Command, ExitStatus, Stdio},
};

use dirt_backend::ErrorKind;
use dirt_capture::{AcquiredView, Capabilities, FailedCapture, LinuxLive, RelativePath};
use dirt_core::manifest::Timestamp;
use dirt_git::{GitDestination, test_support};
use dirt_platform::{OsClock, OsNameResolver, OsRandom, source::Stage};
use dirt_restic::{Location, PasswordSource, Repository};

use super::*;

type TestBindings<'a> = BTreeMap<RepositoryId, Box<dyn RepositoryBackend + 'a>>;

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
        let (local, report) = Local::open(&self.0.join("state"), BTreeMap::new(), RESUME).unwrap();
        if busy(&report) {
            let report = recover_after_inherited_lock(&local, RESUME);
            return (local, report);
        }
        (local, report)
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
        self.command_at(Path::new("/proc/self/exe"), action, point)
    }

    fn command_at(&self, executable: &Path, action: &str, point: &str) -> Command {
        let mut child = Command::new(executable);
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
            TestBindings::from([(
                destination(),
                Box::new(restic) as Box<dyn RepositoryBackend>,
            )]),
            mode,
        )
        .unwrap()
    }

    fn journal(&self) -> PathBuf {
        self.0.join("state/journal")
    }

    fn restorable(&self, local: &Local<'_>) -> CaptureId {
        let id = self.capture(local).id();
        local.publish_to(id, destination(), &OsRandom).unwrap();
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
    if let Some(label) = action.strip_prefix("registry:") {
        registry::child(&lab, label);
        return;
    }
    if let Some((backend, operation)) = action.split_once(':') {
        conformance::child(&lab, backend, operation);
        return;
    }
    if action == "peak-git" {
        storage_peak::child(&lab);
        return;
    }
    if action == "git-publish" {
        let repository = dirt_git::Repository::open(&lab.0.join("main.git")).unwrap();
        let (local, _) = open_git_lab(&lab, &repository, ORPHANS);
        let capture = fs::read_to_string(lab.0.join("capture-id"))
            .unwrap()
            .parse()
            .unwrap();
        let _ = local.publish_to(capture, destination(), &OsRandom).unwrap();
        return;
    }

    if matches!(action.as_str(), "publish" | "forget") {
        child_restic(&lab, &action);
        return;
    }
    let (local, _) = lab.open();
    match action.as_str() {
        "capture" => {
            lab.capture(&local);
        }
        "inherited-lock" => assert_recovery_waits_for_exec(&lab, &local),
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
            local.publish_to(capture, destination(), &OsRandom).unwrap();
        }
        "forget" => {
            let entry = &report.operations[0];
            let RecoveryAction::Orphan(id) = &entry.action else {
                panic!("expected orphan, got {:?}", entry.action);
            };
            local.cleanup_orphan(entry.operation, id).unwrap();
        }
        _ => unreachable!(),
    }
}

const CAPTURE_INTERRUPTION_POINTS: &[(&str, bool)] = &[
    ("intent", false),
    ("journal-write", false),
    ("journal-sync", false),
    ("acquiring", false),
    ("acquisition-reported", false),
    ("acquired", false),
    ("validated", false),
    ("store-staged", false),
    ("payload-write", false),
    ("payload-sync", false),
    ("payload-rename", false),
    ("payload-retained", false),
    ("seal-write", false),
    ("seal-sync", false),
    ("seal-rename", false),
    ("sealed-journal-torn", false),
    ("sealed-journal-write", true),
    ("sealed-journal-sync", true),
    ("sealed", true),
    ("store-rename", true),
    ("store-installed", true),
    ("store-published", true),
    ("done", true),
];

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
    for &(point, committed) in CAPTURE_INTERRUPTION_POINTS {
        let lab = Lab::new();
        conformance::sparse_source(&lab);
        lab.crash("capture", point);
        let op = interrupted_capture(&lab);
        let Intent::Capture { start, .. } = op.intent else {
            panic!("{point}: expected a capture intent, got {op:?}");
        };
        if committed {
            // Recovery has to use the installed capture, even with its source gone.
            fs::remove_dir_all(lab.0.join("source")).unwrap();
        }
        let (local, recovered) = lab.open();
        let expected = match (committed, point) {
            (false, _) => Some(RecoveryAction::CaptureRetryable(start)),
            (true, "done") => None,
            (true, _) => Some(RecoveryAction::CaptureCompleted),
        };
        assert_capture_recovery(point, &op, &recovered, expected.as_ref());
        assert_eq!(
            local.catalog_storage.store().record_ids().unwrap().len(),
            usize::from(committed),
            "{point}"
        );
        if committed {
            let capture = local
                .catalog_storage
                .store()
                .get_capture(start.id())
                .unwrap();
            assert!(capture.metadata.manifest.entries().iter().any(|entry| {
                entry
                    .metadata
                    .extended
                    .contains_key(&dirt_core::attribute::AttributeKey::linux_data())
            }));
        }
        lab.assert_work_empty();
        if !committed {
            let rolled_back = local.find(op.id).unwrap();
            let second = recover_after_inherited_lock(&local, RESUME);
            assert_capture_recovery(
                point,
                &rolled_back,
                &second,
                Some(&RecoveryAction::CaptureRetryable(start)),
            );
            assert_eq!(
                rolled_back.phase(),
                &Phase::RolledBack,
                "{point}: operation {}, recovery report {second:#?}",
                op.id
            );
            let record = local
                .retry_capture(
                    op.id,
                    acquisition(&LinuxLive, &Later, &mut OsNameResolver::default()),
                )
                .unwrap();
            assert_eq!(record.id(), start.id(), "{point}: explicit retry");
            assert_eq!(
                record.captured(),
                start.captured(),
                "{point}: explicit retry"
            );
        }
        let [id] = local.catalog_storage.store().record_ids().unwrap()[..] else {
            panic!("{point}")
        };
        let capture = local.read_capture(id).unwrap();
        assert_eq!(capture.record.id(), start.id(), "{point}");
        assert_eq!(capture.record.captured(), start.captured(), "{point}");
        let done = local.find(op.id).unwrap();
        let after_commit = recover_after_inherited_lock(&local, RESUME);
        assert_capture_recovery(point, &done, &after_commit, None);
        let rechecked = recover_after_inherited_lock(&local, RESUME);
        assert!(
            !rechecked.catalog_rebuilt,
            "{point}: operation {}, phase {:?}, expected no catalog rebuild (capture start {start:?}), recovery report {rechecked:#?}",
            op.id,
            done.phase(),
        );
        assert_capture_recovery(point, &done, &rechecked, None);
    }
}

fn interrupted_capture(lab: &Lab) -> Operation {
    let operations = Journal::lock(&lab.0.join("state"))
        .unwrap()
        .read()
        .unwrap()
        .operations;
    assert_eq!(operations.len(), 1, "{operations:#?}");
    operations.into_values().next().unwrap()
}

fn assert_capture_recovery(
    point: &str,
    op: &Operation,
    report: &RecoveryReport,
    expected: Option<&RecoveryAction>,
) {
    let matches = match (report.operations.as_slice(), expected) {
        ([], None) => true,
        ([entry], Some(action)) if entry.operation == op.id && entry.capture == op.capture => {
            match (&entry.action, action) {
                (
                    RecoveryAction::CaptureRetryable(actual),
                    RecoveryAction::CaptureRetryable(expected),
                ) => actual.id() == expected.id() && actual.captured() == expected.captured(),
                (RecoveryAction::CaptureCompleted, RecoveryAction::CaptureCompleted)
                | (RecoveryAction::Busy, RecoveryAction::Busy) => true,
                _ => false,
            }
        }
        _ => false,
    };
    assert!(
        matches,
        "{point}: operation {}, journal phase before recovery {:?}, expected {expected:?}, actual recovery report {report:#?}",
        op.id,
        op.phase(),
    );
}

#[test]
fn recovery_is_busy_until_inherited_capture_lock_closes_on_exec() {
    let lab = Lab::new();
    lab.crash("capture", "intent");
    // Other harness threads could fork and keep additional copies of the
    // descriptor. Run the controlled scenario in its own test process.
    let status = lab.spawn("inherited-lock", "").wait().unwrap();
    assert!(status.success(), "inherited-lock child: {status}");
}

fn assert_recovery_waits_for_exec(lab: &Lab, local: &Local<'_>) {
    let op = interrupted_capture(lab);
    let Intent::Capture { start, .. } = op.intent else {
        panic!("expected a capture intent, got {op:?}");
    };
    assert_eq!(op.phase(), &Phase::RolledBack);
    let lock = local.operation_lock(&op, true).unwrap();

    // Pass the locked open file description to the Python fixture on stdout.
    // It sets close-on-exec before forking and then drops its own copy. The
    // forked child waits for our signal before exec, and stays alive after exec.
    let mut fixture = Command::new("python3")
        .args(["-I", "-S", "-c", include_str!("tests/inherited_lock.py")])
        .stdin(Stdio::piped())
        .stdout(Stdio::from(lock))
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut control = fixture.stdin.take().unwrap();
    let mut status = BufReader::new(fixture.stderr.take().unwrap());
    let mut line = String::new();
    status.read_line(&mut line).unwrap();
    assert_eq!(line, "forked\n");

    let report = local.recover(RESUME).unwrap();
    assert_capture_recovery("before exec", &op, &report, Some(&RecoveryAction::Busy));
    assert_eq!(local.find(op.id).unwrap().phase(), &Phase::RolledBack);

    control.write_all(b"x").unwrap();
    line.clear();
    status.read_line(&mut line).unwrap();
    assert_eq!(line, "execed\n");
    let report = local.recover(RESUME).unwrap();
    assert_capture_recovery(
        "after exec",
        &op,
        &report,
        Some(&RecoveryAction::CaptureRetryable(start)),
    );

    drop(control);
    assert!(fixture.wait().unwrap().success());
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
    assert_eq!(
        recover_after_inherited_lock(&local, RESUME).ignored_tail_bytes,
        0
    );
    assert_eq!(
        local.catalog_storage.store().record_ids().unwrap(),
        [record.id()]
    );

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
    assert_eq!(local.catalog_storage.store().record_ids().unwrap().len(), 6);
    let contents = fs::read_to_string(lab.journal()).unwrap();
    let operations: Vec<_> = contents
        .lines()
        .map(|line| line.split(' ').nth(2).unwrap())
        .collect();
    assert_eq!(operations.len(), 42);
    assert_eq!(operations.iter().collect::<BTreeSet<_>>().len(), 6);
    for group in operations.chunks_exact(7) {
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
        assert!(recover_after_inherited_lock(&local, RESUME).catalog_rebuilt);
        assert_eq!(fs::read(&catalog).unwrap(), canonical);
    }
    lab.crash("capture", "acquired");
    let (_, report) = lab.open();
    let op = report.operations[0].operation;
    for point in ["compact-write", "compact-sync", "compact-rename"] {
        lab.crash("compact", point);
        let (_, report) = lab.open();
        assert_eq!(report.operations[0].operation, op);
        assert_eq!(
            local.catalog_storage.store().record_ids().unwrap(),
            [record.id()]
        );
    }
    let log = Journal::lock(&local.root).unwrap().read().unwrap();
    assert_eq!(log.operations.len(), 2);
    assert!(log.operations.contains_key(&op));
    assert!(
        log.operations
            .values()
            .any(|op| op.capture == record.id() && op.seal().is_some())
    );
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

fn busy(report: &RecoveryReport) -> bool {
    report
        .operations
        .iter()
        .any(|entry| matches!(entry.action, RecoveryAction::Busy))
}

// A concurrent test's fork can inherit a capture lock. flock belongs to the
// open file description, so the child's close-on-exec copy can keep it locked
// after the parent closes its copy. Retry only Busy and keep the test bounded.
fn recover_after_inherited_lock(local: &Local<'_>, mode: RecoveryMode) -> RecoveryReport {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        let report = local.recover(mode).unwrap();
        if !busy(&report) || std::time::Instant::now() >= deadline {
            return report;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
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
    let report = recover_after_inherited_lock(&local, RESUME);
    let entry = &report.operations[0];
    assert!(
        matches!(entry.action, RecoveryAction::CaptureRetryable(_)),
        "{entry:?}"
    );
    assert!(
        local
            .catalog_storage
            .store()
            .record_ids()
            .unwrap()
            .is_empty()
    );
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
fn retry_provenance_records_changed_options_and_reservation_separately() {
    struct Later;
    impl Clock for Later {
        fn now(&self) -> Timestamp {
            Timestamp {
                seconds: 2_000_000_000,
                nanoseconds: 42,
            }
        }
    }

    let lab = Lab::new();
    let (local, _) = lab.open();
    let parent = lab.capture(&local);
    lab.crash("capture", "acquiring");
    let report = recover_after_inherited_lock(&local, RESUME);
    let [entry] = report.operations.as_slice() else {
        panic!("{report:?}")
    };
    let RecoveryAction::CaptureRetryable(reservation) = entry.action else {
        panic!("{entry:?}")
    };
    let mut resolver = OsNameResolver::default();
    let options = Options {
        exclusions: dirt_capture::Exclusions::exact([b"file"]).unwrap(),
        retries: 0,
        ..Options::default()
    };
    let record = local
        .retry_capture(
            entry.operation,
            Acquisition {
                provider: &LinuxLive,
                options: &options,
                clock: &Later,
                resolver: &mut resolver,
                parents: vec![parent.id()],
            },
        )
        .unwrap();

    assert_eq!(record.captured(), reservation.captured());
    assert_eq!(record.parents(), [parent.id()]);
    let capture = local.read_capture(record.id()).unwrap();
    let provenance = capture.metadata.provenance.unwrap();
    assert_eq!(provenance.started, Later.now());
    assert_eq!(provenance.finished, Later.now());
    assert_eq!(
        &provenance.exclusions,
        &options.exclusions.paths().cloned().collect()
    );
    let journal = fs::read_to_string(lab.journal()).unwrap();
    let contexts: Vec<_> = journal
        .lines()
        .filter_map(|line| {
            let fields: Vec<_> = line.split(' ').collect();
            (fields[2] == entry.operation.to_string() && fields[8] == "acquiring")
                .then(|| String::from_utf8(journal::unhex(fields[9]).unwrap()).unwrap())
        })
        .collect();
    assert_eq!(
        contexts,
        [
            "retries 2\nnames exact-bytes false\nparents\n".to_owned(),
            format!(
                "retries 0\nnames exact-bytes false\nparents {}\nexclude 66696c65\n",
                parent.id()
            ),
        ]
    );
    assert!(matches!(
        local.cancel_capture(parent.id()),
        Err(Error::CaptureReferenced { capture, child }) if capture == parent.id() && child == record.id()
    ));
}

#[test]
fn a_new_capture_cannot_replace_an_existing_store_identity() {
    struct Collision;
    impl RandomSource for Collision {
        fn fill(&self, bytes: &mut [u8]) -> Result<(), PlatformError> {
            bytes.fill(17);
            Ok(())
        }
    }

    let lab = Lab::new();
    let (local, _) = lab.open();
    let record = local
        .capture(
            dataset(),
            &lab.0.join("source"),
            &Collision,
            acquisition(&LinuxLive, &OsClock, &mut OsNameResolver::default()),
        )
        .unwrap();
    fs::write(lab.0.join("source/file"), b"changed same-ID source").unwrap();
    let attempt = local.capture(
        dataset(),
        &lab.0.join("source"),
        &Collision,
        acquisition(&LinuxLive, &OsClock, &mut OsNameResolver::default()),
    );
    assert!(matches!(attempt, Err(Error::CaptureMismatch(id)) if id == record.id()));
    assert_eq!(local.read_capture(record.id()).unwrap().record, record);
    lab.assert_work_empty();
}

fn verify_destination_indexes(lab: &Lab, local: &Local<'_>, backend: &Repository) {
    local.compact().unwrap();
    let other = RepositoryId::from_random_bytes([3; 16]);
    let (aliased, _) = Local::open(
        &local.root,
        TestBindings::from([
            (
                destination(),
                Box::new(backend) as Box<dyn RepositoryBackend>,
            ),
            (other, Box::new(backend) as Box<dyn RepositoryBackend>),
        ]),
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
    let foreign = NativeLocator::parse(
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
    let report = recover_after_inherited_lock(&local, ORPHANS);
    let entry = &report.operations[0];
    let RecoveryAction::Orphan(snapshot) = &entry.action else {
        panic!("{report:?}")
    };
    assert!(
        matches!(&recover_after_inherited_lock(&local, ORPHANS).operations[0].action, RecoveryAction::Orphan(id) if id == snapshot)
    );
    assert!(matches!(
        local.cleanup_orphan(entry.operation, &foreign),
        Err(Error::Backend(error)) if error.kind == ErrorKind::Unauthorized
    ));
    lab.crash("forget", "native-forget");
    assert!(
        matches!(&recover_after_inherited_lock(&local, ORPHANS).operations[0].action, RecoveryAction::OrphanRemoved(id) if id == snapshot)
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
        local.publish_to(id, destination(), &OsRandom),
        Err(Error::Backend(error)) if std::error::Error::source(&error)
            .and_then(|source| source.downcast_ref::<dirt_restic::OperationError>())
            .is_some_and(|source| matches!(source.error, dirt_restic::Error::Restic {
                exit: dirt_restic::Exit::Incomplete, ..
            }))
    ));
    let report = recover_after_inherited_lock(&local, RESUME);
    let entry = &report.operations[0];
    let RecoveryAction::Orphan(snapshot) = &entry.action else {
        panic!("{report:?}")
    };
    assert_eq!(
        local.publication_status(id, destination()).unwrap(),
        PublicationStatus::Partial
    );
    assert!(backend.read_metadata(id).is_err());
    local.cleanup_orphan(entry.operation, snapshot).unwrap();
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
    let payload = fs::read_dir(local.catalog_storage.store().payload_dir(record.id()))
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
    let report = recover_after_inherited_lock(&local, ORPHANS);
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
    let resumed = recover_after_inherited_lock(&local, RESUME);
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
    assert!(
        recover_after_inherited_lock(&local, RESUME)
            .operations
            .is_empty()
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

fn git_remotes(lab: &Lab) -> BTreeMap<RepositoryId, dirt_git::Remote> {
    ["remote-a.git", "remote-b.git"]
        .into_iter()
        .enumerate()
        .map(|(index, name)| {
            let id = RepositoryId::from_random_bytes([u8::try_from(index + 10).unwrap(); 16]);
            let path = lab.0.join(name);
            let ssh = lab.0.join("ssh-fixture");
            let mut ssh_command = None;
            let url = if index == 0 {
                format!("file://{}", path.display()).into()
            } else if ssh.exists() {
                ssh_command = Some(ssh.into_os_string());
                format!("ssh://fixture@host.invalid{}", path.display()).into()
            } else {
                path.into_os_string()
            };
            (
                id,
                dirt_git::Remote {
                    url,
                    ssh_command,
                    credential_helper: None,
                },
            )
        })
        .collect()
}

fn open_git_lab<'a>(
    lab: &Lab,
    repository: &'a dirt_git::Repository,
    mode: RecoveryMode,
) -> (Local<'a>, RecoveryReport) {
    let git = GitDestination {
        repository,
        remotes: git_remotes(lab),
    };
    Local::open(
        &lab.0.join("state"),
        TestBindings::from([(destination(), Box::new(git) as Box<dyn RepositoryBackend>)]),
        mode,
    )
    .unwrap()
}

fn add_foreign_ref(repo: &dirt_git::Repository) -> Vec<u8> {
    let mut git = Command::new("/usr/bin/git");
    git.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .envs([
            ("GIT_CONFIG_NOSYSTEM", "1"),
            ("GIT_CONFIG_GLOBAL", "/dev/null"),
            ("GIT_AUTHOR_NAME", "foreign"),
            ("GIT_AUTHOR_EMAIL", "foreign@fixture.invalid"),
            ("GIT_COMMITTER_NAME", "foreign"),
            ("GIT_COMMITTER_EMAIL", "foreign@fixture.invalid"),
            ("GIT_AUTHOR_DATE", "@1700000000 +0000"),
            ("GIT_COMMITTER_DATE", "@1700000000 +0000"),
        ])
        .arg("--git-dir")
        .arg(repo.path());
    let mut command = |args: &[&str]| {
        let result = git.args(args).output().unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        String::from_utf8(result.stdout).unwrap()
    };
    let tree = command(&["mktree"]);
    let mut commit = Command::new("/usr/bin/git");
    commit
        .env_clear()
        .envs(git.get_envs().map(|(key, value)| (key, value.unwrap())))
        .arg("--git-dir")
        .arg(repo.path())
        .args(["commit-tree", tree.trim(), "-m", "synthetic foreign branch"]);
    let output = commit.output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let oid = String::from_utf8(output.stdout).unwrap();
    let result = Command::new("/usr/bin/git")
        .arg("--git-dir")
        .arg(repo.path())
        .args([
            "-c",
            "core.logAllRefUpdates=false",
            "update-ref",
            "refs/heads/foreign",
            oid.trim(),
        ])
        .output()
        .unwrap();
    assert!(result.status.success());
    oid.into_bytes()
}

const CAPTURE_ACCOUNT: &str = "dirt-synthetic-capture-account";

struct CrashIdentity {
    user: String,
    hostname: String,
    private: Option<PrivateCrashHost>,
}

struct PrivateCrashHost {
    hostname: String,
    fixture: Lab,
}

impl PrivateCrashHost {
    fn new() -> Self {
        let fixture = Lab::new();
        // The namespace wrapper cannot resolve /proc/self/exe to the test
        // harness. Copy its current executable once, independent of relinks.
        fs::copy("/proc/self/exe", fixture.0.join("test-child")).unwrap();
        Self {
            hostname: format!("dirt-crash-{}", new_capture_id(&OsRandom).unwrap()),
            fixture,
        }
    }
}

impl CrashIdentity {
    fn new() -> Self {
        let private = test_support::uts_available();
        if !private {
            let requirements = env::var("DIRT_TEST_REQUIRE").unwrap_or_default();
            assert!(
                !requirements.split(',').any(|name| name == "userns"),
                "required private UTS namespaces are unavailable"
            );
        }
        Self {
            user: successful(Command::new("/usr/bin/id").arg("-un"))
                .trim()
                .into(),
            hostname: successful(&mut Command::new("/usr/bin/hostname"))
                .trim()
                .into(),
            private: private.then(PrivateCrashHost::new),
        }
    }
}

fn git_crash_repos(lab: &Lab) -> [dirt_git::Repository; 3] {
    ["main.git", "remote-a.git", "remote-b.git"]
        .map(|name| dirt_git::Repository::init(&lab.0.join(name)).unwrap())
}

#[test]
fn git_publication_and_direct_transfer_crash_matrix() {
    let cases = [
        ("intent", false, false),
        ("git-before-blob", false, false),
        ("git-after-blob", false, false),
        ("git-native-complete", false, false),
        ("git-complete", false, false),
        ("git-before-capture-ref", false, false),
        ("git-capture-ref-prepared", false, false),
        ("git-after-capture-ref", true, false),
        ("git-capture-ref", true, false),
        ("verified", true, false),
        ("git-before-record-ref", true, false),
        ("git-record-ref-prepared", true, false),
        ("git-after-record-ref", true, true),
        ("git-record", true, true),
        ("git-before-remote", true, true),
        ("git-direct-before-blob", true, true),
        ("git-direct-after-blob", true, true),
        ("git-direct-before-capture-ref", true, true),
        ("git-direct-capture-ref-prepared", true, true),
        ("git-direct-after-capture-ref", true, true),
        ("git-direct-verified", true, true),
        ("git-direct-before-record-ref", true, true),
        ("git-direct-record-ref-prepared", true, true),
        ("git-direct-after-record-ref", true, true),
        ("git-after-remote", true, true),
        ("git-direct-written", true, true),
        (
            "git-direct-written-0b0b0b0b-0b0b-4b0b-8b0b-0b0b0b0b0b0b",
            true,
            true,
        ),
        ("git-index-write", true, true),
        ("git-index-sync", true, true),
        ("git-index-rename", true, true),
        ("indexed", true, true),
        ("done", true, true),
    ];
    let identity = CrashIdentity::new();
    for (point, complete, marked) in cases {
        verify_git_publication_crash(point, complete, marked, &identity);
    }
}

fn verify_git_publication_crash(
    point: &str,
    complete: bool,
    marked: bool,
    identity: &CrashIdentity,
) {
    let lab = Lab::new();
    let [main, remote_a, remote_b] = git_crash_repos(&lab);
    let network = point.contains("-network-") || point == "git-pushed";
    if network {
        configure_git_ssh_fixture(&lab);
    }
    let foreign = add_foreign_ref(&remote_a);
    let (local, _) = open_git_lab(&lab, &main, RESUME);
    let record = lab.capture(&local);
    fs::write(lab.0.join("capture-id"), record.id().to_string()).unwrap();
    let mut child = spawn_git_crash(&lab, point, identity.private.as_ref());
    let pid = child.id().to_string();
    expect_abort(child.wait().unwrap(), point);
    let pair = main.capture_refs(record.dataset(), record.id()).unwrap();
    assert_eq!(pair.complete.is_some(), complete, "{point}");
    assert_eq!(pair.record.is_some(), marked, "{point}");
    let wanted = if point == "done" {
        PublicationStatus::Available
    } else if complete {
        PublicationStatus::Partial
    } else {
        PublicationStatus::Failed
    };
    assert_eq!(
        local
            .publication_status(record.id(), destination())
            .unwrap(),
        wanted,
        "{point}"
    );
    if network {
        let remote = remote_b
            .capture_refs(record.dataset(), record.id())
            .unwrap();
        assert_eq!(
            remote.complete.is_some(),
            point != "git-before-network-capture"
        );
        assert_eq!(
            remote.record.is_some(),
            matches!(point, "git-after-network-record" | "git-pushed")
        );
        assert_eq!(remote_a.list_records(None).unwrap(), vec![record.clone()]);
    } else {
        assert_direct_crash_state(point, &record, &remote_a, &remote_b);
    }
    if point == "git-direct-written-0b0b0b0b-0b0b-4b0b-8b0b-0b0b0b0b0b0b" {
        assert_eq!(remote_a.list_records(None).unwrap(), vec![record.clone()]);
        assert_eq!(remote_b.list_records(None).unwrap(), vec![record.clone()]);
    }
    assert_interrupted_git_store_privacy(
        &lab.0,
        [&main, &remote_a, &remote_b],
        identity,
        &pid,
        point,
    );
    let recovered = recover_after_inherited_lock(&local, RESUME);
    assert_git_recovered_once(point, &recovered);
    assert!(
        recover_after_inherited_lock(&local, RESUME)
            .operations
            .is_empty(),
        "{point}"
    );
    assert_eq!(
        local
            .publication_status(record.id(), destination())
            .unwrap(),
        PublicationStatus::Available,
        "{point}"
    );
    assert_eq!(
        fs::read(remote_a.path().join("refs/heads/foreign")).unwrap(),
        foreign,
        "{point}"
    );
    for repo in [&main, &remote_a, &remote_b] {
        assert_eq!(
            repo.list_records(None).unwrap(),
            vec![record.clone()],
            "{point}"
        );
        assert!(repo.missing_pairs().unwrap().is_empty(), "{point}");
    }
    lab.assert_work_empty();
}

fn spawn_git_crash(lab: &Lab, point: &str, private: Option<&PrivateCrashHost>) -> Child {
    let mut child = match private {
        Some(host) => lab.command_at(&host.fixture.0.join("test-child"), "git-publish", point),
        None => lab.command("git-publish", point),
    };
    child
        .env("USER", CAPTURE_ACCOUNT)
        .env("LOGNAME", CAPTURE_ACCOUNT);
    match private {
        Some(host) => test_support::in_uts(&child, &host.hostname).spawn(),
        None => child.spawn(),
    }
    .unwrap()
}

fn assert_git_recovered_once(point: &str, recovered: &RecoveryReport) {
    assert_eq!(
        recovered.operations.len(),
        usize::from(point != "done"),
        "{point}: {recovered:?}"
    );
    for entry in &recovered.operations {
        assert!(
            matches!(entry.action, RecoveryAction::PublicationCompleted),
            "{point}: {entry:?}"
        );
    }
}

fn configure_git_ssh_fixture(lab: &Lab) {
    let ssh = lab.0.join("ssh-fixture");
    fs::write(
        &ssh,
        br#"#!/bin/sh
unset GIT_CONFIG_PARAMETERS
while [ "$#" -gt 1 ]; do shift; done
exec /bin/sh -c "$1"
"#,
    )
    .unwrap();
    fs::set_permissions(ssh, fs::Permissions::from_mode(0o755)).unwrap();
}

fn assert_interrupted_git_store_privacy(
    root: &Path,
    repos: [&dirt_git::Repository; 3],
    identity: &CrashIdentity,
    pid: &str,
    point: &str,
) {
    let needle = format!("receive-pack {pid} on ");
    let mut needles: Vec<&[u8]> = vec![
        CAPTURE_ACCOUNT.as_bytes(),
        identity.user.as_bytes(),
        identity.hostname.as_bytes(),
        root.as_os_str().as_encoded_bytes(),
        needle.as_bytes(),
        b"fetch-pack ",
        b"receive-pack ",
    ];
    if let Some(host) = &identity.private {
        needles.push(host.hostname.as_bytes());
    }
    for repo in repos {
        test_support::scan_store(repo, &needles).unwrap_or_else(|error| panic!("{point}: {error}"));
        assert!(!repo.path().join("FETCH_HEAD").exists(), "{point}");
    }
}

fn assert_direct_crash_state(
    point: &str,
    record: &CaptureRecord,
    remote_a: &dirt_git::Repository,
    remote_b: &dirt_git::Repository,
) {
    if point.starts_with("git-direct-written-") {
        return;
    }
    if point.starts_with("git-direct-")
        || point == "git-after-remote"
        || point == "git-direct-written"
    {
        let interrupted = remote_a
            .capture_refs(record.dataset(), record.id())
            .unwrap();
        let direct_complete = [
            "git-direct-after-capture-ref",
            "git-direct-verified",
            "git-direct-before-record-ref",
            "git-direct-record-ref-prepared",
            "git-direct-after-record-ref",
            "git-after-remote",
            "git-direct-written",
        ]
        .contains(&point);
        let direct_record = [
            "git-direct-after-record-ref",
            "git-after-remote",
            "git-direct-written",
        ]
        .contains(&point);
        assert_eq!(interrupted.complete.is_some(), direct_complete, "{point}");
        assert_eq!(interrupted.record.is_some(), direct_record, "{point}");
        assert!(remote_b.list_records(None).unwrap().is_empty(), "{point}");
    }
}

#[test]
fn git_orphan_requires_authorization_and_reports_stale_ref_lock() {
    let lab = Lab::new();
    let [main, _, _] = git_crash_repos(&lab);
    let (local, _) = open_git_lab(&lab, &main, RESUME);
    let record = lab.capture(&local);
    fs::write(lab.0.join("capture-id"), record.id().to_string()).unwrap();
    lab.crash("git-publish", "git-after-capture-ref");
    let report = recover_after_inherited_lock(&local, ORPHANS);
    let [
        RecoveryEntry {
            operation,
            action: RecoveryAction::Orphan(oid),
            ..
        },
    ] = report.operations.as_slice()
    else {
        panic!("{report:?}");
    };
    let invalid = NativeLocator::parse(&"1".repeat(40)).unwrap();
    assert!(matches!(
        local.cleanup_orphan(*operation, &invalid),
        Err(Error::Backend(error)) if error.kind == ErrorKind::Unauthorized
    ));
    let lock = main.path().join(format!(
        "refs/dirt/datasets/{}/captures/{}.lock",
        record.dataset(),
        record.id()
    ));
    fs::write(&lock, b"synthetic stale lock").unwrap();
    let report = recover_after_inherited_lock(&local, RESUME);
    assert!(
        matches!(report.operations.as_slice(),[RecoveryEntry { action: RecoveryAction::Failed(Error::Backend(error)), .. }] if error.kind == ErrorKind::Busy
            && matches!(std::error::Error::source(error).and_then(|source|
                source.downcast_ref::<dirt_git::Error>()), Some(dirt_git::Error::StaleLock(_))))
    );
    let other = lock.with_file_name("unrelated.lock");
    fs::write(&other, b"foreign lock fixture").unwrap();
    main.clear_stale_locks(record.dataset(), record.id())
        .unwrap();
    assert!(!lock.exists() && other.exists());
    local.cleanup_orphan(*operation, oid).unwrap();
    assert!(main.missing_pairs().unwrap().is_empty());
    assert!(
        recover_after_inherited_lock(&local, RESUME)
            .operations
            .is_empty()
    );
}

#[test]
fn git_network_replication_crash_matrix() {
    let identity = CrashIdentity::new();
    for point in [
        "git-before-network-capture",
        "git-after-network-capture",
        "git-after-network-record",
        "git-pushed",
    ] {
        verify_git_publication_crash(point, true, true, &identity);
    }
}

#[test]
fn invalid_legacy_native_recovery_is_reported_and_retained() {
    for version in [1, 2] {
        let lab = Lab::new();
        let (local, _) = lab.open();
        let record = lab.capture(&local);
        let id = OperationId(new_capture_id(&OsRandom).unwrap());
        let mut lines = fs::read_to_string(lab.journal()).unwrap();
        let append = |lines: &mut String, payload: &str| {
            use std::fmt::Write as _;
            writeln!(lines, "{} {payload}", journal::checksum(payload.as_bytes())).unwrap();
        };
        let restic = lab.adapter(Path::new("/usr/bin/git"));
        let git = dirt_git::Repository::init(&lab.0.join("codec.git")).unwrap();
        let git = GitDestination {
            repository: &git,
            remotes: BTreeMap::new(),
        };
        let common = format!("{} {} {}", record.id(), record.dataset(), destination());
        let backend: Box<dyn RepositoryBackend> = if version == 1 {
            // Valid envelope and snapshot ID, invalid pair of native host tokens.
            let token = format!("dirt-{}", "a".repeat(32));
            append(
                &mut lines,
                &format!(
                    "1 {id} 0 publish {common} intent - {} {token} {token}",
                    "a".repeat(64)
                ),
            );
            Box::new(&restic)
        } else {
            let fingerprint = git.repository_binding();
            append(
                &mut lines,
                &format!("2 {id} 0 git-publish {common} intent - {fingerprint}"),
            );
            // Valid object ID, invalid ordering before the complete commit.
            append(
                &mut lines,
                &format!(
                    "2 {id} 1 git-publish {common} git-record {} {fingerprint}",
                    "b".repeat(40)
                ),
            );
            Box::new(git)
        };
        fs::write(lab.journal(), lines).unwrap();
        let (bound, report) = Local::open(
            &local.root,
            TestBindings::from([(destination(), backend)]),
            RESUME,
        )
        .unwrap();
        let [entry] = report.operations.as_slice() else {
            panic!("{report:?}")
        };
        assert_eq!(entry.operation, id);
        assert!(
            matches!(&entry.action, RecoveryAction::Failed(Error::Backend(error)) if error.kind == ErrorKind::Integrity)
        );
        bound.compact().unwrap();
        let report = recover_after_inherited_lock(&bound, RESUME);
        let [entry] = report.operations.as_slice() else {
            panic!("{report:?}")
        };
        assert_eq!(entry.operation, id);
        assert!(
            matches!(&entry.action, RecoveryAction::Failed(Error::Backend(error)) if error.kind == ErrorKind::Integrity)
        );
    }
}

#[test]
fn scratch_is_not_placement_and_other_cleanup_preserves_the_installed_set() {
    let lab = Lab::new();
    let (local, _) = lab.open();
    let existing = lab.capture(&local);
    let baseline = local.read_capture(existing.id()).unwrap();
    let installed = local.catalog_storage.store().capture_dir(existing.id());
    let seal = fs::read(installed.join("seal")).unwrap();
    assert!(local.placement(dataset(), existing.id()).unwrap().local);

    lab.crash("capture", "sealed");
    let log = Journal::lock(&local.root).unwrap().read().unwrap();
    let scratch = log
        .operations
        .values()
        .find(|operation| matches!(operation.phase(), Phase::Sealed(_)))
        .unwrap();
    assert!(
        local
            .staging
            .staged_store(scratch.id)
            .get_capture(scratch.capture)
            .is_ok()
    );
    assert_eq!(
        local.placement(dataset(), scratch.capture).unwrap(),
        CapturePlacement::default()
    );
    local.cancel_capture(scratch.capture).unwrap();
    assert_eq!(
        local.placement(dataset(), scratch.capture).unwrap(),
        CapturePlacement::default()
    );
    lab.assert_work_empty();

    lab.crash("capture", "acquired");
    let report = recover_after_inherited_lock(&local, RESUME);
    assert!(matches!(report.operations.as_slice(), [entry]
        if matches!(entry.action, RecoveryAction::CaptureRetryable(_))));
    local.compact().unwrap();
    local.rebuild().unwrap();
    assert_eq!(local.read_capture(existing.id()).unwrap(), baseline);
    assert_eq!(fs::read(installed.join("seal")).unwrap(), seal);
    assert!(local.placement(dataset(), existing.id()).unwrap().local);
    lab.assert_work_empty();
}
