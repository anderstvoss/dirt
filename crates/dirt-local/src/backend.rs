use std::{
    fs::File,
    io::Write as _,
    path::{Path, PathBuf},
};

use dirt_backend::{
    BackendError, CaptureKey, Checkpoint, ErrorKind, Pending, PublicationJournal,
    PublicationRecovery, Scope,
};
use dirt_core::{
    graph::CaptureRecord,
    identity::{CaptureId, DatasetId, RepositoryId},
};
use dirt_platform::{OsRandom, RandomSource, durable, new_capture_id};

use crate::{
    Capability, Error, Local, NativeLocator, OperationId, PairPresence, Publication,
    PublicationStatus, RecoveryAction, RecoveryMode, RepositoryBackend, checkpoint,
    ensure_private_dir,
    journal::{self, Intent, Journal, Operation, Phase},
};

struct Scratch<'a>(&'a Path);

impl Drop for Scratch<'_> {
    fn drop(&mut self) {
        let _ = durable::remove_stage(self.0);
    }
}

struct Progress<'a, 'b> {
    local: &'a Local<'b>,
    operation: &'a mut Operation,
    checkpoints: Vec<Checkpoint>,
}

fn coordinator_error(error: Error) -> BackendError {
    let kind = match &error {
        Error::Backend(error) => error.kind,
        Error::CaptureMismatch(_) | Error::Store(_) => ErrorKind::Integrity,
        _ => ErrorKind::NativeFailure,
    };
    BackendError::new(kind, error.to_string()).with_source(error)
}

impl PublicationJournal for Progress<'_, '_> {
    fn checkpoints(&self) -> &[Checkpoint] {
        &self.checkpoints
    }

    fn record(&mut self, name: &str, detail: &str) -> dirt_backend::Result<()> {
        let point = Checkpoint::parse(name, detail).ok_or_else(|| {
            BackendError::new(ErrorKind::Integrity, "invalid native checkpoint envelope")
        })?;
        self.local
            .advance(self.operation, Phase::Native(point.clone()))
            .map_err(coordinator_error)?;
        self.checkpoints.push(point);
        Ok(())
    }

    fn boundary(&self, name: &str) {
        checkpoint(name);
    }

    fn replace_state(
        &self,
        root: &Path,
        name: &str,
        boundary: &str,
        bytes: &[u8],
    ) -> dirt_backend::Result<()> {
        journal::replace(root, name, boundary, |file| file.write_all(bytes))
            .map_err(coordinator_error)
    }
}

impl Local<'_> {
    pub(super) fn repository_backend(
        &self,
        id: RepositoryId,
    ) -> Result<&dyn RepositoryBackend, Error> {
        self.bindings
            .get(&id)
            .map(Box::as_ref)
            .ok_or(Error::BackendUnavailable(id))
    }

    pub(super) fn destination_state(&self, id: RepositoryId) -> PathBuf {
        self.root.join("destinations").join(id.to_string())
    }

    pub(super) fn prepare_work(&self, id: OperationId) -> Result<PathBuf, Error> {
        let work = self.work(id);
        // The coordinator already holds the operation lock, including any
        // inherited copy held by a surviving native child.
        durable::remove_stage(&work)?;
        ensure_private_dir(&work)?;
        Ok(work)
    }

    /// Publishes to one explicitly selected repository.
    ///
    /// # Errors
    /// Returns a registration, backend, capture or transaction error.
    pub fn publish_to(
        &self,
        capture: CaptureId,
        destination: RepositoryId,
        random: &dyn RandomSource,
    ) -> Result<Publication, Error> {
        let dataset = self.store.get_record(capture)?.dataset();
        let key = CaptureKey { dataset, capture };
        let lock = self.capture_lock(dataset, true)?;
        let expected = self.capture_seal_for_publication(key)?;
        let input = self.publication_input(key, expected.as_ref())?;
        let backend = self.repository_backend(destination)?;
        let recovery = backend.prepare_publish()?;
        let mut op = Operation::new(
            OperationId(new_capture_id(random)?),
            capture,
            dataset,
            Intent::Publish {
                destination,
                recovery: recovery.clone(),
                seal: Some(input.expected.clone()),
            },
        );
        self.begin_transfer(&op)?;
        let state = self.destination_state(destination);
        ensure_private_dir(&state)?;
        let work = self.prepare_work(op.id)?;
        let scope = Scope {
            state: &state,
            work: &work,
            lock: Some(&lock),
        };
        let mut progress = Progress {
            local: self,
            operation: &mut op,
            checkpoints: Vec::new(),
        };
        let published = backend.publish(scope, &recovery, &input, &mut progress)?;
        durable::remove_stage(&work)?;
        self.advance(&mut op, Phase::Done)?;
        Ok(published)
    }

    pub(super) fn recover_publication(
        &self,
        op: &mut Operation,
        lock: &File,
        mode: RecoveryMode,
    ) -> Result<RecoveryAction, Error> {
        let Intent::Publish {
            destination,
            recovery,
            ..
        } = op.intent.clone()
        else {
            return Err(Error::InvalidTransition(op.id));
        };
        self.check_registration(
            &Journal::lock(&self.root)?,
            destination,
            Some(Capability::Recover),
        )?;
        let backend = self.repository_backend(destination)?;
        let state = self.destination_state(destination);
        ensure_private_dir(&state)?;
        let work = self.prepare_work(op.id)?;
        let scope = Scope {
            state: &state,
            work: &work,
            lock: Some(lock),
        };
        let key = CaptureKey {
            dataset: op.dataset,
            capture: op.capture,
        };
        let original = self.capture_seal_for_publication(key)?;
        let mut legacy_input = None;
        if op.seal().is_none() {
            let input = self.publication_input(key, original.as_ref())?;
            self.advance(op, Phase::PublicationBound(input.expected.clone()))?;
            legacy_input = Some(input);
        }
        let expected = op
            .seal()
            .cloned()
            .ok_or(Error::CaptureMismatch(op.capture))?;
        if original.is_some_and(|original| original != expected) {
            return Err(Error::CaptureMismatch(op.capture));
        }
        let checkpoints = op.native_checkpoints();
        let pending = Pending {
            key,
            payload: &recovery,
            checkpoints: &checkpoints,
        };
        let mut progress = Progress {
            local: self,
            operation: op,
            checkpoints: checkpoints.clone(),
        };
        let outcome = backend.recover(
            scope,
            pending,
            &mut || match legacy_input.take() {
                Some(input) => Ok(input),
                None => self
                    .publication_input(key, Some(&expected))
                    .map_err(coordinator_error),
            },
            mode,
            &mut progress,
        )?;
        durable::remove_stage(&work)?;
        let (phase, action) = match outcome {
            PublicationRecovery::Completed => (Phase::Done, RecoveryAction::PublicationCompleted),
            PublicationRecovery::Rejected => {
                (Phase::Cancelled, RecoveryAction::PublicationRejected)
            }
            PublicationRecovery::OrphanRemoved(id) => {
                (Phase::Forgotten, RecoveryAction::OrphanRemoved(id))
            }
            PublicationRecovery::Pending => return Ok(RecoveryAction::PublicationPending),
            PublicationRecovery::Orphan(id) => return Ok(RecoveryAction::Orphan(id)),
        };
        self.advance(op, phase)?;
        Ok(action)
    }

    /// Authorizes cleanup of the exact native orphan owned by this operation.
    ///
    /// # Errors
    /// Returns an error for an invalid operation, ownership or locator.
    pub fn cleanup_orphan(
        &self,
        operation: OperationId,
        locator: &NativeLocator,
    ) -> Result<(), Error> {
        let op = self.find(operation)?;
        let lock = self.operation_lock(&op, true)?;
        let mut op = self.find(operation)?;
        self.cleanup_publication(&mut op, &lock, locator)
    }

    pub(super) fn cleanup_publication(
        &self,
        op: &mut Operation,
        lock: &File,
        locator: &NativeLocator,
    ) -> Result<(), Error> {
        let operation = op.id;
        let Intent::Publish {
            destination,
            recovery,
            ..
        } = op.intent.clone()
        else {
            return Err(Error::InvalidTransition(operation));
        };
        if op.phase() == &Phase::Forgotten {
            return Ok(());
        }
        if op.phase().terminal() {
            return Err(Error::InvalidTransition(operation));
        }
        self.check_registration(
            &Journal::lock(&self.root)?,
            destination,
            Some(Capability::CleanupOrphans),
        )?;
        let backend = self.repository_backend(destination)?;
        let state = self.destination_state(destination);
        let work = self.prepare_work(op.id)?;
        let scope = Scope {
            state: &state,
            work: &work,
            lock: Some(lock),
        };
        let checkpoints = op.native_checkpoints();
        let key = CaptureKey {
            dataset: op.dataset,
            capture: op.capture,
        };
        let pending = Pending {
            key,
            payload: &recovery,
            checkpoints: &checkpoints,
        };
        let mut progress = Progress {
            local: self,
            operation: op,
            checkpoints: checkpoints.clone(),
        };
        backend.cleanup(scope, pending, locator, &mut progress)?;
        durable::remove_stage(&work)?;
        self.advance(op, Phase::Forgotten)
    }

    /// Reports native publication presence and the local completion state.
    ///
    /// # Errors
    /// Returns a binding, native inventory, or journal error.
    pub fn publication_status(
        &self,
        capture: CaptureId,
        destination: RepositoryId,
    ) -> Result<PublicationStatus, Error> {
        let journal = Journal::lock(&self.root)?;
        let state = self.destination_state(destination);
        let backend = match self.repository_backend(destination) {
            Ok(backend) => backend,
            Err(Error::BackendUnavailable(_))
                if journal.registry()?.is_none() && !state.try_exists()? =>
            {
                return Ok(PublicationStatus::Failed);
            }
            Err(error) => return Err(error),
        };
        self.check_registration(&journal, destination, Some(Capability::Inventory))?;
        let log = journal.read()?;
        let op = log.operations.values().find(|op| op.capture == capture && !op.phase().terminal()
            && matches!(&op.intent, Intent::Publish { destination: id, .. } if *id == destination));
        let points = op.map(Operation::native_checkpoints).unwrap_or_default();
        let pending = op.and_then(|op| match &op.intent {
            Intent::Publish { recovery, .. } => Some(Pending {
                key: CaptureKey {
                    dataset: op.dataset,
                    capture,
                },
                payload: recovery,
                checkpoints: &points,
            }),
            _ => None,
        });
        drop(journal);
        Ok(backend.status(
            Scope {
                state: &state,
                work: &self.root.join("work"),
                lock: None,
            },
            capture,
            pending,
        )?)
    }

    /// Lists verified record objects without requiring their complete objects.
    ///
    /// # Errors
    /// Returns a registration, capability, repository or record integrity error.
    pub fn repository_records(
        &self,
        id: RepositoryId,
        dataset: Option<DatasetId>,
    ) -> Result<Vec<CaptureRecord>, Error> {
        let journal = Journal::lock(&self.root)?;
        self.check_registration(&journal, id, Some(Capability::ListRecords))?;
        Ok(self.repository_backend(id)?.records(dataset)?)
    }

    /// Reports presence of each native pair member without verifying payloads.
    ///
    /// # Errors
    /// Returns a registration, capability or native inventory error.
    pub fn repository_presence(
        &self,
        id: RepositoryId,
        dataset: DatasetId,
        capture: CaptureId,
    ) -> Result<PairPresence, Error> {
        let journal = Journal::lock(&self.root)?;
        self.check_registration(&journal, id, Some(Capability::Inventory))?;
        Ok(self
            .repository_backend(id)?
            .presence(CaptureKey { dataset, capture })?)
    }

    /// Verifies a complete published capture, including all payload bytes.
    ///
    /// # Errors
    /// Returns a registration, capability, missing pair or integrity error.
    pub fn verify_repository_capture(
        &self,
        id: RepositoryId,
        dataset: DatasetId,
        capture: CaptureId,
    ) -> Result<(), Error> {
        self.check_registration(&Journal::lock(&self.root)?, id, Some(Capability::Verify))?;
        let path = self.work(OperationId(new_capture_id(&OsRandom)?));
        durable::private_dir(&path)?;
        let _scratch = Scratch(&path);
        let backend = self.repository_backend(id)?;
        let key = CaptureKey { dataset, capture };
        let binding = backend.prepare_verification()?;
        let state = self.destination_state(id);
        let scope = Scope {
            state: &state,
            work: &path,
            lock: None,
        };
        let (record, checked) = backend.retrieve(scope, &binding, key, &path.join("native"))?;
        if record.id() != capture || record.dataset() != dataset {
            return Err(Error::CaptureMismatch(capture));
        }
        self.bind_restore_objects(&record, &checked)?;
        Ok(())
    }
}
