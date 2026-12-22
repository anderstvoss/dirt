//! Durable single-installation capture, publication and restore.
#![forbid(unsafe_code)]
#![cfg(target_os = "linux")]

mod backend;
mod cancellation;
mod catalog_storage;
mod journal;
mod placement;
mod registry;
mod seal;
mod staging;
mod transfer;
pub use placement::CapturePlacement;
pub use transfer::{RestorePolicy, SparsePolicy};

use std::{
    collections::BTreeMap,
    fmt,
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    str::FromStr,
};

use dirt_backend::{BackendError, CaptureSeal};
pub use dirt_backend::{
    Capability, NativeLocator, PairPresence, Publication, PublicationStatus, RecoveryMode,
    RepositoryBackend,
};
use dirt_capture::{Options, PayloadSpool, Provider, RecordError, ScanError, scan_started};
use dirt_core::{
    encoding::EncodeError,
    graph::{CaptureRecord, Catalog, CatalogError},
    hash::HashAlgorithm,
    identity::{CaptureId, DatasetId, InvalidUuid, RepositoryId},
};
use dirt_platform::{
    CaptureStart, Clock, NameResolver, PlatformError, RandomSource, durable, new_capture_id,
};
use dirt_store::{Capture, StoreError};
pub use registry::{EndpointKind, ExecutorKind, Registration};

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
    Backend(BackendError),
    CorruptJournal {
        line: usize,
    },
    TornJournal,
    UnknownOperation(OperationId),
    UnknownCapture(CaptureId),
    InvalidTransition(OperationId),
    PendingOperation(OperationId),
    BackendUnavailable(RepositoryId),
    DestinationOccupied(PathBuf),
    StagingOwnership(PathBuf),
    CaptureMismatch(CaptureId),
    CaptureAlreadyPublished {
        capture: CaptureId,
        destinations: Vec<RepositoryId>,
    },
    CaptureReferenced {
        capture: CaptureId,
        child: CaptureId,
    },
    UnownedPublication {
        capture: CaptureId,
        destination: RepositoryId,
    },
    DestinationBinding(RepositoryId),
    RestoreObjects(dirt_backend::level2::Error),
    RestoreTree(Box<dirt_backend::materialize::TreeFailure>),
    RestoreDifference(Box<dirt_backend::verify_tree::Report>),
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
    Catalog: CatalogError, Encode: EncodeError, RestoreObjects: dirt_backend::level2::Error);

impl From<ScanError> for Error {
    fn from(error: ScanError) -> Self {
        Self::Scan(Box::new(error))
    }
}

impl From<BackendError> for Error {
    fn from(error: BackendError) -> Self {
        Self::Backend(error)
    }
}

impl Error {
    /// Returns the fidelity evidence available when restore failed.
    #[must_use]
    pub fn fidelity_report(&self) -> dirt_backend::FidelityReport {
        match self {
            Self::RestoreTree(failure) => failure.report.clone(),
            Self::RestoreDifference(report) => (**report).clone(),
            Self::Backend(error) => error.fidelity_report(),
            error => dirt_backend::FidelityReport::repository_error(
                matches!(error, Self::CaptureMismatch(_) | Self::RestoreObjects(_)),
                error.to_string(),
            ),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => e.fmt(out),
            Self::Platform(e) => e.fmt(out),
            Self::RestoreTree(failure) => failure.source.fmt(out),
            Self::Scan(e) => e.fmt(out),
            Self::Record(e) => e.fmt(out),
            Self::Store(e) => e.fmt(out),
            Self::Catalog(e) => e.fmt(out),
            Self::Encode(e) => e.fmt(out),
            Self::Backend(e) => e.fmt(out),
            Self::CorruptJournal { line } => write!(out, "corrupt journal at complete line {line}"),
            Self::TornJournal => out.write_str("journal has a torn tail requiring recovery"),
            Self::UnknownCapture(id) => write!(out, "unknown capture operation for {id}"),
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
            Self::CaptureAlreadyPublished {
                capture,
                destinations,
            } => write!(
                out,
                "capture {capture} has committed publication in {destinations:?}"
            ),
            Self::CaptureReferenced { capture, child } => {
                write!(out, "capture {capture} is a parent of {child}")
            }
            Self::UnownedPublication {
                capture,
                destination,
            } => write!(
                out,
                "capture {capture} has unowned native state in {destination}"
            ),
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
            Self::Backend(e) => Some(e),
            _ => None,
        }
    }
}

/// Caller-provided acquisition configuration. A pre-seal retry may supply
/// different ancestry and options.
pub struct Acquisition<'a, P> {
    pub provider: &'a P,
    pub options: &'a Options,
    pub clock: &'a dyn Clock,
    pub resolver: &'a mut dyn NameResolver,
    pub parents: Vec<CaptureId>,
}

#[derive(Debug)]
pub enum RecoveryAction {
    Busy,
    CaptureRetryable(CaptureStart),
    CaptureCompleted,
    CaptureCancelled,
    PublicationCompleted,
    PublicationPending,
    PublicationRejected,
    Orphan(NativeLocator),
    OrphanRemoved(NativeLocator),
    RestoreCancelled,
    RestoreCompleted(dirt_backend::verify_tree::Report),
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

/// Local state is private to cooperating callers on the same installation.
/// Backend options, credentials and acquisition policies remain caller-owned.
pub struct Local<'a> {
    root: PathBuf,
    catalog_storage: catalog_storage::CatalogStorage,
    staging: staging::TransactionStaging,
    bindings: BTreeMap<RepositoryId, Box<dyn RepositoryBackend + 'a>>,
}

impl<'a> Local<'a> {
    /// Opens installation state with caller-owned repository bindings and runs recovery.
    ///
    /// # Errors
    /// Returns a state, registration, journal or catalog error.
    pub fn open(
        root: &Path,
        bindings: BTreeMap<RepositoryId, Box<dyn RepositoryBackend + 'a>>,
        mode: RecoveryMode,
    ) -> Result<(Self, RecoveryReport), Error> {
        let root = std::env::current_dir()?.join(root);
        ensure_private_dir(&root)?;
        let root = root.canonicalize()?;
        let catalog_storage = catalog_storage::CatalogStorage::new(&root);
        let staging = staging::TransactionStaging::open(&root)?;
        ensure_private_dir(&root.join("locks"))?;
        placement::initialize(&root)?;
        let installation = Self {
            root,
            catalog_storage,
            staging,
            bindings,
        };
        {
            let journal = Journal::lock(&installation.root)?;
            journal.registry()?;
            journal.repair_registry()?;
            for &id in installation.bindings.keys() {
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
                    && !item.phase().terminal()
                    && item.phase() != &Phase::RolledBack
            }) {
                return Err(Error::PendingOperation(pending.id));
            }
            if journal.read()?.operations.values().any(|entry| {
                entry.capture == op.capture && matches!(entry.intent, Intent::Capture { .. })
            }) || self.catalog_storage.contains_directory(op.capture)?
            {
                return Err(Error::CaptureMismatch(op.capture));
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
        if op.seal().is_some()
            && matches!(
                op.phase(),
                Phase::Sealed(_) | Phase::StorePublished | Phase::Done
            )
        {
            if op.phase() != &Phase::Done {
                self.finish_capture(&mut op)?;
                self.ensure_catalog(false)?;
            }
            return Ok(self.read_capture(op.capture)?.record);
        }
        if op.phase() != &Phase::RolledBack {
            return Err(Error::InvalidTransition(id));
        }
        {
            let journal = Journal::lock(&self.root)?;
            if let Some(pending) = journal.read()?.operations.values().find(|item| {
                item.dataset == op.dataset
                    && matches!(item.intent, Intent::Capture { .. })
                    && !item.phase().terminal()
                    && item.phase() != &Phase::RolledBack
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
        let Intent::Capture { start, source } = op.intent.clone() else {
            return Err(Error::InvalidTransition(op.id));
        };
        let work = self.staging.path(op.id);
        ensure_private_dir(&work)?;
        self.advance(
            op,
            Phase::Acquiring(seal::attempt_context(
                &acquisition.parents,
                acquisition.options,
            )),
        )?;
        let scanned = match scan_started(
            acquisition.provider,
            &source,
            &work,
            acquisition.options,
            acquisition.clock,
            start,
            acquisition.resolver,
        ) {
            Ok(scanned) => scanned,
            Err(error) => {
                if let ScanError::Failed { report, .. } = &error {
                    self.advance(
                        op,
                        Phase::AcquisitionReported(seal::attempt_times(report, false)),
                    )?;
                }
                return Err(error.into());
            }
        };
        self.advance(
            op,
            Phase::AcquisitionReported(seal::attempt_times(&scanned.report, true)),
        )?;
        self.advance(op, Phase::Acquired)?;
        let (record, filesystem, capture) = scanned.metadata(op.dataset, acquisition.parents)?;
        let seal = CaptureSeal::new(&record, &filesystem, Some(&capture))?;
        seal.verify_payloads(record.id(), &scanned.spool)?;
        checkpoint("validated");

        let staged = self.staging.staged_store(op.id);
        staged.put_capture(&record, &filesystem, Some(&capture))?;
        checkpoint("store-staged");
        scanned
            .spool
            .retain(&placement::payload_path(&staged, record.id()), checkpoint)?;
        checkpoint("payload-retained");
        catalog_storage::write_seal(&staged.capture_dir(record.id()), &seal)?;
        self.advance(op, Phase::Sealed(seal.digest()))?;
        self.finish_capture(op)?;
        self.ensure_catalog(false)?;
        Ok(record)
    }

    fn finish_capture(&self, op: &mut Operation) -> Result<RecoveryAction, Error> {
        if let Some(expected) = op.seal() {
            let staged = self.staging.staged_store(op.id);
            if op.phase() == &Phase::Sealed(expected.clone())
                && staged.capture_dir(op.capture).try_exists()?
            {
                let capture = staged.get_capture(op.capture)?;
                let seal = catalog_storage::check_seal(&staged, &capture, Some(expected))?;
                seal.verify_payloads(
                    op.capture,
                    &PayloadSpool::retained(placement::payload_path(&staged, op.capture)),
                )?;
                self.catalog_storage
                    .store()
                    .install_staged_capture(&staged, op.capture, || checkpoint("store-rename"))?;
                checkpoint("store-installed");
            }
        }
        let capture = self
            .catalog_storage
            .store()
            .sync_installed_capture(op.capture)?;
        if !seal::matches_reservation(&capture.record, op) {
            return Err(Error::CaptureMismatch(op.capture));
        }
        let description =
            catalog_storage::check_seal(self.catalog_storage.store(), &capture, op.seal())?;
        description.verify_payloads(
            op.capture,
            &PayloadSpool::retained(placement::payload_path(
                self.catalog_storage.store(),
                op.capture,
            )),
        )?;
        if matches!(op.phase(), Phase::Validated | Phase::Sealed(_)) {
            self.advance(op, Phase::StorePublished)?;
        }
        self.staging.remove(op.id)?;
        self.advance(op, Phase::Done)?;
        Ok(RecoveryAction::CaptureCompleted)
    }

    fn recover_capture(
        &self,
        op: &mut Operation,
        start: CaptureStart,
        lock: &File,
    ) -> Result<RecoveryAction, Error> {
        if matches!(
            op.phase(),
            Phase::CaptureCancelling | Phase::CaptureDiscarding
        ) {
            self.finish_cancellation(op, lock)?;
            return Ok(RecoveryAction::CaptureCancelled);
        }
        if op.seal().is_some() {
            return self.finish_capture(op);
        }
        if matches!(op.phase(), Phase::Validated | Phase::StorePublished) {
            match self.catalog_storage.objects(op.capture) {
                Ok(_) => return self.finish_capture(op),
                Err(StoreError::MissingCaptureRecord(_)) if op.phase() == &Phase::Validated => {}
                Err(error) => return Err(error.into()),
            }
        }
        self.staging.remove(op.id)?;
        if op.phase() != &Phase::RolledBack {
            self.advance(op, Phase::RolledBack)?;
        }
        Ok(RecoveryAction::CaptureRetryable(start))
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
        let mut pending: Vec<_> = log
            .operations
            .into_values()
            .filter(|op| !op.phase().terminal())
            .collect();
        // A legacy store installation can need to finish before recovering
        // its publication. Cancellation also owns cleanup of its publications.
        pending.sort_by_key(|op| !matches!(op.intent, Intent::Capture { .. }));
        for operation in pending {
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
            Intent::Capture { start, .. } => self.recover_capture(&mut op, start, lock),
            Intent::Publish { .. } => {
                let log = Journal::lock(&self.root)?.read()?;
                if log.operations.values().any(|capture| {
                    capture.capture == op.capture
                        && matches!(
                            capture.phase(),
                            Phase::CaptureCancelling | Phase::CaptureDiscarding
                        )
                }) {
                    return Ok(None);
                }
                self.recover_publication(&mut op, lock, mode)
            }
            Intent::Restore { .. } => self.recover_restore(&mut op, lock),
        }?;
        Ok(Some(action))
    }

    /// Atomically compacts the journal. Sealed captures and completed
    /// publications retain the evidence required to authorize cancellation.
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
        let capture = self.catalog_storage.objects(id)?;
        self.verify_capture_payload(&capture)?;
        let journal = Journal::lock(&self.root)?;
        if let Some(op) = journal
            .read()?
            .operations
            .values()
            .find(|op| op.capture == id && matches!(op.intent, Intent::Capture { .. }))
        {
            if matches!(
                op.phase(),
                Phase::CaptureCancelling | Phase::CaptureDiscarding | Phase::Cancelled
            ) {
                return Err(Error::InvalidTransition(op.id));
            }
            if let Some(seal) = op.seal() {
                catalog_storage::check_seal(self.catalog_storage.store(), &capture, Some(seal))?;
            }
        }
        Ok(capture)
    }

    /// Returns one dataset's history from verified store records.
    ///
    /// # Errors
    /// Returns a store or catalog error.
    pub fn catalog(&self, dataset: DatasetId) -> Result<Catalog, Error> {
        let _journal = Journal::lock(&self.root)?;
        Ok(self.catalog_storage.history(dataset)?)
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
        self.catalog_storage.refresh_index(force)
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

    fn capture_lock(&self, dataset: DatasetId, blocking: bool) -> Result<File, Error> {
        Ok(durable::lock(
            &self.root.join("locks").join(format!("capture-{dataset}")),
            blocking,
        )?)
    }

    fn operation_lock(&self, op: &Operation, blocking: bool) -> Result<File, Error> {
        let key = match &op.intent {
            Intent::Capture { .. } | Intent::Publish { .. } => {
                return self.capture_lock(op.dataset, blocking);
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
