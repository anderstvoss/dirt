//! Durable single-installation capture, publication and restore.
#![forbid(unsafe_code)]
#![cfg(target_os = "linux")]

mod backend;
mod git;
mod journal;
mod registry;
mod restic;
mod transfer;
pub use transfer::RestorePolicy;

use std::{
    collections::BTreeMap,
    fmt,
    fs::{self, File},
    io::{self, Write as _},
    path::{Path, PathBuf},
    str::FromStr,
};

pub use backend::PairPresence;
use dirt_capture::{Options, PayloadSpool, Provider, RecordError, ScanError, scan_started};
use dirt_core::{
    capture::validate_capture,
    encoding::{EncodeError, encode_record},
    graph::{CaptureRecord, Catalog, CatalogError},
    hash::HashAlgorithm,
    identity::{CaptureId, DatasetId, InvalidUuid, RepositoryId},
    manifest::{EntryKind, Manifest},
};
use dirt_platform::{
    CaptureStart, Clock, NameResolver, PlatformError, RandomSource, durable, new_capture_id,
};
use dirt_restic::SnapshotId;
use dirt_store::{Capture, Store, StoreError};
pub use git::{GitDestination, Publication, PublicationBackend};
pub use registry::{BackendKind, Capability, EndpointKind, ExecutorKind, Registration};

use journal::{Intent, Journal, Operation, Phase};

const HASH: HashAlgorithm = HashAlgorithm::Sha256;

/// The random v4 identifier of one local operation.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct OperationId(CaptureId);

impl fmt::Display for OperationId {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(out)
    }
}

impl FromStr for OperationId {
    type Err = InvalidUuid;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let id: CaptureId = text.parse()?;
        let canonical = id.to_string();
        if canonical != text
            || canonical.as_bytes()[14] != b'4'
            || !matches!(canonical.as_bytes()[19], b'8' | b'9' | b'a' | b'b')
        {
            return Err(InvalidUuid);
        }
        Ok(Self(id))
    }
}

#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    Platform(PlatformError),
    Scan(Box<ScanError>),
    Record(RecordError),
    Store(StoreError),
    Catalog(CatalogError),
    Encode(EncodeError),
    Restic(Box<dirt_restic::OperationError>),
    Git(Box<dirt_git::Error>),
    CorruptJournal { line: usize },
    TornJournal,
    UnknownOperation(OperationId),
    InvalidTransition(OperationId),
    PendingOperation(OperationId),
    BackendUnavailable(RepositoryId),
    DestinationOccupied(PathBuf),
    StagingOwnership(PathBuf),
    CaptureMismatch(CaptureId),
    NoOwnedOrphan(OperationId),
    DestinationBinding(RepositoryId),
    RestoreObjects(dirt_capture::level2::Error),
    RestoreDifference(Box<dirt_capture::verify_tree::Report>),
    CorruptRegistry,
    InvalidRegistration(RepositoryId),
    RepositoryAlreadyRegistered(RepositoryId),
    RepositoryNotRegistered(RepositoryId),
    RepositoryCapability(RepositoryId, Capability),
}

macro_rules! from_error {
    ($($variant:ident : $source:path),+ $(,)?) => {$(
        impl From<$source> for Error {
            fn from(error: $source) -> Self { Self::$variant(error) }
        }
    )+};
}

from_error!(Io: io::Error, Platform: PlatformError, Record: RecordError, Store: StoreError,
    Catalog: CatalogError, Encode: EncodeError, RestoreObjects: dirt_capture::level2::Error);

impl From<ScanError> for Error {
    fn from(error: ScanError) -> Self {
        Self::Scan(Box::new(error))
    }
}

impl From<dirt_restic::OperationError> for Error {
    fn from(error: dirt_restic::OperationError) -> Self {
        Self::Restic(Box::new(error))
    }
}

impl From<dirt_git::Error> for Error {
    fn from(error: dirt_git::Error) -> Self {
        Self::Git(Box::new(error))
    }
}

impl fmt::Display for Error {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => e.fmt(out),
            Self::Platform(e) => e.fmt(out),
            Self::Scan(e) => e.fmt(out),
            Self::Record(e) => e.fmt(out),
            Self::Store(e) => e.fmt(out),
            Self::Catalog(e) => e.fmt(out),
            Self::Encode(e) => e.fmt(out),
            Self::Restic(e) => e.fmt(out),
            Self::Git(e) => e.fmt(out),
            Self::CorruptJournal { line } => write!(out, "corrupt journal at complete line {line}"),
            Self::TornJournal => out.write_str("journal has a torn tail requiring recovery"),
            Self::UnknownOperation(id) => write!(out, "unknown operation {id}"),
            Self::InvalidTransition(id) => write!(out, "invalid transition for operation {id}"),
            Self::PendingOperation(id) => write!(out, "operation {id} requires recovery"),
            Self::BackendUnavailable(id) => {
                write!(out, "no configured backend for destination {id}")
            }
            Self::DestinationOccupied(path) => {
                write!(out, "restore destination is occupied: {}", path.display())
            }
            Self::StagingOwnership(path) => write!(
                out,
                "staging ownership could not be verified: {}",
                path.display()
            ),
            Self::CaptureMismatch(id) => write!(out, "capture {id} does not match its intent"),
            Self::DestinationBinding(id) => write!(
                out,
                "destination {id} has a different or invalid repository binding"
            ),
            Self::RestoreObjects(e) => write!(out, "invalid restore objects: {e:?}"),
            Self::RestoreDifference(_) => out.write_str("restored tree differs from the manifest"),
            Self::CorruptRegistry => out.write_str("corrupt repository registry"),
            Self::InvalidRegistration(id) => {
                write!(out, "invalid registration for repository {id}")
            }
            Self::RepositoryAlreadyRegistered(id) => {
                write!(out, "repository {id} is already registered")
            }
            Self::RepositoryNotRegistered(id) => write!(out, "repository {id} is not registered"),
            Self::RepositoryCapability(id, capability) => {
                write!(out, "repository {id} does not declare {capability:?}")
            }
            Self::NoOwnedOrphan(id) => {
                write!(out, "operation {id} has no eligible unpublished snapshot")
            }
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            Self::Platform(e) => Some(e),
            Self::Scan(e) => Some(e),
            Self::Record(e) => Some(e),
            Self::Store(e) => Some(e),
            Self::Catalog(e) => Some(e),
            Self::Encode(e) => Some(e),
            Self::Restic(e) => Some(e),
            Self::Git(e) => Some(e),
            _ => None,
        }
    }
}

/// Caller-provided acquisition configuration. Supply the same configuration
/// when explicitly retrying a rolled-back capture.
pub struct Acquisition<'a, P> {
    pub provider: &'a P,
    pub options: &'a Options,
    pub clock: &'a dyn Clock,
    pub resolver: &'a mut dyn NameResolver,
    pub parents: Vec<CaptureId>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecoveryMode {
    ResumePublication,
    ReportOrphans,
}

#[derive(Debug)]
pub enum RecoveryAction {
    Busy,
    CaptureRetryable(CaptureStart),
    CaptureCompleted,
    PublicationCompleted,
    PublicationPending,
    PublicationRejected,
    Orphan(SnapshotId),
    OrphanForgotten(SnapshotId),
    GitOrphan(dirt_git::Oid),
    GitOrphanDeleted(dirt_git::Oid),
    RestoreCancelled,
    RestoreCompleted(dirt_restic::tree::Report),
    Failed(Error),
}

#[derive(Debug)]
pub struct RecoveryEntry {
    pub operation: OperationId,
    pub dataset: DatasetId,
    pub capture: CaptureId,
    pub action: RecoveryAction,
}

#[derive(Debug, Default)]
pub struct RecoveryReport {
    pub ignored_tail_bytes: usize,
    pub catalog_rebuilt: bool,
    pub operations: Vec<RecoveryEntry>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PublicationStatus {
    Available,
    Partial,
    Failed,
}

/// Local state is private to cooperating callers on the same installation.
/// Backend options, credentials and acquisition policies remain caller-owned.
pub struct Local<'a> {
    root: PathBuf,
    store: Store,
    bindings: backend::Bindings<'a>,
}

impl<'a> Local<'a> {
    fn open_bindings(
        root: &Path,
        bindings: backend::Bindings<'a>,
        mode: RecoveryMode,
    ) -> Result<(Self, RecoveryReport), Error> {
        let root = std::env::current_dir()?.join(root);
        ensure_private_dir(&root)?;
        let root = root.canonicalize()?;
        let store = Store::new(root.join("store"), HASH);
        for name in ["locks", "work", "destinations"] {
            ensure_private_dir(&root.join(name))?;
        }
        let installation = Self {
            root,
            store,
            bindings,
        };
        {
            let journal = Journal::lock(&installation.root)?;
            journal.registry()?;
            journal.repair_registry()?;
            for id in installation.bindings.ids() {
                installation.check_registration(&journal, id, None)?;
            }
        }
        let report = installation.recover(mode)?;
        Ok((installation, report))
    }

    /// Starts a capture and commits its independent payload and metadata.
    ///
    /// # Errors
    /// Returns acquisition, validation, locking or durability errors. A failed
    /// attempt remains in the journal for recovery.
    pub fn capture<P: Provider>(
        &self,
        dataset: DatasetId,
        source: &Path,
        random: &dyn RandomSource,
        acquisition: Acquisition<'_, P>,
    ) -> Result<CaptureRecord, Error> {
        let source = source.canonicalize()?;
        let start = CaptureStart::new(acquisition.clock, random)?;
        let id = OperationId(new_capture_id(random)?);
        let mut op = Operation::new(id, start.id(), dataset, Intent::Capture { start, source });
        let _lock = self.operation_lock(&op, true)?;
        {
            let journal = Journal::lock(&self.root)?;
            if let Some(pending) = journal.read()?.operations.values().find(|item| {
                item.dataset == dataset
                    && matches!(item.intent, Intent::Capture { .. })
                    && !matches!(item.phase(), Phase::Done | Phase::RolledBack)
            }) {
                return Err(Error::PendingOperation(pending.id));
            }
            journal.begin(&op)?;
        }
        self.acquire(&mut op, acquisition)
    }

    /// Retries acquisition for a rolled-back capture with its original ID and time.
    ///
    /// # Errors
    /// Returns an error if recovery has not rolled back this operation or the
    /// capture cannot now be acquired and committed.
    pub fn retry_capture<P: Provider>(
        &self,
        id: OperationId,
        acquisition: Acquisition<'_, P>,
    ) -> Result<CaptureRecord, Error> {
        let op = self.find(id)?;
        let _lock = self.operation_lock(&op, true)?;
        let mut op = self.find(id)?;
        if op.phase() != &Phase::RolledBack {
            return Err(Error::InvalidTransition(id));
        }
        {
            let journal = Journal::lock(&self.root)?;
            if let Some(pending) = journal.read()?.operations.values().find(|item| {
                item.dataset == op.dataset
                    && matches!(item.intent, Intent::Capture { .. })
                    && !matches!(item.phase(), Phase::Done | Phase::RolledBack)
            }) {
                return Err(Error::PendingOperation(pending.id));
            }
            journal.advance(&mut op, Phase::Intent)?;
        }
        self.acquire(&mut op, acquisition)
    }

    fn acquire<P: Provider>(
        &self,
        op: &mut Operation,
        acquisition: Acquisition<'_, P>,
    ) -> Result<CaptureRecord, Error> {
        let Intent::Capture { start, source } = &op.intent else {
            return Err(Error::InvalidTransition(op.id));
        };
        let work = self.work(op.id);
        ensure_private_dir(&work)?;
        let scanned = scan_started(
            acquisition.provider,
            source,
            &work,
            acquisition.options,
            acquisition.clock,
            *start,
            acquisition.resolver,
        )?;
        self.advance(op, Phase::Acquired)?;
        let (record, filesystem, capture) = scanned.metadata(op.dataset, acquisition.parents)?;
        let manifest = validate_capture(&record, &filesystem, Some(&capture))
            .map_err(|source| StoreError::InconsistentCapture {
                id: record.id(),
                source,
            })?
            .manifest;
        verify_payloads(&scanned.spool, &manifest)?;
        self.advance(op, Phase::Validated)?;

        let staged = Store::new(work.join("staged-store"), HASH);
        staged.put_capture(&record, &filesystem, Some(&capture))?;
        checkpoint("store-staged");
        scanned
            .spool
            .retain(&staged.payload_dir(record.id()), checkpoint)?;
        checkpoint("payload-retained");
        self.store
            .install_staged_capture(&staged, record.id(), || checkpoint("store-rename"))?;
        checkpoint("store-installed");
        self.finish_capture(op)?;
        self.ensure_catalog(false)?;
        Ok(record)
    }

    fn finish_capture(&self, op: &mut Operation) -> Result<RecoveryAction, Error> {
        let capture = self.store.sync_installed_capture(op.capture)?;
        let Intent::Capture { start, .. } = op.intent else {
            return Err(Error::InvalidTransition(op.id));
        };
        if capture.record.dataset() != op.dataset || capture.record.captured() != start.captured() {
            return Err(Error::CaptureMismatch(op.capture));
        }
        self.verify_capture_payload(&capture)?;
        if op.phase() == &Phase::Validated {
            self.advance(op, Phase::StorePublished)?;
        }
        durable::remove_stage(&self.work(op.id))?;
        self.advance(op, Phase::Done)?;
        Ok(RecoveryAction::CaptureCompleted)
    }

    fn recover_capture(
        &self,
        op: &mut Operation,
        start: CaptureStart,
    ) -> Result<RecoveryAction, Error> {
        if matches!(op.phase(), Phase::Validated | Phase::StorePublished) {
            match self.store.get_capture(op.capture) {
                Ok(_) => return self.finish_capture(op),
                Err(StoreError::MissingCaptureRecord(_)) if op.phase() == &Phase::Validated => {}
                Err(error) => return Err(error.into()),
            }
        }
        durable::remove_stage(&self.work(op.id))?;
        if op.phase() != &Phase::RolledBack {
            self.advance(op, Phase::RolledBack)?;
        }
        Ok(RecoveryAction::CaptureRetryable(start))
    }

    fn verify_capture_payload(&self, capture: &Capture) -> Result<(), Error> {
        let dir = self.store.payload_dir(capture.record.id());
        if !fs::symlink_metadata(&dir)?.is_dir() {
            return Err(Error::CaptureMismatch(capture.record.id()));
        }
        verify_payloads(&PayloadSpool::retained(dir), &capture.metadata.manifest)?;
        Ok(())
    }

    /// Replays in-flight operations. A busy operation belongs to a live
    /// process or a native subprocess and is left for a later pass.
    ///
    /// # Errors
    /// Returns a journal, state or catalog error. Individual operation failures
    /// are returned as typed entries.
    pub fn recover(&self, mode: RecoveryMode) -> Result<RecoveryReport, Error> {
        let log = {
            let journal = Journal::lock(&self.root)?;
            let log = journal.read()?;
            journal.repair(&log)?;
            log
        };
        let mut report = RecoveryReport {
            ignored_tail_bytes: log.torn_bytes,
            ..RecoveryReport::default()
        };
        for operation in log
            .operations
            .into_values()
            .filter(|op| !op.phase().terminal())
        {
            let action = match self.operation_lock(&operation, false) {
                Ok(lock) => self.recover_locked(operation.id, &lock, mode),
                Err(Error::Io(e)) if e.kind() == io::ErrorKind::WouldBlock => {
                    Ok(Some(RecoveryAction::Busy))
                }
                Err(error) => Err(error),
            };
            let action = match action {
                Ok(Some(action)) => action,
                Ok(None) => continue,
                Err(error) => RecoveryAction::Failed(error),
            };
            report.operations.push(RecoveryEntry {
                operation: operation.id,
                dataset: operation.dataset,
                capture: operation.capture,
                action,
            });
        }
        report.catalog_rebuilt = self.ensure_catalog(false)?;
        Ok(report)
    }

    fn recover_locked(
        &self,
        id: OperationId,
        lock: &File,
        mode: RecoveryMode,
    ) -> Result<Option<RecoveryAction>, Error> {
        let mut op = match self.find(id) {
            Ok(op) if !op.phase().terminal() => op,
            Ok(_) | Err(Error::UnknownOperation(_)) => return Ok(None),
            Err(error) => return Err(error),
        };
        let action = match op.intent.clone() {
            Intent::Capture { start, .. } => self.recover_capture(&mut op, start),
            Intent::Publish { destination, .. } => {
                self.check_registration(
                    &Journal::lock(&self.root)?,
                    destination,
                    Some(Capability::Recover),
                )?;
                self.repository_backend(destination)?
                    .recover_publication(self, &mut op, lock, mode)
            }
            Intent::Restore { .. } => self.recover_restore(&mut op, lock),
        }?;
        Ok(Some(action))
    }

    /// Atomically drops terminal operations. Retryable capture intents and
    /// unresolved publication intents remain in the journal.
    ///
    /// # Errors
    /// Returns a verification or filesystem error.
    pub fn compact(&self) -> Result<(), Error> {
        Journal::lock(&self.root)?.compact()
    }

    /// Returns a capture only after verifying its record, parts and payloads.
    ///
    /// # Errors
    /// Returns a typed error on a missing or damaged capture.
    pub fn read_capture(&self, id: CaptureId) -> Result<Capture, Error> {
        let capture = self.store.get_capture(id)?;
        self.verify_capture_payload(&capture)?;
        Ok(capture)
    }

    /// Returns one dataset's history from verified store records.
    ///
    /// # Errors
    /// Returns a store or catalog error.
    pub fn catalog(&self, dataset: DatasetId) -> Result<Catalog, Error> {
        Ok(self.store.rebuild_catalog(dataset)?)
    }

    /// Rebuilds the local catalog cache solely from verified store records.
    ///
    /// # Errors
    /// Returns a record, ancestry, encoding or persistence error.
    pub fn rebuild(&self) -> Result<(), Error> {
        self.ensure_catalog(true).map(|_| ())
    }

    fn ensure_catalog(&self, force: bool) -> Result<bool, Error> {
        let _journal = Journal::lock(&self.root)?;
        let mut catalogs = BTreeMap::new();
        let mut canonical = b"dirt-local-catalog 1\n".to_vec();
        for id in self.store.record_ids()? {
            let record = self.store.get_record(id)?;
            let bytes = encode_record(&record)?;
            writeln!(canonical, "record {}", bytes.len())?;
            canonical.extend_from_slice(bytes.as_bytes());
            catalogs
                .entry(record.dataset())
                .or_insert_with(|| Catalog::new(record.dataset()))
                .insert(record)?;
        }
        match fs::read(self.root.join("catalog")) {
            Ok(bytes) if !force && bytes == canonical => {
                journal::discard_replacement(&self.root, "catalog")?;
                return Ok(false);
            }
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        }
        journal::replace(&self.root, "catalog", "catalog", |file| {
            file.write_all(&canonical)
        })?;
        Ok(true)
    }

    fn work(&self, id: OperationId) -> PathBuf {
        self.root.join("work").join(id.to_string())
    }

    fn find(&self, id: OperationId) -> Result<Operation, Error> {
        Journal::lock(&self.root)?
            .read()?
            .operations
            .remove(&id)
            .ok_or(Error::UnknownOperation(id))
    }

    fn advance(&self, op: &mut Operation, phase: Phase) -> Result<(), Error> {
        Journal::lock(&self.root)?.advance(op, phase)
    }

    fn operation_lock(&self, op: &Operation, blocking: bool) -> Result<File, Error> {
        let key = match &op.intent {
            Intent::Capture { .. } => format!("capture-{}", op.dataset),
            Intent::Publish { destination, .. } => {
                format!("publish-{destination}-{}", op.capture)
            }
            Intent::Restore { destination, .. } => format!(
                "restore-{}",
                journal::checksum(destination.as_os_str().as_encoded_bytes())
            ),
        };
        Ok(durable::lock(&self.root.join("locks").join(key), blocking)?)
    }
}

fn ensure_private_dir(path: &Path) -> io::Result<()> {
    match durable::private_dir(path) {
        Err(error)
            if error.kind() == io::ErrorKind::AlreadyExists
                && fs::symlink_metadata(path)?.is_dir() =>
        {
            durable::sync_dir(path.parent().ok_or(io::ErrorKind::InvalidInput)?)
        }
        result => result,
    }
}

fn verify_payloads(spool: &PayloadSpool, manifest: &Manifest) -> io::Result<()> {
    let mut verified = std::collections::HashSet::new();
    for entry in manifest.entries() {
        if let EntryKind::RegularFile { digest, size } = &entry.kind
            && *size != 0
            && verified.insert((digest, size))
        {
            spool.verify(digest, *size)?;
        }
    }
    Ok(())
}

#[cfg(test)]
fn armed(point: &str) -> bool {
    std::env::var("DIRT_LOCAL_TEST_ABORT").is_ok_and(|name| name == point)
}

#[cfg(test)]
fn checkpoint(point: &str) {
    if armed(point) {
        std::process::abort();
    }
}

#[cfg(not(test))]
fn checkpoint(_: &str) {}

#[cfg(test)]
mod tests;
