use std::{
    collections::{BTreeMap, BTreeSet},
    fmt, io,
    num::NonZeroU16,
    ops::Range,
    path::Path,
};

use dirt_core::{
    attribute::{Attribute, AttributeKey, Class, Value},
    digest::ContentDigest,
    graph::{CaptureRecord, CatalogError},
    hash::HashAlgorithm,
    identity::{CaptureId, DatasetId},
    manifest::{
        Entry, EntryKind, EntryMetadata, EntryPath, HardlinkGroup, Manifest, ManifestBuilder,
        ManifestError, PathError, Timestamp, UnsupportedKind,
    },
    naming::{NameProblem, NamingRules, check_names},
    observations::{ObservationTable, Observations},
    part::{Part, PartError},
    provenance::{self, Provenance},
    state::full_state_digest,
};
use dirt_platform::{
    CaptureStart, Clock, Limit, NameResolver, PlatformError, RandomSource, owner_names,
    source::{Kind, NotificationLimit, Stage, Stamp},
};

use crate::{
    AcquiredView, Capabilities, PayloadSpool, Provider, RelativePath, SourceEntry,
    spool::{PayloadIo, SpoolWriter, hash_and_spool},
};

mod walk;
use walk::Walk;

#[derive(Clone, Debug, Default)]
pub struct Exclusions(BTreeSet<EntryPath>);

impl Exclusions {
    /// Declare literal slash-separated paths. A matching directory prunes its
    /// entire subtree. Wildcard characters are literal bytes.
    ///
    /// # Errors
    /// Rejects empty, absolute or malformed paths before acquisition.
    pub fn exact(paths: impl IntoIterator<Item = impl AsRef<[u8]>>) -> Result<Self, PathError> {
        paths
            .into_iter()
            .map(|path| {
                EntryPath::new(
                    path.as_ref()
                        .split(|&byte| byte == b'/')
                        .map(<[u8]>::to_vec)
                        .collect(),
                )
            })
            .collect::<Result<_, _>>()
            .map(Self)
    }

    fn prunes(&self, path: &[Vec<u8>]) -> bool {
        self.0
            .iter()
            .any(|excluded| path.starts_with(excluded.components()))
    }

    fn contains(&self, path: &[Vec<u8>]) -> bool {
        self.0.iter().any(|excluded| excluded.components() == path)
    }
}

#[derive(Clone, Debug)]
pub struct Options {
    pub exclusions: Exclusions,
    /// Extra whole-view acquisitions allowed after the initial attempt.
    pub retries: u8,
    pub names: NamingRules,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            exclusions: Exclusions::default(),
            retries: 2,
            names: NamingRules::default(),
        }
    }
}

#[derive(Debug)]
pub struct Failure {
    pub path: RelativePath,
    pub kind: FailureKind,
}

#[derive(Debug)]
pub enum FailureKind {
    Platform(PlatformError),
    Stage(io::Error),
    Mount { root: u64, entry: u64 },
    Special(UnsupportedKind),
    SpecialFileHardlinks,
    InvalidName(PathError),
    InvalidManifest(ManifestError),
    NameCollision,
    NameEncoding,
    UnsupportedNameCheck,
    ProviderContract(&'static str),
}

pub use dirt_core::provenance::DeclaredLimit;

#[derive(Debug)]
pub struct Attempt {
    pub started: Timestamp,
    pub finished: Timestamp,
    pub changed: BTreeSet<RelativePath>,
    pub failures: Vec<Failure>,
    pub estimated_staging_bytes: Option<u128>,
    pub notification_limit: Option<NotificationLimit>,
}

#[derive(Debug)]
pub struct CaptureReport {
    pub provider: Capabilities,
    pub id: CaptureId,
    pub started: Timestamp,
    pub finished: Timestamp,
    pub attempts: Vec<Attempt>,
    pub exclusions: Exclusions,
    pub limits: BTreeSet<DeclaredLimit>,
}

impl Exclusions {
    pub fn paths(&self) -> impl Iterator<Item = &EntryPath> {
        self.0.iter()
    }
}

impl CaptureReport {
    fn provenance(
        &self,
        limits: &BTreeSet<DeclaredLimit>,
        attempts: NonZeroU16,
        (started, finished): (Timestamp, Timestamp),
    ) -> Provenance {
        Provenance {
            provider: self.provider.provider,
            consistency: match self.provider.consistency {
                crate::Consistency::LiveMutationDetected => {
                    provenance::Consistency::LiveMutationDetected
                }
                crate::Consistency::FilesystemSnapshot => {
                    provenance::Consistency::FilesystemSnapshot
                }
            },
            attempts,
            started,
            finished,
            exclusions: self.exclusions.0.clone(),
            limits: limits.clone(),
        }
    }
}

#[derive(Debug)]
pub enum ScanError {
    Start(PlatformError),
    Failed {
        reason: FailedCapture,
        report: Box<CaptureReport>,
    },
}

#[derive(Debug)]
pub enum FailedCapture {
    Rejected,
    Mutated {
        paths: BTreeSet<RelativePath>,
    },
    InsufficientStagingSpace {
        path: RelativePath,
        estimated: u128,
        required: u64,
        available: u64,
    },
}

impl fmt::Display for ScanError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Start(error) => write!(out, "capture start: {error}"),
            Self::Failed { reason, report } => {
                match reason {
                    FailedCapture::Rejected => write!(out, "capture failed")?,
                    FailedCapture::Mutated { paths } => {
                        write!(out, "source changed")?;
                        for path in paths {
                            write!(out, " {}", display_path(path))?;
                        }
                    }
                    FailedCapture::InsufficientStagingSpace {
                        path,
                        estimated,
                        required,
                        available,
                    } => {
                        write!(
                            out,
                            "staging {} needs {required} bytes ({available} available, {estimated} estimated for the tree)",
                            display_path(path)
                        )?;
                    }
                }
                if let Some(attempt) = report.attempts.last() {
                    for failure in &attempt.failures {
                        write!(out, "\n{}: {:?}", display_path(&failure.path), failure.kind)?;
                    }
                }
                Ok(())
            }
        }
    }
}

fn display_path(path: &[Vec<u8>]) -> String {
    if path.is_empty() {
        return ".".to_owned();
    }
    path.join(&b'/').escape_ascii().to_string()
}

impl std::error::Error for ScanError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Start(error) => Some(error),
            Self::Failed { .. } => None,
        }
    }
}

#[derive(Debug)]
pub struct Scanned {
    pub start: CaptureStart,
    pub manifest: Manifest,
    pub observations: Observations,
    pub provenance: Provenance,
    pub spool: PayloadSpool,
    pub report: CaptureReport,
}

#[derive(Debug)]
pub enum RecordError {
    Catalog(CatalogError),
    Encode(dirt_core::encoding::EncodeError),
    Part(PartError),
}

impl fmt::Display for RecordError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Catalog(error) => error.fmt(out),
            Self::Encode(error) => error.fmt(out),
            Self::Part(error) => error.fmt(out),
        }
    }
}

impl std::error::Error for RecordError {}

impl Scanned {
    /// Builds the record from the capture start and the accepted objects.
    /// # Errors
    /// Fails on invalid parent IDs or an unencodable object.
    pub fn record(
        &self,
        dataset: DatasetId,
        parents: Vec<CaptureId>,
    ) -> Result<CaptureRecord, RecordError> {
        self.metadata(dataset, parents).map(|(record, _, _)| record)
    }

    /// Builds the record and its exact metadata parts for backend publication.
    ///
    /// # Errors
    /// Fails on invalid parent IDs or unencodable metadata.
    pub fn metadata(
        &self,
        dataset: DatasetId,
        parents: Vec<CaptureId>,
    ) -> Result<(CaptureRecord, Part, Part), RecordError> {
        let algo = HashAlgorithm::Sha256;
        let filesystem = Part::filesystem(&self.manifest, Some(&self.observations))
            .map_err(RecordError::Part)?;
        let capture = Part::capture(&self.provenance).map_err(RecordError::Part)?;
        let state = full_state_digest(&self.manifest, algo).map_err(RecordError::Encode)?;
        let record = self
            .start
            .into_record(dataset, parents, state, filesystem.digest(algo))
            .map_err(RecordError::Catalog)?
            .with_capture(capture.digest(algo));
        Ok((record, filesystem, capture))
    }
}

/// Samples the capture start, acquires and validates one view, then retries
/// a detected mutation with new handles and a fresh spool under the same ID.
///
/// # Errors
/// Returns the per-attempt report on acquisition or staging failure.
pub fn scan(
    provider: &impl Provider,
    source: &Path,
    staging: &Path,
    options: &Options,
    clock: &dyn Clock,
    random: &dyn RandomSource,
    resolver: &mut dyn NameResolver,
) -> Result<Scanned, ScanError> {
    let start = CaptureStart::new(clock, random).map_err(ScanError::Start)?;
    scan_impl(
        provider,
        source,
        staging,
        options,
        (clock, start, start.captured()),
        resolver,
    )
}

/// Acquires a view using an already recorded capture ID and time.
///
/// # Errors
/// Returns the per-attempt report on acquisition or staging failure.
pub fn scan_started(
    provider: &impl Provider,
    source: &Path,
    staging: &Path,
    options: &Options,
    clock: &dyn Clock,
    start: CaptureStart,
    resolver: &mut dyn NameResolver,
) -> Result<Scanned, ScanError> {
    scan_impl(
        provider,
        source,
        staging,
        options,
        (clock, start, clock.now()),
        resolver,
    )
}

fn scan_impl(
    provider: &impl Provider,
    source: &Path,
    staging: &Path,
    options: &Options,
    timing: (&dyn Clock, CaptureStart, Timestamp),
    resolver: &mut dyn NameResolver,
) -> Result<Scanned, ScanError> {
    let (clock, start, first_attempt) = timing;
    let mut report = CaptureReport {
        provider: provider.capabilities(),
        id: start.id(),
        started: first_attempt,
        finished: first_attempt,
        attempts: Vec::new(),
        exclusions: options.exclusions.clone(),
        limits: BTreeSet::from([DeclaredLimit::UnsavedApplicationState]),
    };
    if report.provider.consistency == crate::Consistency::LiveMutationDetected {
        report.limits.insert(DeclaredLimit::LiveDetectionGaps);
    }
    let baseline_limits = report.limits.clone();
    let mut all_changed = BTreeSet::new();
    let mut retries_left = options.retries;
    loop {
        let mut attempt = Attempt {
            started: if report.attempts.is_empty() {
                first_attempt
            } else {
                clock.now()
            },
            finished: first_attempt,
            changed: BTreeSet::new(),
            failures: Vec::new(),
            estimated_staging_bytes: None,
            notification_limit: None,
        };
        let mut attempt_limits = baseline_limits.clone();
        let result = scan_attempt(
            provider,
            source,
            staging,
            options,
            &mut attempt,
            &mut attempt_limits,
        );
        attempt.finished = clock.now();
        report.finished = attempt.finished;
        all_changed.extend(attempt.changed.iter().cloned());
        let changed = !attempt.changed.is_empty();
        let successful_times = (attempt.started, attempt.finished);
        report.attempts.push(attempt);
        report.limits.extend(attempt_limits.iter().cloned());
        match result {
            _ if changed && retries_left > 0 => retries_left -= 1,
            _ if changed => {
                return Err(ScanError::Failed {
                    reason: FailedCapture::Mutated { paths: all_changed },
                    report: Box::new(report),
                });
            }
            Err(reason) => {
                return Err(ScanError::Failed {
                    reason,
                    report: Box::new(report),
                });
            }
            Ok((spool, manifest, births, birth_supported)) => {
                let owners = manifest
                    .all_entries()
                    .filter_map(|entry| entry.metadata.owner);
                let (users, groups) = owner_names(resolver, owners);
                if !resolver.supported() {
                    attempt_limits.insert(DeclaredLimit::OwnerNamesUnavailable);
                }
                let birth_times = if birth_supported || !births.is_empty() {
                    ObservationTable::Supported(births)
                } else {
                    attempt_limits.insert(DeclaredLimit::BirthTimesUnavailable);
                    ObservationTable::Unsupported
                };
                let observations = Observations {
                    users,
                    groups,
                    birth_times,
                };
                report.limits.extend(attempt_limits.iter().cloned());
                let attempts =
                    NonZeroU16::MIN.saturating_add(u16::from(options.retries - retries_left));
                let provenance = report.provenance(&attempt_limits, attempts, successful_times);
                return Ok(Scanned {
                    start,
                    manifest,
                    observations,
                    provenance,
                    spool,
                    report,
                });
            }
        }
    }
}

type Births = BTreeMap<EntryPath, Timestamp>;
type Accepted = (PayloadSpool, Manifest, Births, bool);

fn scan_attempt(
    provider: &impl Provider,
    source: &Path,
    staging: &Path,
    options: &Options,
    attempt: &mut Attempt,
    limits: &mut BTreeSet<DeclaredLimit>,
) -> Result<Accepted, FailedCapture> {
    let root = RelativePath::new();
    let view = attempt
        .platform(&root, provider.acquire(source))
        .ok_or(FailedCapture::Rejected)?;
    let staged_parent = staging
        .canonicalize()
        .map_err(|error| attempt.stage(&root, error))?;
    attempt
        .platform(&root, view.check_staging(&staged_parent))
        .ok_or(FailedCapture::Rejected)?;
    let observe_birth = provider.capabilities().birth_time;
    let birth_supported = observe_birth
        && view
            .root()
            .ok()
            .and_then(|node| node.birth_time())
            .is_some_and(valid_birth_time);
    let mut walker = Walk {
        view: &view,
        excluded: &options.exclusions,
        attempt,
    };
    let before = walker.run(true, |_, _, _, _| {});
    let mut files = Files::default();
    let estimated = files.plan(&before);
    walker.attempt.estimated_staging_bytes = Some(estimated);
    if let Some(reason) = view.notification_limit() {
        walker.attempt.notification_limit = Some(reason);
        let reason = match reason {
            NotificationLimit::NoSpace => provenance::NotificationLimit::NoSpace,
            NotificationLimit::FileLimit => provenance::NotificationLimit::FileLimit,
            NotificationLimit::NoMemory => provenance::NotificationLimit::NoMemory,
        };
        limits.insert(DeclaredLimit::ChangeNotificationUnavailable(reason));
    }
    let stage = walker
        .attempt
        .platform(&root, Stage::new(&staged_parent))
        .ok_or(FailedCapture::Rejected)?;
    let available = || view.available(&stage);
    let mut staging = Staging {
        spool: SpoolWriter(stage.path()),
        available: &available,
        estimated,
        exhausted: None,
        stored_sizes: BTreeSet::new(),
    };
    let mut entries = ManifestBuilder::default();
    let mut births = Births::new();
    let trusted = view.trusted_xattrs_visible();
    if !trusted {
        limits.insert(DeclaredLimit::TrustedXattrsMayBeHidden);
    }
    let read = walker.run(false, |path, node, stamp, attempt| {
        if let Some(prior) = before.get(path) {
            if prior != stamp {
                attempt.changed.insert(path.clone());
            } else if let Some(entry) = collect(
                path,
                node,
                stamp,
                &mut staging,
                &mut files,
                attempt,
                limits,
                trusted,
            ) {
                if observe_birth
                    && let Some(birth) = node.birth_time().filter(|birth| valid_birth_time(*birth))
                {
                    births.insert(entry.path.clone(), birth);
                }
                entries.push(entry);
            }
        } else {
            attempt.changed.insert(path.clone());
        }
    });
    walker.finish(&before, &read);
    if let Some(error) = staging.exhausted {
        return Err(error);
    }
    if !walker.attempt.failures.is_empty() || !walker.attempt.changed.is_empty() {
        return Err(FailedCapture::Rejected);
    }

    let manifest = entries.build().map_err(|error| {
        walker
            .attempt
            .fail(&root, FailureKind::InvalidManifest(error));
        FailedCapture::Rejected
    })?;
    validate_names(&manifest, options.names, walker.attempt);
    if !walker.attempt.failures.is_empty() {
        return Err(FailedCapture::Rejected);
    }
    let spool = PayloadSpool::acquired(stage);
    Ok((spool, manifest, births, birth_supported))
}

fn valid_birth_time(time: Timestamp) -> bool {
    time.nanoseconds < 1_000_000_000
}

fn validate_names(manifest: &Manifest, rules: NamingRules, attempt: &mut Attempt) {
    for problem in check_names(manifest, rules) {
        match problem {
            NameProblem::UnsupportedCheck(_) => {
                attempt.fail(&[], FailureKind::UnsupportedNameCheck);
            }
            NameProblem::InvalidUtf8 { path } => {
                attempt.fail(path.components(), FailureKind::NameEncoding);
            }
            NameProblem::Collision { paths } => {
                for path in paths {
                    attempt.fail(path.components(), FailureKind::NameCollision);
                }
            }
        }
    }
}

#[derive(Default)]
struct Files {
    inodes: BTreeMap<(u64, u64), FileGroup>,
}

struct FileGroup {
    anchor: Vec<u8>,
    members: usize,
    payload: Option<AcquiredPayload>,
}

impl Files {
    fn plan(&mut self, stamps: &walk::Inventory) -> u128 {
        let mut required = 0u128;
        for (path, stamp) in stamps.iter().filter(|(_, stamp)| stamp.kind == Kind::File) {
            match self.inodes.entry((stamp.device, stamp.inode)) {
                std::collections::btree_map::Entry::Vacant(entry) => {
                    entry.insert(FileGroup {
                        anchor: path.join(&b'/'),
                        members: 1,
                        payload: None,
                    });
                    required += u128::from(stamp.size);
                }
                std::collections::btree_map::Entry::Occupied(mut entry) => {
                    entry.get_mut().members += 1;
                }
            }
        }
        required
    }

    fn payload(
        &mut self,
        path: &[Vec<u8>],
        node: &impl SourceEntry,
        stamp: &Stamp,
        staging: &mut Staging<'_>,
        attempt: &mut Attempt,
    ) -> Option<(&AcquiredPayload, Option<HardlinkGroup>)> {
        let group = self.inodes.get_mut(&(stamp.device, stamp.inode))?;
        if group.payload.is_none() {
            group.payload = staging.read_payload(path, node, stamp, attempt);
        }
        let hardlink = (group.members > 1).then(|| HardlinkGroup(group.anchor.clone()));
        Some((group.payload.as_ref()?, hardlink))
    }
}

struct AcquiredPayload {
    digest: ContentDigest,
    ranges: Option<Vec<Range<u64>>>,
}

impl AcquiredPayload {
    fn sparse_attribute(
        &self,
        size: u64,
        limits: &mut BTreeSet<DeclaredLimit>,
    ) -> Option<Attribute> {
        if size == 0 {
            return None;
        }
        let Some(ranges) = self.ranges.as_deref() else {
            limits.insert(DeclaredLimit::SparseExtentLayout);
            return None;
        };
        if matches!(ranges, [range] if *range == (0..size)) {
            return None;
        }
        let value = ranges
            .iter()
            .map(|range| format!("{}+{}", range.start, range.end.saturating_sub(range.start)))
            .collect::<Vec<_>>()
            .join(",");
        Some(Attribute {
            class: Class::Ancillary,
            value: Value::Inline(value.into_bytes()),
        })
    }
}

const STAGING_RESERVE: u64 = 64 * 1024;

struct Staging<'a> {
    spool: SpoolWriter<'a>,
    available: &'a dyn Fn() -> io::Result<u64>,
    estimated: u128,
    exhausted: Option<FailedCapture>,
    stored_sizes: BTreeSet<u64>,
}

impl Staging<'_> {
    fn space_error(&mut self, path: &[Vec<u8>], required: u64, available: u64) {
        self.exhausted = Some(FailedCapture::InsufficientStagingSpace {
            path: path.to_vec(),
            estimated: self.estimated,
            required,
            available,
        });
    }

    fn io_error(
        &mut self,
        path: &[Vec<u8>],
        required: u64,
        available: u64,
        error: io::Error,
        attempt: &mut Attempt,
    ) {
        if matches!(
            error.kind(),
            io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded
        ) {
            self.space_error(path, required, (self.available)().unwrap_or(available));
        } else {
            attempt.stage(path, error);
        }
    }

    fn read_payload(
        &mut self,
        path: &[Vec<u8>],
        node: &impl SourceEntry,
        stamp: &Stamp,
        attempt: &mut Attempt,
    ) -> Option<AcquiredPayload> {
        if self.exhausted.is_some() {
            return None;
        }
        let required = stamp.size.saturating_add(STAGING_RESERVE);
        let available = if stamp.size == 0 {
            0
        } else {
            (self.available)()
                .map_err(|error| attempt.stage(path, error))
                .ok()?
        };
        if stamp.size != 0 && available < required && !self.stored_sizes.contains(&stamp.size) {
            self.space_error(path, required, available);
            return None;
        }
        let mut output = if stamp.size != 0 && available >= required {
            Some(
                self.spool
                    .temporary()
                    .map_err(|error| self.io_error(path, required, available, error, attempt))
                    .ok()?,
            )
        } else {
            // A low-space read may still identify a blob already in the spool.
            None
        };
        let mut digest = None;
        let mut called = false;
        let mut write_error = None;
        let stream = node.stream_with_data_ranges(stamp, &mut |reader| {
            if std::mem::replace(&mut called, true) {
                digest = None;
                return Err(io::Error::other(
                    "provider supplied a second payload stream",
                ));
            }
            match hash_and_spool(reader, output.as_mut(), stamp.size) {
                Ok(value) => digest = Some(value),
                Err(PayloadIo::Read(error)) => return Err(error),
                Err(PayloadIo::Stage(error)) => write_error = Some(error),
            }
            Ok(())
        });
        let wrote = output.is_some();
        drop(output);
        let stage_failed = write_error.is_some();
        if let Some(error) = write_error {
            self.io_error(path, required, available, error, attempt);
        }
        let value = attempt.platform(path, stream).and_then(|ranges| {
            if digest.is_none() && !stage_failed {
                attempt.fail(
                    path,
                    FailureKind::ProviderContract("expected one complete payload stream"),
                );
            }
            digest.map(|digest| AcquiredPayload { digest, ranges })
        });

        if let Some(AcquiredPayload { digest, .. }) = &value {
            match (stamp.size, wrote) {
                (0, _) => {}
                (_, true) => {
                    self.spool
                        .finish(digest)
                        .map_err(|error| self.io_error(path, required, available, error, attempt))
                        .ok()?;
                    self.stored_sizes.insert(stamp.size);
                }
                _ if self
                    .spool
                    .blob_path(digest)
                    .is_some_and(|blob| blob.is_file()) => {}
                _ => {
                    self.space_error(path, required, available);
                    return None;
                }
            }
        } else if wrote {
            self.spool
                .discard_pending()
                .map_err(|error| attempt.stage(path, error))
                .ok()?;
        }
        value
    }
}

#[allow(clippy::too_many_arguments)]
fn collect(
    path: &[Vec<u8>],
    node: &impl SourceEntry,
    stamp: &Stamp,
    staging: &mut Staging<'_>,
    files: &mut Files,
    attempt: &mut Attempt,
    limits: &mut BTreeSet<DeclaredLimit>,
    trusted: bool,
) -> Option<Entry> {
    let entry_path = if path.is_empty() {
        EntryPath::root()
    } else {
        EntryPath::new(path.to_vec())
            .map_err(|error| attempt.fail(path, FailureKind::InvalidName(error)))
            .ok()?
    };
    if stamp.kind == Kind::Special(UnsupportedKind::Socket) {
        limits.insert(DeclaredLimit::SocketSkipped(entry_path));
        return None;
    }
    if matches!(stamp.kind, Kind::Fifo | Kind::Device { .. }) && stamp.links > 1 {
        attempt.fail(path, FailureKind::SpecialFileHardlinks);
        return None;
    }
    let xattrs = match node.xattrs(trusted) {
        Ok(read) => {
            let unsupported = read
                .limits
                .iter()
                .any(|limit| matches!(limit, Limit::XattrsUnsupported { .. }));
            if unsupported && entry_path.is_root() {
                attempt.fail(
                    path,
                    FailureKind::Platform(PlatformError::Filesystem {
                        operation: "read root xattrs",
                        path: ".".into(),
                        field: dirt_platform::Field::Xattrs,
                        source: io::ErrorKind::Unsupported.into(),
                    }),
                );
                return None;
            }
            limits.extend(read.limits.into_iter().map(|limit| match limit {
                Limit::XattrsUnsupported { .. } => {
                    DeclaredLimit::XattrsUnsupported(entry_path.clone())
                }
                Limit::TrustedXattrsMayBeHidden => DeclaredLimit::TrustedXattrsMayBeHidden,
            }));
            Some((!unsupported).then_some(read.attributes))
        }
        Err(errors) => {
            if errors.is_empty() {
                attempt.fail(
                    path,
                    FailureKind::ProviderContract("missing xattr failure details"),
                );
            }
            for error in errors {
                attempt.platform::<()>(path, Err(error));
            }
            None
        }
    };
    let mut extended = BTreeMap::new();
    let (kind, hardlink_group) = match stamp.kind {
        Kind::Directory => (EntryKind::Directory, None),
        Kind::Symlink => (
            EntryKind::Symlink {
                target: attempt.platform(path, node.target())?,
            },
            None,
        ),
        Kind::File => {
            let (payload, group) = files.payload(path, node, stamp, staging, attempt)?;
            if let Some(attribute) = payload.sparse_attribute(stamp.size, limits) {
                extended.insert(AttributeKey::linux_data(), attribute);
            }
            (
                EntryKind::RegularFile {
                    size: stamp.size,
                    digest: payload.digest.clone(),
                },
                group,
            )
        }
        Kind::Fifo => (EntryKind::Fifo, None),
        Kind::Device { kind, major, minor } => (EntryKind::Device { kind, major, minor }, None),
        Kind::Special(_) => return None,
    };
    Some(Entry {
        path: entry_path,
        kind,
        metadata: EntryMetadata {
            mode: Some(stamp.mode),
            mtime: Some(stamp.mtime),
            owner: Some(stamp.owner),
            xattrs: xattrs?,
            hardlink_group,
            extended,
        },
    })
}

impl Attempt {
    fn platform<T>(&mut self, path: &[Vec<u8>], result: Result<T, PlatformError>) -> Option<T> {
        match result {
            Ok(value) => Some(value),
            Err(PlatformError::ChangedEntry { .. } | PlatformError::UnstableXattrs { .. }) => {
                self.changed.insert(path.to_vec());
                None
            }
            Err(error @ PlatformError::CaptureWatchOverflow) => {
                self.changed.insert(path.to_vec());
                self.fail(path, FailureKind::Platform(error));
                None
            }
            Err(error) => {
                self.fail(path, FailureKind::Platform(error));
                None
            }
        }
    }

    fn stage(&mut self, path: &[Vec<u8>], error: io::Error) -> FailedCapture {
        self.fail(path, FailureKind::Stage(error));
        FailedCapture::Rejected
    }

    fn fail(&mut self, path: &[Vec<u8>], kind: FailureKind) {
        let signature = format!("{kind:?}");
        if !self
            .failures
            .iter()
            .any(|prior| prior.path == path && format!("{:?}", prior.kind) == signature)
        {
            self.failures.push(Failure {
                path: path.to_vec(),
                kind,
            });
        }
    }
}
