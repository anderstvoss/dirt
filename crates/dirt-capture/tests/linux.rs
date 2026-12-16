#![cfg(target_os = "linux")]

use std::{
    cell::Cell,
    env,
    ffi::OsStr,
    fs::{self, DirBuilder, File, Permissions},
    io::{self, Read},
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, MetadataExt, PermissionsExt, symlink},
        net::UnixListener,
    },
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
};

use dirt_capture::{
    AcquiredView, Capabilities, DeclaredLimit, Exclusions, FailedCapture, FailureKind, LinuxLive,
    Options, Provider, ScanError, Scanned, SourceEntry, scan,
};
use dirt_core::{
    encoding::{decode_manifest, encode_manifest},
    hash::HashAlgorithm,
    identity::DatasetId,
    manifest::{EntryKind, Ownership, Timestamp},
    naming::{NameComparison, NamingRules},
    observations::ObservationTable,
};
use dirt_platform::{
    Clock, Field, Limit, Lookup, NameResolver, PlatformError, RandomSource, XattrRead,
    source::{LinuxRoot, Node, NotificationLimit, Stamp},
};

struct Lab {
    root: PathBuf,
    source: PathBuf,
}

impl Lab {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = env::temp_dir().join(format!(
            "dirt-capture-fixture-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        DirBuilder::new().mode(0o700).create(&root).unwrap();
        let source = root.join("source");
        fs::create_dir(&source).unwrap();
        Self { root, source }
    }

    fn scan(&self, options: &Options) -> Result<Scanned, ScanError> {
        self.with(&LinuxLive, options, &Samples::default())
    }

    fn with(
        &self,
        provider: &impl Provider,
        options: &Options,
        samples: &Samples,
    ) -> Result<Scanned, ScanError> {
        scan(
            provider,
            &self.source,
            &self.root,
            options,
            samples,
            samples,
            &mut FixtureNames,
        )
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        let _ = fs::set_permissions(
            self.source.join("denied-dir"),
            Permissions::from_mode(0o700),
        );
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[derive(Default)]
struct Samples {
    calls: Cell<u32>,
    time: Cell<u32>,
}

impl Clock for Samples {
    fn now(&self) -> Timestamp {
        let nanoseconds = self.time.get();
        self.time.set(nanoseconds + 1);
        Timestamp {
            seconds: 42,
            nanoseconds,
        }
    }
}

impl RandomSource for Samples {
    fn fill(&self, bytes: &mut [u8]) -> Result<(), PlatformError> {
        let calls = self.calls.get() + 1;
        self.calls.set(calls);
        bytes.fill(u8::try_from(calls).unwrap());
        Ok(())
    }
}

struct FixtureNames;

impl NameResolver for FixtureNames {
    fn user(&mut self, _: u32) -> Lookup {
        Lookup::Found(b"user-fixture".to_vec())
    }

    fn group(&mut self, _: u32) -> Lookup {
        Lookup::Found(b"group-fixture".to_vec())
    }
}

fn raw(name: &[u8]) -> Vec<Vec<u8>> {
    vec![name.to_vec()]
}

#[test]
fn manifest_fields_observations_and_spool_round_trip() {
    let lab = Lab::new();
    let raw_file = OsStr::from_bytes(b"file-\xff");
    let path = lab.source.join(raw_file);
    let payload = b"synthetic\0bytes";
    fs::write(&path, payload).unwrap();
    fs::write(lab.source.join("duplicate"), payload).unwrap();
    fs::write(lab.source.join("empty"), []).unwrap();
    fs::hard_link(&path, lab.source.join("alias")).unwrap();
    fs::create_dir(lab.source.join("subdir")).unwrap();
    symlink(raw_file, lab.source.join("link")).unwrap();
    dirt_platform::set_xattr(&path, b"user.raw-\xff", b"value\0\xff").unwrap();
    let mtime = Timestamp {
        seconds: 1_600_000_001,
        nanoseconds: 123_456_789,
    };
    dirt_platform::set_mtime(&path, mtime).unwrap();
    fs::set_permissions(&path, Permissions::from_mode(0o640)).unwrap();
    let fs_meta = fs::metadata(&path).unwrap();

    let capture = lab.scan(&Options::default()).unwrap();
    let entries = capture.manifest.entries();
    let [alias, duplicate, empty, file, link, directory] = entries else {
        panic!("expected six entries");
    };
    assert_eq!(file.path.components(), raw(raw_file.as_bytes()));
    assert_eq!(file.metadata.mode, Some(0o640));
    assert_eq!(file.metadata.mtime, Some(mtime));
    assert_eq!(
        file.metadata.owner,
        Some(Ownership {
            uid: fs_meta.uid(),
            gid: fs_meta.gid()
        })
    );
    assert_eq!(
        file.metadata.xattrs.as_ref().unwrap()[b"user.raw-\xff".as_slice()],
        b"value\0\xff"
    );
    assert_eq!(file.metadata, alias.metadata);
    assert!(file.metadata.hardlink_group.is_some());
    assert!(duplicate.metadata.hardlink_group.is_none());
    assert_eq!(duplicate.kind, file.kind);
    assert!(matches!(directory.kind, EntryKind::Directory));
    assert_eq!(
        link.kind,
        EntryKind::Symlink {
            target: raw_file.as_bytes().to_vec()
        }
    );
    assert!(link.metadata.xattrs.as_ref().unwrap().is_empty());
    let EntryKind::RegularFile { size, digest } = &file.kind else {
        panic!("expected regular file")
    };
    assert_eq!(*size, payload.len() as u64);
    let mut hash = HashAlgorithm::Sha256.hasher(1);
    hash.update(payload);
    assert_eq!(digest.0, hash.finalize());
    let blob = capture.spool.blob_path(digest).unwrap();
    assert_eq!(fs::read(&blob).unwrap(), payload);
    assert_eq!(fs::read_dir(blob.parent().unwrap()).unwrap().count(), 1);
    assert_eq!(fs::metadata(&blob).unwrap().nlink(), 1);
    assert!(
        matches!(&empty.kind, EntryKind::RegularFile { size: 0, digest }
        if !capture.spool.blob_path(digest).unwrap().exists())
    );
    assert_eq!(
        decode_manifest(&encode_manifest(&capture.manifest).unwrap()).unwrap(),
        capture.manifest
    );
    assert_observations(&capture, &fs_meta, &file.path);
    drop(capture);
    assert!(!blob.exists());
}

fn assert_observations(
    capture: &Scanned,
    fs_meta: &fs::Metadata,
    file: &dirt_core::manifest::EntryPath,
) {
    assert!(
        matches!(&capture.observations.users, ObservationTable::Supported(users)
        if users[&fs_meta.uid()] == b"user-fixture")
    );
    assert!(
        matches!(&capture.observations.groups, ObservationTable::Supported(groups)
        if groups[&fs_meta.gid()] == b"group-fixture")
    );
    if let ObservationTable::Supported(times) = &capture.observations.birth_times {
        // The collection excludes the implicit root and preserves all reported rows.
        assert!(times.contains_key(file));
    } else {
        assert!(
            capture
                .report
                .limits
                .contains(&DeclaredLimit::BirthTimesUnavailable)
        );
    }
    assert!(
        !capture
            .report
            .limits
            .contains(&DeclaredLimit::SparseExtentLayout)
    );
    assert!(
        capture
            .report
            .limits
            .contains(&DeclaredLimit::UnsavedApplicationState)
    );
    if fs_meta.uid() != 0 {
        assert!(
            capture
                .report
                .limits
                .contains(&DeclaredLimit::TrustedXattrsMayBeHidden)
        );
    }
    assert_eq!(
        capture.report.provider.consistency.label(),
        "live, mutation-detected, not atomic"
    );
}

#[test]
fn reports_all_unreadable_fields_and_accepts_only_predeclared_exclusions() {
    let lab = Lab::new();
    let denied = lab.source.join("denied-file");
    fs::write(&denied, b"secret fixture").unwrap();
    let denied_dir = lab.source.join("denied-dir");
    fs::create_dir(&denied_dir).unwrap();
    for path in [
        b"".as_slice(),
        b"/file",
        b"dir/../file",
        b"file/",
        b"file\0",
    ] {
        assert!(Exclusions::exact([path]).is_err());
    }
    if fs::metadata(&denied).unwrap().uid() == 0 {
        require_or_skip("ordinary", "permission checks: run as an ordinary user");
        return;
    }
    dirt_platform::set_xattr(&denied, b"user.first", b"fixture").unwrap();
    dirt_platform::set_xattr(&denied, b"user.second", b"fixture").unwrap();
    for path in [&denied, &denied_dir] {
        fs::set_permissions(path, Permissions::from_mode(0o0)).unwrap();
    }
    let Err(ScanError::Failed {
        reason: FailedCapture::Rejected,
        report,
    }) = lab.scan(&Options::default())
    else {
        panic!("expected aggregate failure");
    };
    let errors = &report.attempts[0].failures;
    for (path, field) in [
        (b"denied-dir".as_slice(), Field::Entry),
        (b"denied-file".as_slice(), Field::Content),
        (
            b"denied-file".as_slice(),
            Field::Xattr(b"user.first".to_vec()),
        ),
        (
            b"denied-file".as_slice(),
            Field::Xattr(b"user.second".to_vec()),
        ),
    ] {
        assert!(errors.iter().any(|failure| failure.path == raw(path) &&
            matches!(&failure.kind, FailureKind::Platform(PlatformError::Filesystem { field: actual, .. }) if actual == &field)));
    }
    let options = Options {
        exclusions: Exclusions::exact([b"denied-dir".as_slice(), b"denied-file"]).unwrap(),
        ..Options::default()
    };
    let result = lab.scan(&options).unwrap();
    assert!(result.manifest.entries().is_empty());
    assert_eq!(result.report.exclusions.paths().count(), 2);
}

#[test]
fn lists_skipped_sockets_in_canonical_raw_path_order() {
    let lab = Lab::new();
    fs::create_dir(lab.source.join("a")).unwrap();
    let _nested = UnixListener::bind(lab.source.join("a/socket path")).unwrap();
    let _top = UnixListener::bind(lab.source.join(OsStr::from_bytes(b"a-\xff"))).unwrap();
    let capture = lab.scan(&Options::default()).unwrap();
    assert_eq!(capture.manifest.entries().len(), 1);
    let provenance = dirt_core::encoding::encode_provenance(&capture.provenance).unwrap();
    let rows: Vec<_> = provenance
        .lines()
        .filter(|row| row.starts_with("limit socket-skipped "))
        .collect();
    assert_eq!(
        rows,
        [
            "limit socket-skipped a/socket%20path",
            "limit socket-skipped a-%FF"
        ]
    );
    let options = Options {
        exclusions: Exclusions::exact([b"a/socket path".as_slice(), b"a-\xff"]).unwrap(),
        ..Options::default()
    };
    let capture = lab.scan(&options).unwrap();
    assert!(
        !capture
            .provenance
            .limits
            .iter()
            .any(|limit| matches!(limit, DeclaredLimit::SocketSkipped(_)))
    );
}

#[test]
fn captures_fifo_without_opening_it_for_io() {
    let (send, receive) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        let lab = Lab::new();
        let pipe = lab.source.join("pipe");
        assert!(
            Command::new("mkfifo")
                .arg(&pipe)
                .status()
                .unwrap()
                .success()
        );
        let result = lab.scan(&Options::default()).unwrap();
        assert_eq!(result.manifest.entries()[0].kind, EntryKind::Fifo);
        fs::hard_link(&pipe, lab.source.join("alias")).unwrap();
        let Err(ScanError::Failed { report, .. }) = lab.scan(&Options::default()) else {
            panic!("a FIFO's multiply linked inode must be rejected");
        };
        assert_eq!(report.attempts[0].failures.len(), 2);
        assert!(
            report.attempts[0]
                .failures
                .iter()
                .all(|failure| matches!(failure.kind, FailureKind::SpecialFileHardlinks))
        );
        send.send(()).unwrap();
    });
    receive
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("FIFO scan must finish without a writer");
    worker.join().unwrap();
}

#[test]
fn core_name_collision_checks_apply_on_request() {
    let lab = Lab::new();
    fs::write(lab.source.join("A"), b"one").unwrap();
    fs::write(lab.source.join("a"), b"two").unwrap();
    assert_eq!(
        lab.scan(&Options::default())
            .unwrap()
            .manifest
            .entries()
            .len(),
        2
    );
    let options = Options {
        names: NamingRules {
            comparison: NameComparison::AsciiCaseInsensitive,
            require_utf8: false,
        },
        ..Options::default()
    };
    let Err(ScanError::Failed {
        reason: FailedCapture::Rejected,
        report,
    }) = lab.scan(&options)
    else {
        panic!("expected collision")
    };
    assert_eq!(report.attempts[0].failures.len(), 2);
    assert!(
        report.attempts[0]
            .failures
            .iter()
            .all(|failure| matches!(failure.kind, FailureKind::NameCollision))
    );
}

#[test]
fn rejects_staging_inside_source_before_creating_output() {
    let lab = Lab::new();
    let err = scan(
        &LinuxLive,
        &lab.source,
        &lab.source,
        &Options::default(),
        &Samples::default(),
        &Samples::default(),
        &mut FixtureNames,
    )
    .unwrap_err();
    assert!(matches!(
        err,
        ScanError::Failed {
            reason: FailedCapture::Rejected,
            ..
        }
    ));
    assert_eq!(fs::read_dir(&lab.source).unwrap().count(), 0);
}

#[derive(Clone, Copy, Default)]
enum Inject {
    #[default]
    None,
    Mount,
    LowSpace,
    XattrsUnsupported,
    WatchUnavailable,
    Coalesced,
    MissingStream,
    SparseUnsupported,
    BetweenMapAndRead,
}

type Hook<'a> = &'a dyn Fn(usize, &[u8]);

struct Instrumented<'a> {
    acquisitions: Cell<usize>,
    hook: Hook<'a>,
    inject: Inject,
}

impl<'a> Provider for Instrumented<'a> {
    type View = InstrumentedView<'a>;

    fn capabilities(&self) -> Capabilities {
        let mut capabilities = LinuxLive.capabilities();
        if matches!(self.inject, Inject::XattrsUnsupported) {
            capabilities.birth_time = false;
        }
        capabilities
    }

    fn acquire(&self, path: &Path) -> Result<Self::View, PlatformError> {
        let attempt = self.acquisitions.get() + 1;
        self.acquisitions.set(attempt);
        Ok(InstrumentedView {
            root: LinuxLive.acquire(path)?,
            attempt,
            hook: self.hook,
            inject: self.inject,
            space_checks: Cell::new(0),
        })
    }
}

struct InstrumentedView<'a> {
    space_checks: Cell<u32>,
    root: LinuxRoot,
    attempt: usize,
    hook: Hook<'a>,
    inject: Inject,
}

impl<'a> AcquiredView for InstrumentedView<'a> {
    type Node = InstrumentedNode<'a>;

    fn root(&self) -> Result<Self::Node, PlatformError> {
        Ok(InstrumentedNode {
            node: self.root.root()?,
            name: Vec::new(),
            attempt: self.attempt,
            hook: self.hook,
            inject: self.inject,
        })
    }

    fn check_staging(&self, path: &Path) -> Result<(), PlatformError> {
        self.root.check_staging(path)
    }

    fn watch(&self, node: &Self::Node, stamp: &Stamp) -> Result<(), PlatformError> {
        if matches!(self.inject, Inject::WatchUnavailable) {
            Ok(())
        } else {
            self.root.watch(&node.node, stamp)
        }
    }

    fn changes(
        &self,
    ) -> Result<std::collections::BTreeSet<dirt_capture::RelativePath>, PlatformError> {
        if matches!(self.inject, Inject::WatchUnavailable) {
            Ok(std::collections::BTreeSet::new())
        } else {
            self.root.changes()
        }
    }

    fn notification_limit(&self) -> Option<NotificationLimit> {
        if matches!(self.inject, Inject::WatchUnavailable) {
            Some(NotificationLimit::NoSpace)
        } else {
            self.root.notification_limit()
        }
    }

    fn available(&self, stage: &dirt_platform::source::Stage) -> io::Result<u64> {
        if matches!(self.inject, Inject::LowSpace) {
            let checks = self.space_checks.get();
            self.space_checks.set(checks + 1);
            Ok(if checks == 0 { 128 * 1024 } else { 64 * 1024 })
        } else {
            stage.available()
        }
    }

    fn trusted_xattrs_visible(&self) -> bool {
        self.root.trusted_visible()
    }
}

struct InstrumentedNode<'a> {
    node: Node,
    name: Vec<u8>,
    attempt: usize,
    hook: Hook<'a>,
    inject: Inject,
}

impl SourceEntry for InstrumentedNode<'_> {
    fn stamp(&self) -> Result<Stamp, PlatformError> {
        let mut stat = self.node.stamp()?;
        if self.name == b"injected" && matches!(self.inject, Inject::Mount) {
            stat.mount = stat.mount.wrapping_add(1);
        }
        if self.name == b"a" && matches!(self.inject, Inject::Coalesced) {
            let fixed = Timestamp {
                seconds: 0,
                nanoseconds: 0,
            };
            stat.mtime = fixed;
            stat.ctime = fixed;
        }
        Ok(stat)
    }

    fn names(&self) -> Result<Vec<Vec<u8>>, PlatformError> {
        self.node.names()
    }

    fn child(&self, name: &[u8]) -> Result<Self, PlatformError> {
        Ok(Self {
            node: self.node.child(name)?,
            name: name.to_vec(),
            attempt: self.attempt,
            hook: self.hook,
            inject: self.inject,
        })
    }

    fn target(&self) -> Result<Vec<u8>, PlatformError> {
        self.node.target()
    }

    fn xattrs(&self, trusted: bool) -> Result<XattrRead, Vec<PlatformError>> {
        if self.name == b"injected" && matches!(self.inject, Inject::XattrsUnsupported) {
            return Ok(XattrRead {
                limits: vec![Limit::XattrsUnsupported {
                    path: PathBuf::from("injected"),
                }],
                ..XattrRead::default()
            });
        }
        self.node.xattrs(trusted)
    }

    fn birth_time(&self) -> Option<Timestamp> {
        self.node.birth_time()
    }

    fn stream(
        &self,
        before: &Stamp,
        consume: &mut dyn FnMut(&mut dyn Read) -> io::Result<()>,
    ) -> Result<(), PlatformError> {
        self.stream_with_data_ranges(before, consume).map(|_| ())
    }

    fn stream_with_data_ranges(
        &self,
        before: &Stamp,
        consume: &mut dyn FnMut(&mut dyn Read) -> io::Result<()>,
    ) -> Result<Option<Vec<std::ops::Range<u64>>>, PlatformError> {
        if matches!(self.inject, Inject::MissingStream) {
            return Ok(None);
        }
        if matches!(self.inject, Inject::BetweenMapAndRead) {
            return self.node.stream_with_data_ranges(before, &mut |reader| {
                (self.hook)(self.attempt, &self.name);
                consume(reader)
            });
        }
        let map = if self.name == b"a" && matches!(self.inject, Inject::Coalesced) {
            self.node
                .stream_with_data_ranges(&self.node.stamp()?, consume)?
        } else {
            self.node.stream_with_data_ranges(before, consume)?
        };
        (self.hook)(self.attempt, &self.name);
        Ok(if matches!(self.inject, Inject::SparseUnsupported) {
            None
        } else {
            map
        })
    }
}

fn inject(mode: Inject, hook: Hook<'_>) -> Instrumented<'_> {
    Instrumented {
        acquisitions: Cell::new(0),
        hook,
        inject: mode,
    }
}

#[test]
fn refuses_different_mount_id_even_on_same_device() {
    let lab = Lab::new();
    fs::create_dir(lab.source.join("injected")).unwrap();
    fs::write(lab.source.join("injected/child"), b"fixture").unwrap();
    let never_read = |_, _: &[u8]| panic!("mounted child was opened");
    let provider = inject(Inject::Mount, &never_read);
    let Err(ScanError::Failed {
        reason: FailedCapture::Rejected,
        report,
    }) = lab.with(&provider, &Options::default(), &Samples::default())
    else {
        panic!("expected mount refusal")
    };
    assert!(matches!(report.attempts[0].failures.as_slice(), [failure]
        if failure.path == raw(b"injected") && matches!(failure.kind, FailureKind::Mount { root, entry } if root != entry)));
    let options = Options {
        exclusions: Exclusions::exact([b"injected"]).unwrap(),
        ..Options::default()
    };
    assert!(
        lab.with(&provider, &options, &Samples::default())
            .unwrap()
            .manifest
            .entries()
            .is_empty()
    );
}

#[test]
fn duplicate_payloads_fit_when_the_logical_estimate_does_not() {
    let lab = Lab::new();
    for name in ["a", "b", "c"] {
        fs::write(lab.source.join(name), vec![1; 64 * 1024]).unwrap();
    }
    let provider = inject(Inject::LowSpace, &|_, _| {});
    let capture = lab
        .with(&provider, &Options::default(), &Samples::default())
        .unwrap();
    assert_eq!(
        capture.report.attempts[0].estimated_staging_bytes,
        Some(192 * 1024)
    );
    let [first, second, third] = capture.manifest.entries() else {
        panic!("expected three files")
    };
    assert_eq!(first.kind, second.kind);
    assert_eq!(first.kind, third.kind);
    let EntryKind::RegularFile { digest, .. } = &first.kind else {
        panic!("expected file")
    };
    let blob = capture.spool.blob_path(digest).unwrap();
    assert_eq!(fs::read_dir(blob.parent().unwrap()).unwrap().count(), 1);
}

#[test]
fn new_payload_that_will_not_fit_reports_space_and_removes_partial_spool() {
    let lab = Lab::new();
    fs::write(lab.source.join("a"), vec![1; 64 * 1024]).unwrap();
    fs::write(lab.source.join("b"), vec![2; 64 * 1024]).unwrap();
    let provider = inject(Inject::LowSpace, &|_, _| {});
    let Err(ScanError::Failed {
        reason:
            FailedCapture::InsufficientStagingSpace {
                path,
                estimated,
                required,
                available,
            },
        report,
    }) = lab.with(&provider, &Options::default(), &Samples::default())
    else {
        panic!("expected staging space error")
    };
    assert_eq!(path, raw(b"b"));
    assert_eq!(estimated, 128 * 1024);
    assert_eq!(required, 128 * 1024);
    assert_eq!(available, 64 * 1024);
    assert_eq!(report.attempts[0].estimated_staging_bytes, Some(estimated));
    assert_eq!(fs::read_dir(&lab.root).unwrap().count(), 1);
}

#[test]
fn exhausted_notification_resources_are_a_declared_limit() {
    let lab = Lab::new();
    fs::write(lab.source.join("file"), b"fixture").unwrap();
    let provider = inject(Inject::WatchUnavailable, &|_, _| {});
    let capture = lab
        .with(&provider, &Options::default(), &Samples::default())
        .unwrap();
    let reason = NotificationLimit::NoSpace;
    assert_eq!(capture.report.attempts[0].notification_limit, Some(reason));
    assert!(
        capture
            .report
            .limits
            .contains(&DeclaredLimit::ChangeNotificationUnavailable(
                dirt_core::provenance::NotificationLimit::NoSpace
            ))
    );
}

#[test]
fn unsupported_fields_and_observations_are_declared() {
    let lab = Lab::new();
    fs::write(lab.source.join("injected"), b"fixture").unwrap();
    let provider = inject(Inject::XattrsUnsupported, &|_, _| {});
    let capture = lab
        .with(&provider, &Options::default(), &Samples::default())
        .unwrap();
    assert_eq!(
        capture.observations.birth_times,
        ObservationTable::Unsupported
    );
    assert!(
        capture
            .report
            .limits
            .contains(&DeclaredLimit::BirthTimesUnavailable)
    );
    assert_eq!(capture.manifest.entries()[0].metadata.xattrs, None);
    assert!(
        capture
            .report
            .limits
            .contains(&DeclaredLimit::XattrsUnsupported(
                capture.manifest.entries()[0].path.clone()
            ))
    );
}

fn mutations(edit: impl Fn(&Path), expected: &[&[u8]], mode: Inject) {
    let lab = Lab::new();
    fs::write(lab.source.join("a"), b"first").unwrap();
    fs::write(lab.source.join("b"), b"first").unwrap();
    let hook = |_, name: &[u8]| {
        if name == b"b" {
            edit(&lab.source);
        }
    };
    let provider = inject(mode, &hook);
    let options = Options {
        retries: 0,
        ..Options::default()
    };
    let Err(ScanError::Failed {
        reason: FailedCapture::Mutated { paths },
        report,
    }) = lab.with(&provider, &options, &Samples::default())
    else {
        panic!("expected mutation")
    };
    for path in expected {
        assert!(paths.contains(&raw(path)), "missing path in {paths:?}");
        assert!(report.attempts[0].changed.contains(&raw(path)));
    }
    assert_eq!(fs::read_dir(&lab.root).unwrap().count(), 1);
}

#[test]
fn detects_same_size_and_restored_mtime_on_a_file_already_read() {
    mutations(
        |root| {
            let path = root.join("a");
            // Ext4 on some kernels coalesces ctime within a clock tick.
            // Advance to a new filesystem tick using a sibling probe outside the view.
            let probe = root.parent().unwrap().join("clock-probe");
            let old = fs::metadata(&path).unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            loop {
                fs::write(&probe, b"tick").unwrap();
                let now = fs::metadata(&probe).unwrap();
                if (now.ctime(), now.ctime_nsec()) > (old.ctime(), old.ctime_nsec()) {
                    break;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "filesystem clock did not advance"
                );
            }
            fs::remove_file(probe).unwrap();
            fs::write(&path, b"other").unwrap();
            dirt_platform::set_mtime(
                &path,
                Timestamp {
                    seconds: old.mtime(),
                    nanoseconds: u32::try_from(old.mtime_nsec()).unwrap(),
                },
            )
            .unwrap();
            let changed = fs::metadata(path).unwrap();
            assert_eq!(
                (old.len(), old.mtime(), old.mtime_nsec()),
                (changed.len(), changed.mtime(), changed.mtime_nsec())
            );
            assert_ne!(
                (old.ctime(), old.ctime_nsec()),
                (changed.ctime(), changed.ctime_nsec())
            );
        },
        &[b"a"],
        Inject::WatchUnavailable,
    );
}

#[test]
fn notifications_catch_writes_when_timestamps_coalesce() {
    mutations(
        |root| fs::write(root.join("a"), b"other").unwrap(),
        &[b"a"],
        Inject::Coalesced,
    );
}

#[test]
fn a_provider_must_supply_the_payload_stream() {
    let lab = Lab::new();
    fs::write(lab.source.join("file"), b"payload").unwrap();
    let provider = inject(Inject::MissingStream, &|_, _| {});
    let Err(ScanError::Failed {
        reason: FailedCapture::Rejected,
        report,
    }) = lab.with(&provider, &Options::default(), &Samples::default())
    else {
        panic!("expected missing stream to fail capture")
    };
    assert!(matches!(report.attempts[0].failures.as_slice(), [failure]
        if failure.path == raw(b"file") && matches!(failure.kind, FailureKind::ProviderContract(_))));
}

#[test]
fn detects_create_delete_and_rename() {
    mutations(
        |root| fs::write(root.join("new"), b"fixture").unwrap(),
        &[b"new"],
        Inject::None,
    );
    mutations(
        |root| fs::remove_file(root.join("a")).unwrap(),
        &[b"a"],
        Inject::None,
    );
    mutations(
        |root| fs::rename(root.join("a"), root.join("renamed")).unwrap(),
        &[b"a", b"renamed"],
        Inject::None,
    );
}

#[test]
fn detects_xattr_change_on_a_file_already_read() {
    mutations(
        |root| dirt_platform::set_xattr(&root.join("a"), b"user.fixture", b"new").unwrap(),
        &[b"a"],
        Inject::None,
    );
}

#[test]
fn retries_multi_file_generation_with_the_original_capture_start() {
    let lab = Lab::new();
    for name in ["a", "b"] {
        fs::write(lab.source.join(name), b"one").unwrap();
    }
    let hook = |attempt, name: &[u8]| {
        if attempt == 1 && name == b"a" {
            for entry in ["a", "b"] {
                fs::write(lab.source.join(entry), b"two").unwrap();
            }
        }
    };
    let provider = inject(Inject::None, &hook);
    let samples = Samples::default();
    let capture = lab.with(&provider, &Options::default(), &samples).unwrap();
    assert_eq!(provider.acquisitions.get(), 2);
    assert_eq!(samples.calls.get(), 1);
    assert_eq!(capture.report.attempts.len(), 2);
    for path in [b"a", b"b"] {
        assert!(capture.report.attempts[0].changed.contains(&raw(path)));
    }
    assert!(capture.report.attempts[1].changed.is_empty());
    assert_eq!(capture.start.captured(), capture.report.started);
    assert_eq!(capture.report.attempts[0].started.nanoseconds, 0);
    assert_eq!(capture.report.attempts[1].started.nanoseconds, 2);
    assert_eq!(capture.provenance.attempts.get(), 2);
    assert_eq!(
        capture.provenance.started,
        capture.report.attempts[1].started
    );
    assert_eq!(
        capture.provenance.finished,
        capture.report.attempts[1].finished
    );
    assert_eq!(capture.report.finished.nanoseconds, 3);
    let record = capture
        .record(DatasetId::from_random_bytes([2; 16]), vec![])
        .unwrap();
    assert_eq!(record.id(), capture.report.id);
    for entry in capture.manifest.entries() {
        let EntryKind::RegularFile { digest, .. } = &entry.kind else {
            panic!("expected file")
        };
        assert_eq!(
            fs::read(capture.spool.blob_path(digest).unwrap()).unwrap(),
            b"two"
        );
    }
    assert_eq!(fs::read_dir(&lab.root).unwrap().count(), 2);
}

#[test]
fn exhaustion_preserves_one_id_and_reports_all_attempt_paths() {
    let lab = Lab::new();
    fs::write(lab.source.join("a"), b"start").unwrap();
    let hook = |attempt, _: &[u8]| {
        fs::write(lab.source.join(format!("new-{attempt}")), b"fixture").unwrap();
    };
    // Run the hook only for the original file. The other files remain stable.
    let hook_only_a = |attempt, name: &[u8]| {
        if name == b"a" {
            hook(attempt, name);
        }
    };
    let provider = inject(Inject::None, &hook_only_a);
    let samples = Samples::default();
    let options = Options {
        retries: 1,
        ..Options::default()
    };
    let Err(ScanError::Failed {
        reason: FailedCapture::Mutated { paths },
        report,
    }) = lab.with(&provider, &options, &samples)
    else {
        panic!("expected exhaustion")
    };
    assert_eq!(samples.calls.get(), 1);
    assert_eq!(report.attempts.len(), 2);
    assert!(paths.contains(&raw(b"new-1")));
    assert!(paths.contains(&raw(b"new-2")));
    assert_eq!(fs::read_dir(&lab.root).unwrap().count(), 1);
}

fn peak_kib() -> u64 {
    fs::read_to_string("/proc/self/status")
        .unwrap()
        .lines()
        .find_map(|line| line.strip_prefix("VmHWM:"))
        .unwrap()
        .split_ascii_whitespace()
        .next()
        .unwrap()
        .parse()
        .unwrap()
}

#[test]
fn large_sparse_spool_remains_bounded() {
    const SIZE: u64 = 96 * 1024 * 1024;
    if env::var_os("DIRT_CAPTURE_MEMORY_CHILD").is_none() {
        let child = Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                "large_sparse_spool_remains_bounded",
                "--nocapture",
            ])
            .env("DIRT_CAPTURE_MEMORY_CHILD", "1")
            .output()
            .unwrap();
        assert!(
            child.status.success(),
            "{}",
            String::from_utf8_lossy(&child.stdout)
        );
        println!("{}", String::from_utf8_lossy(&child.stdout));
        return;
    }
    let lab = Lab::new();
    File::create_new(lab.source.join("sparse"))
        .unwrap()
        .set_len(SIZE)
        .unwrap();
    let baseline = peak_kib();
    let capture = lab.scan(&Options::default()).unwrap();
    let peak = peak_kib();
    assert!(
        peak.saturating_sub(baseline) < 16 * 1024,
        "baseline={baseline} KiB, peak={peak} KiB"
    );
    println!("96 MiB logical input, VmHWM before={baseline} KiB, after={peak} KiB");
    let EntryKind::RegularFile { size, digest } = &capture.manifest.entries()[0].kind else {
        panic!("expected sparse file")
    };
    assert_eq!(*size, SIZE);
    let blob = fs::metadata(capture.spool.blob_path(digest).unwrap()).unwrap();
    assert_eq!(blob.len(), SIZE);
    assert!(blob.blocks() * 512 < SIZE / 2);
}

#[test]
fn acquires_a_readable_file_held_open_with_an_advisory_lock() {
    let lab = Lab::new();
    let path = lab.source.join("locked");
    fs::write(&path, b"fixture").unwrap();
    let held_open = File::open(&path).unwrap();
    held_open.lock().unwrap();
    let capture = lab.scan(&Options::default()).unwrap();
    assert!(
        matches!(&capture.manifest.entries()[0].kind, EntryKind::RegularFile { size: 7, digest }
        if fs::read(capture.spool.blob_path(digest).unwrap()).unwrap() == b"fixture")
    );
    held_open.unlock().unwrap();
}

#[test]
#[ignore = "requires unprivileged user and mount namespaces and util-linux"]
fn real_same_device_bind_mount_is_refused() {
    const CHILD: &str = "DIRT_CAPTURE_BIND_FIXTURE";
    if let Some(path) = env::var_os(CHILD) {
        let root = PathBuf::from(path);
        let source = root.join("source");
        assert_eq!(
            fs::metadata(&source).unwrap().dev(),
            fs::metadata(source.join("mounted")).unwrap().dev()
        );
        let result = scan(
            &LinuxLive,
            &source,
            &root,
            &Options::default(),
            &Samples::default(),
            &Samples::default(),
            &mut FixtureNames,
        );
        let Err(ScanError::Failed {
            reason: FailedCapture::Rejected,
            report,
        }) = result
        else {
            panic!("expected a mount refusal")
        };
        assert!(matches!(report.attempts[0].failures.as_slice(), [failure]
            if failure.path == raw(b"mounted") && matches!(failure.kind, FailureKind::Mount { root, entry } if root != entry)));
        return;
    }
    let lab = Lab::new();
    fs::create_dir(lab.source.join("mounted")).unwrap();
    fs::create_dir(lab.root.join("other")).unwrap();
    fs::write(lab.root.join("other/child"), b"fixture").unwrap();
    let result = Command::new("unshare")
        .args(["--user", "--map-root-user", "--mount", "--propagation", "private", "--", "sh", "-eu", "-c"])
        .arg("mount --bind \"$1/other\" \"$1/source/mounted\"\nexec \"$2\" --ignored --exact real_same_device_bind_mount_is_refused")
        .arg("dirt-capture-mount-test")
        .arg(&lab.root)
        .arg(env::current_exe().unwrap())
        .env(CHILD, &lab.root)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
}

#[test]
fn pinned_symlink_reads_the_original_target_and_its_own_xattrs() {
    let lab = Lab::new();
    let target = lab.source.join("target");
    fs::write(&target, b"payload").unwrap();
    dirt_platform::set_xattr(&target, b"user.fixture", b"target-only").unwrap();
    let path = lab.source.join("link");
    symlink("target", &path).unwrap();
    let acquired = LinuxRoot::open(&lab.source).unwrap();
    let root = acquired.root().unwrap();
    let node = root.child(b"link").unwrap();
    fs::remove_file(&path).unwrap();
    symlink("other", &path).unwrap();
    assert_eq!(node.target().unwrap(), b"target");
    assert!(node.xattrs(false).unwrap().attributes.is_empty());
    assert_eq!(root.child(b"link").unwrap().target().unwrap(), b"other");
}

fn require_or_skip(requirement: &str, reason: &str) {
    let required = std::env::var("DIRT_TEST_REQUIRE").unwrap_or_default();
    assert!(
        !required.split(',').any(|item| item == requirement),
        "required {requirement}: {reason}"
    );
    eprintln!("skipped {reason}");
}

#[test]
fn missing_required_xattr_verification_reports_partial_state() {
    use dirt_backend::verify_tree::{Field as VerifiedField, Verification, verify_fields};

    let lab = Lab::new();
    fs::write(lab.source.join("file"), []).unwrap();
    let manifest = decode_manifest("dirt-manifest 1\nfile f 0 sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855 xattrs\n").unwrap();
    let report = verify_fields(&lab.source, &manifest, None).unwrap();
    assert_eq!(report.verification(), Verification::Partial);
    assert!(!report.can_install());
    let [root, file] = report.unverified.as_slice() else {
        panic!("{report:?}");
    };
    assert_eq!(root.field, VerifiedField::RootMetadata);
    assert!(root.path.is_root());
    assert_eq!(file.field, VerifiedField::Xattrs);
    assert_eq!(file.path, manifest.entries()[0].path);
}

fn sparse_file(path: &Path, size: u64, offsets: &[u64]) {
    use std::os::unix::fs::FileExt as _;
    let file = File::create(path).unwrap();
    file.set_len(size).unwrap();
    for offset in offsets {
        file.write_all_at(&[42; 4096], *offset).unwrap();
    }
    file.sync_all().unwrap();
}

#[test]
fn captures_canonical_sparse_maps_and_keeps_dense_files_unchanged() {
    type SparseCase = (&'static str, u64, &'static [u64], Option<&'static [u8]>);
    let lab = Lab::new();
    let cases: &[SparseCase] = &[
        ("all-hole", 16384, &[], Some(b"")),
        ("leading", 8192, &[4096], Some(b"4096+4096")),
        ("trailing", 8192, &[0], Some(b"0+4096")),
        (
            "multiple",
            24576,
            &[4096, 8192, 16384],
            Some(b"4096+8192,16384+4096"),
        ),
        ("dense", 8192, &[0, 4096], None),
        ("empty", 0, &[], None),
    ];
    for (name, size, offsets, _) in cases {
        sparse_file(&lab.source.join(name), *size, offsets);
    }
    fs::hard_link(lab.source.join("multiple"), lab.source.join("alias")).unwrap();
    let captured = lab.scan(&Options::default()).unwrap();
    let entry = |name: &str| {
        captured
            .manifest
            .entries()
            .iter()
            .find(|entry| entry.path.components()[0] == name.as_bytes())
            .unwrap()
    };
    let key = dirt_core::attribute::AttributeKey::new(dirt_core::attribute::LINUX_DATA).unwrap();
    for (name, _, _, expected) in cases {
        let value = entry(name).metadata.extended.get(&key);
        assert_eq!(
            value.map(|attr| &attr.value),
            expected
                .map(|v| dirt_core::attribute::Value::Inline(v.to_vec()))
                .as_ref(),
            "{name}"
        );
    }
    assert_eq!(entry("alias").metadata, entry("multiple").metadata);
    assert!(
        !captured
            .provenance
            .limits
            .contains(&DeclaredLimit::SparseExtentLayout)
    );
}

#[test]
fn rejects_mutation_between_sparse_map_and_payload_read() {
    use std::os::unix::fs::FileExt as _;
    let lab = Lab::new();
    let path = lab.source.join("sparse");
    sparse_file(&path, 16384, &[0]);
    let mutate = |_, name: &[u8]| {
        assert_eq!(name, b"sparse");
        let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.write_all_at(&[0; 4096], 8192).unwrap();
        file.sync_all().unwrap();
    };
    let result = lab.with(
        &inject(Inject::BetweenMapAndRead, &mutate),
        &Options::default(),
        &Samples::default(),
    );
    assert!(matches!(
        result,
        Err(ScanError::Failed { reason: FailedCapture::Mutated { paths }, .. })
            if paths.contains(&vec![b"sparse".to_vec()])
    ));
}

#[test]
fn unsupported_extent_query_reports_coverage_without_guessing() {
    let lab = Lab::new();
    sparse_file(&lab.source.join("sparse"), 16384, &[8192]);
    let result = lab
        .with(
            &inject(Inject::SparseUnsupported, &|_, _| {}),
            &Options::default(),
            &Samples::default(),
        )
        .unwrap();
    assert!(result.manifest.entries()[0].metadata.extended.is_empty());
    assert!(
        result
            .provenance
            .limits
            .contains(&DeclaredLimit::SparseExtentLayout)
    );
}
