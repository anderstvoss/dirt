use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs, io,
    path::Path,
};

use dirt_backend::{
    BackendError, CancellationState, Capability, CaptureKey, Checkpoint, ErrorKind, NativeLocator,
    PairPresence, Pending, Publication, PublicationJournal, PublicationRecovery, PublicationStatus,
    RecoveryMode, RecoveryPayload, RepositoryBackend, Result, Scope, SealedCapture,
    VerifiedCapture,
};
use dirt_core::{
    graph::CaptureRecord,
    identity::{CaptureId, DatasetId, RepositoryId},
    manifest::EntryPath,
};
use dirt_platform::durable;

use crate::{
    Error, Exit, OperationError, PublicationEvent, PublicationTokens, Repository, SnapshotId,
    tree::Report,
};

impl From<OperationError> for BackendError {
    fn from(error: OperationError) -> Self {
        let kind = match &error.error {
            Error::Io(error) => match error.kind() {
                io::ErrorKind::NotFound => ErrorKind::NotFound,
                io::ErrorKind::PermissionDenied => ErrorKind::Unauthorized,
                io::ErrorKind::WouldBlock => ErrorKind::Busy,
                _ => ErrorKind::NativeFailure,
            },
            Error::MissingCapture(_)
            | Error::MissingPublished(_)
            | Error::Restic {
                exit: Exit::RepositoryMissing,
                ..
            } => ErrorKind::NotFound,
            Error::Restic {
                exit: Exit::Locked, ..
            } => ErrorKind::Busy,
            Error::Restic {
                exit: Exit::WrongPassword,
                ..
            }
            | Error::CleanupRefused(_) => ErrorKind::Unauthorized,
            Error::NamespaceUnavailable => ErrorKind::Unavailable,
            Error::UnsupportedLayout(_) | Error::UnsupportedVersion(_) => ErrorKind::Unsupported,
            Error::Corruption { .. }
            | Error::RecordIntegrity(_)
            | Error::BlobDigest { .. }
            | Error::BlobSize { .. }
            | Error::ConflictingRecord(_)
            | Error::Tree { .. }
            | Error::Protocol(_)
            | Error::Restic {
                command: "restore",
                exit: Exit::Failed | Exit::Incomplete,
                ..
            } => ErrorKind::Integrity,
            _ => ErrorKind::NativeFailure,
        };
        Self::new(kind, error.to_string())
            .with_fidelity_report(error.fidelity_report())
            .with_source(error)
    }
}

fn invalid() -> BackendError {
    BackendError::new(
        ErrorKind::Integrity,
        "invalid Restic recovery payload or checkpoint",
    )
}

fn forbidden() -> BackendError {
    BackendError::new(
        ErrorKind::Unauthorized,
        "Restic orphan is not owned by this operation",
    )
}

fn locator(id: &SnapshotId) -> Result<NativeLocator> {
    NativeLocator::parse(id.as_str()).ok_or_else(invalid)
}

fn decode(payload: &RecoveryPayload) -> Result<(SnapshotId, PublicationTokens)> {
    if payload.adapter() != "restic" || payload.version() != 1 {
        return Err(invalid());
    }
    let fields: Vec<_> = payload.text().split(' ').collect();
    let [id, complete, record] = fields.as_slice() else {
        return Err(invalid());
    };
    Ok((
        SnapshotId::parse(id).ok_or_else(invalid)?,
        PublicationTokens::parse(complete, record).ok_or_else(invalid)?,
    ))
}

fn restore_binding(payload: &RecoveryPayload) -> Result<SnapshotId> {
    if payload.adapter() != "restic" || payload.version() != 1 {
        return Err(invalid());
    }
    SnapshotId::parse(payload.text()).ok_or_else(invalid)
}

fn last(points: &[Checkpoint]) -> &str {
    points.last().map_or("intent", Checkpoint::name)
}

fn recorded_snapshot(points: &[Checkpoint], name: &str) -> Option<SnapshotId> {
    points
        .iter()
        .find(|point| point.name() == name)
        .and_then(|point| SnapshotId::parse(point.detail()))
}

fn validate(points: &[Checkpoint]) -> Result<()> {
    let mut previous = "intent";
    for point in points {
        let name = point.name();
        let valid = match (previous, name) {
            ("intent", "complete")
            | ("verified", "record")
            | ("intent" | "complete" | "verified" | "rejected-backup", "forget") => {
                SnapshotId::parse(point.detail()).is_some()
            }
            ("complete", "verified")
            | ("record", "indexed")
            | ("intent" | "verified", "rejected-backup") => point.detail() == "-",
            _ => false,
        };
        if !valid {
            return Err(invalid());
        }
        previous = name;
    }
    Ok(())
}

fn progress(journal: &mut dyn PublicationJournal, event: PublicationEvent<'_>) -> Result<()> {
    match event {
        PublicationEvent::WriteBoundary(point) => journal.boundary(point),
        PublicationEvent::Complete(id) if last(journal.checkpoints()) == "intent" => {
            journal.boundary("native-complete");
            journal.record("complete", id.as_str())?;
        }
        PublicationEvent::Verified if last(journal.checkpoints()) == "complete" => {
            journal.record("verified", "-")?;
        }
        PublicationEvent::Record(id) if last(journal.checkpoints()) == "verified" => {
            journal.boundary("native-record");
            journal.record("record", id.as_str())?;
        }
        PublicationEvent::Indexed if last(journal.checkpoints()) == "record" => {
            journal.boundary("native-index");
            journal.record("indexed", "-")?;
        }
        _ => {}
    }
    Ok(())
}

fn bound(state: &Path) -> Result<Option<SnapshotId>> {
    match fs::read_to_string(state.join("repository")) {
        Ok(value) => Ok(Some(
            value
                .strip_suffix('\n')
                .and_then(SnapshotId::parse)
                .ok_or_else(invalid)?,
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

impl Repository {
    fn scoped(&self, scope: Scope<'_>) -> Result<Self> {
        Ok(self.operation_scope(scope.work, scope.lock, &scope.state.join("published"))?)
    }

    fn bind_publication(
        scope: Scope<'_>,
        id: &SnapshotId,
        journal: &dyn PublicationJournal,
    ) -> Result<()> {
        let _lock = durable::lock(&scope.state.join("repository.lock"), true)?;
        match bound(scope.state)? {
            Some(existing) if existing == *id => Ok(()),
            Some(_) => Err(BackendError::new(
                ErrorKind::Unauthorized,
                "Restic publication repository binding changed",
            )),
            None => journal.replace_state(
                scope.state,
                "repository",
                "binding",
                format!("{}\n", id.as_str()).as_bytes(),
            ),
        }
    }
}

impl RepositoryBackend for &Repository {
    fn kind(&self) -> &'static str {
        "restic"
    }
    fn locator(&self) -> &OsStr {
        self.native_locator()
    }
    fn fingerprint(&self) -> Result<String> {
        Ok(self.repository_identity()?.value.as_str().to_owned())
    }

    fn capabilities(&self) -> BTreeSet<Capability> {
        use Capability::{
            CleanupOrphans, Inventory, ListRecords, Publish, Recover, ReportOrphans, Restore,
            Verify,
        };
        BTreeSet::from([
            Publish,
            Verify,
            Restore,
            ListRecords,
            Inventory,
            Recover,
            ReportOrphans,
            CleanupOrphans,
        ])
    }

    fn prepare_publish(&self) -> Result<RecoveryPayload> {
        let repository = self.fingerprint()?;
        let tokens = PublicationTokens::generate().map_err(|error| OperationError {
            error,
            restic_version: None,
        })?;
        let (complete, record) = tokens.as_pair();
        RecoveryPayload::parse(self.kind(), 1, &format!("{repository} {complete} {record}"))
            .ok_or_else(invalid)
    }

    fn publication_bindings(
        &self,
        payload: &RecoveryPayload,
    ) -> Result<(String, BTreeMap<RepositoryId, String>)> {
        let (repository, _) = decode(payload)?;
        Ok((repository.as_str().to_owned(), BTreeMap::new()))
    }

    fn publish(
        &self,
        scope: Scope<'_>,
        payload: &RecoveryPayload,
        capture: &SealedCapture,
        journal: &mut dyn PublicationJournal,
    ) -> Result<Publication> {
        capture.verify()?;
        let (repository, tokens) = decode(payload)?;
        validate(journal.checkpoints())?;
        Repository::bind_publication(scope, &repository, journal)?;
        let backend = self.scoped(scope)?;
        let complete = recorded_snapshot(journal.checkpoints(), "complete");
        let record = recorded_snapshot(journal.checkpoints(), "record");
        let result = backend.publish_transaction(
            &repository,
            &tokens,
            &capture.spool,
            (
                &capture.record,
                &capture.filesystem,
                capture.capture.as_ref(),
            ),
            (complete.as_ref(), record.as_ref()),
            |event| progress(journal, event).map_err(io::Error::other),
        );
        if let Err(error) = &result
            && matches!(
                error.error,
                Error::Restic {
                    command: "backup",
                    exit: Exit::Incomplete,
                    ..
                }
            )
        {
            journal.record("rejected-backup", "-")?;
        }
        let pair = result?.value;
        Ok(Publication {
            complete: locator(&pair.complete)?,
            record: locator(&pair.record)?,
        })
    }

    fn recover(
        &self,
        scope: Scope<'_>,
        pending: Pending<'_>,
        capture: &mut dyn FnMut() -> Result<SealedCapture>,
        mode: RecoveryMode,
        journal: &mut dyn PublicationJournal,
    ) -> Result<PublicationRecovery> {
        let (repository, tokens) = decode(pending.payload)?;
        validate(pending.checkpoints)?;
        if let Some(id) = recorded_snapshot(pending.checkpoints, "forget") {
            self.cleanup(scope, pending, &locator(&id)?, journal)?;
            return Ok(PublicationRecovery::OrphanRemoved(locator(&id)?));
        }
        let rejected = last(pending.checkpoints) == "rejected-backup";
        if rejected
            || (mode == RecoveryMode::ReportOrphans
                && recorded_snapshot(pending.checkpoints, "record").is_none())
        {
            let backend = self.scoped(scope)?;
            let key = pending.key;
            let pair = backend
                .transaction_snapshots(&repository, key.capture, key.dataset, &tokens)?
                .value;
            if rejected || pair.1.is_none() {
                let candidate = backend
                    .unpublished_candidate(&repository, key.capture, key.dataset, &tokens)?
                    .value;
                return Ok(match candidate {
                    Some(id) => PublicationRecovery::Orphan(locator(&id)?),
                    None if rejected => PublicationRecovery::Rejected,
                    None => PublicationRecovery::Pending,
                });
            }
        }
        RepositoryBackend::publish(self, scope, pending.payload, &capture()?, journal)?;
        Ok(PublicationRecovery::Completed)
    }

    fn cancellation_state(
        &self,
        scope: Scope<'_>,
        key: CaptureKey,
        pending: Option<Pending<'_>>,
    ) -> Result<CancellationState> {
        let backend = self.scoped(scope)?;
        let repository = self.fingerprint()?;
        let repository = SnapshotId::parse(&repository).ok_or_else(invalid)?;
        let (complete, record, indexed) = backend
            .publication_presence(&repository, key.capture)?
            .value;
        let mut orphan = None;
        if !(record || indexed)
            && let Some(pending) = pending
        {
            let (bound, tokens) = decode(pending.payload)?;
            validate(pending.checkpoints)?;
            if bound != repository {
                return Err(invalid());
            }
            let snapshot = backend
                .unpublished_candidate(&repository, key.capture, key.dataset, &tokens)?
                .value
                .or_else(|| recorded_snapshot(pending.checkpoints, "forget"));
            orphan = snapshot.as_ref().map(locator).transpose()?;
        }
        Ok(CancellationState {
            presence: PairPresence {
                complete,
                record: record || indexed,
            },
            orphan,
        })
    }

    fn cleanup(
        &self,
        scope: Scope<'_>,
        pending: Pending<'_>,
        native: &NativeLocator,
        journal: &mut dyn PublicationJournal,
    ) -> Result<()> {
        let (repository, tokens) = decode(pending.payload)?;
        validate(pending.checkpoints)?;
        let snapshot = SnapshotId::parse(native.as_str()).ok_or_else(forbidden)?;
        let backend = self.scoped(scope)?;
        let key = pending.key;
        if let Some(previous) = recorded_snapshot(pending.checkpoints, "forget") {
            if previous != snapshot {
                return Err(forbidden());
            }
        } else {
            let candidate = backend
                .unpublished_candidate(&repository, key.capture, key.dataset, &tokens)?
                .value;
            if candidate.as_ref() != Some(&snapshot) {
                return Err(forbidden());
            }
            journal.record("forget", snapshot.as_str())?;
        }
        backend.forget_owned_unpublished(
            &repository,
            key.capture,
            key.dataset,
            &tokens,
            &snapshot,
        )?;
        journal.boundary("native-forget");
        Ok(())
    }

    fn status(
        &self,
        scope: Scope<'_>,
        capture: CaptureId,
        pending: Option<Pending<'_>>,
    ) -> Result<PublicationStatus> {
        let Some(bound) = bound(scope.state)? else {
            return Ok(PublicationStatus::Failed);
        };
        let backend = self.scoped(scope)?;
        if let Some(pending) = pending {
            let (repository, tokens) = decode(pending.payload)?;
            validate(pending.checkpoints)?;
            let observed = backend
                .transaction_snapshots(&repository, capture, pending.key.dataset, &tokens)?
                .value;
            return Ok(if observed.0.is_some() || observed.1.is_some() {
                PublicationStatus::Partial
            } else {
                PublicationStatus::Failed
            });
        }
        let (complete, record, indexed) = backend.publication_presence(&bound, capture)?.value;
        Ok(match (complete, record, indexed) {
            (true, true, true) => PublicationStatus::Available,
            (true, _, _) | (_, true, _) => PublicationStatus::Partial,
            _ => PublicationStatus::Failed,
        })
    }

    fn records(&self, dataset: Option<DatasetId>) -> Result<Vec<CaptureRecord>> {
        Ok(self.list_records(dataset)?.value)
    }

    fn presence(&self, key: CaptureKey) -> Result<PairPresence> {
        let (complete, record) = self.capture_presence(key.dataset, key.capture)?.value;
        Ok(PairPresence { complete, record })
    }

    fn retrieve(
        &self,
        scope: Scope<'_>,
        binding: &RecoveryPayload,
        key: CaptureKey,
        native: &Path,
    ) -> Result<VerifiedCapture> {
        Ok(self
            .scoped(scope)?
            .retrieve_restore(&restore_binding(binding)?, key.capture, native)?
            .value)
    }

    fn verify_installed(
        &self,
        scope: Scope<'_>,
        binding: &RecoveryPayload,
        key: CaptureKey,
        destination: &Path,
        denied: &BTreeSet<EntryPath>,
    ) -> Result<Report> {
        Ok(self
            .scoped(scope)?
            .verify_restore_with_denied_devices(
                &restore_binding(binding)?,
                key.capture,
                destination,
                denied,
            )?
            .value)
    }

    fn restore_fingerprint(&self, payload: &RecoveryPayload) -> Result<String> {
        Ok(restore_binding(payload)?.as_str().to_owned())
    }

    fn prepare_restore(&self, key: CaptureKey) -> Result<RecoveryPayload> {
        // Retain the existing Restic check for a complete pair before intent.
        let repository = self.fingerprint()?;
        let record = self
            .operation(|| {
                let (_, copy, checked) = self.checked_capture(key.capture)?;
                dirt_backend::materialize::check_compatibility(&checked)
                    .map_err(Error::RestoreTree)?;
                Ok(copy.record)
            })?
            .value;
        if record.dataset() != key.dataset {
            return Err(invalid());
        }
        RecoveryPayload::parse(self.kind(), 1, &repository).ok_or_else(invalid)
    }
}
