use std::{
    fs::{self, File},
    io::{self, Write as _},
    path::{Path, PathBuf},
};

use dirt_capture::{PayloadSpool, verify_tree::Report};
use dirt_core::identity::{CaptureId, RepositoryId};
use dirt_platform::{RandomSource, durable, new_capture_id};
use dirt_restic::{Locators, PublicationEvent, PublicationTokens, Repository, SnapshotId};

use crate::{
    Capability, Error, Local, OperationId, PublicationStatus, RecoveryAction, RecoveryMode,
    RestorePolicy, checkpoint, ensure_private_dir,
    journal::{Intent, Journal, Operation, Phase, PublicationRecovery},
    transfer::{destination_path, require_absent},
};

impl Local<'_> {
    /// Publishes a complete local capture independently to one destination.
    ///
    /// # Errors
    /// Returns an error on unavailable data, a pending transaction, backend
    /// or journal failure.
    pub fn publish(
        &self,
        capture: CaptureId,
        destination: RepositoryId,
        random: &dyn RandomSource,
    ) -> Result<Locators, Error> {
        let stored = self.store.get_capture(capture)?;
        self.verify_capture_payload(&stored)?;
        let backend = self.backend(destination)?;
        let repository = backend.repository_identity()?.value;
        let tokens =
            PublicationTokens::generate().map_err(|error| dirt_restic::OperationError {
                restic_version: None,
                error,
            })?;
        let id = OperationId(new_capture_id(random)?);
        let mut op = Operation::new(
            id,
            capture,
            stored.record.dataset(),
            Intent::Publish {
                destination,
                recovery: PublicationRecovery::Restic { repository, tokens },
            },
        );
        let lock = self.operation_lock(&op, true)?;
        if let Intent::Publish {
            recovery: PublicationRecovery::Restic { repository, .. },
            ..
        } = &op.intent
        {
            self.bind_destination(destination, repository)?;
        }
        self.begin_transfer(&op)?;
        self.publish_locked(&mut op, &lock)
    }

    pub(super) fn scope(
        &self,
        id: OperationId,
        destination: RepositoryId,
        lock: &File,
    ) -> Result<Repository, Error> {
        let work = self.work(id);
        // A previous child holding the inherited lock has exited by this point.
        durable::remove_stage(&work)?;
        ensure_private_dir(&work)?;
        Ok(self.backend(destination)?.operation_scope(
            &work,
            Some(lock),
            &self.index_path(destination),
        )?)
    }

    pub(super) fn destination_state(&self, id: RepositoryId) -> PathBuf {
        self.root.join("destinations").join(id.to_string())
    }

    fn index_path(&self, id: RepositoryId) -> PathBuf {
        self.destination_state(id).join("published")
    }

    pub(super) fn bound_repository(&self, id: RepositoryId) -> Result<Option<SnapshotId>, Error> {
        match fs::read_to_string(self.destination_state(id).join("repository")) {
            Ok(value) => Ok(Some(
                value
                    .strip_suffix('\n')
                    .and_then(SnapshotId::parse)
                    .ok_or(Error::DestinationBinding(id))?,
            )),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    fn bind_destination(&self, id: RepositoryId, repository: &SnapshotId) -> Result<(), Error> {
        let journal = Journal::lock(&self.root)?;
        self.check_registration(&journal, id, Some(Capability::Publish))?;
        match self.bound_repository(id)? {
            Some(bound) if &bound == repository => return Ok(()),
            Some(_) => return Err(Error::DestinationBinding(id)),
            None => {}
        }
        let dest = self.destination_state(id);
        ensure_private_dir(&dest)?;
        super::journal::replace(&dest, "repository", "binding", |file| {
            writeln!(file, "{}", repository.as_str())
        })
    }

    fn publish_locked(&self, op: &mut Operation, lock: &File) -> Result<Locators, Error> {
        let Intent::Publish {
            destination,
            recovery: PublicationRecovery::Restic { repository, tokens },
        } = op.intent.clone()
        else {
            return Err(Error::InvalidTransition(op.id));
        };
        let backend = self.scope(op.id, destination, lock)?;
        let stored = self.store.get_capture(op.capture)?;
        if stored.record.dataset() != op.dataset {
            return Err(Error::CaptureMismatch(op.capture));
        }
        let spool = PayloadSpool::retained(self.store.payload_dir(op.capture));
        let (complete, record) = op.snapshots();
        let (complete, record) = (complete.cloned(), record.cloned());
        let result = backend.publish_transaction(
            &repository,
            &tokens,
            &spool,
            (&stored.record, &stored.filesystem, stored.capture.as_ref()),
            (complete.as_ref(), record.as_ref()),
            |event| {
                self.publication_progress(op, event)
                    .map_err(io::Error::other)
            },
        );
        let result = match result {
            Err(error)
                if matches!(
                    error.error,
                    dirt_restic::Error::Restic {
                        command: "backup",
                        exit: dirt_restic::Exit::Incomplete,
                        ..
                    }
                ) =>
            {
                self.advance(op, Phase::RejectedBackup)?;
                return Err(error.into());
            }
            result => result?,
        };
        durable::remove_stage(&self.work(op.id))?;
        self.advance(op, Phase::Done)?;
        Ok(result.value)
    }

    fn publication_progress(
        &self,
        op: &mut Operation,
        event: PublicationEvent<'_>,
    ) -> Result<(), Error> {
        let phase = match event {
            PublicationEvent::WriteBoundary(point) => {
                checkpoint(point);
                return Ok(());
            }
            PublicationEvent::Complete(id) if op.phase() == &Phase::Intent => {
                checkpoint("native-complete");
                Phase::Complete(id.clone())
            }
            PublicationEvent::Verified if matches!(op.phase(), Phase::Complete(_)) => {
                Phase::Verified
            }
            PublicationEvent::Record(id) if op.phase() == &Phase::Verified => {
                checkpoint("native-record");
                Phase::Record(id.clone())
            }
            PublicationEvent::Indexed if matches!(op.phase(), Phase::Record(_)) => {
                checkpoint("native-index");
                Phase::Indexed
            }
            _ => return Ok(()),
        };
        self.advance(op, phase)
    }

    pub(super) fn recover_publish(
        &self,
        op: &mut Operation,
        lock: &File,
        mode: RecoveryMode,
    ) -> Result<RecoveryAction, Error> {
        let Intent::Publish {
            destination,
            recovery: PublicationRecovery::Restic { repository, tokens },
        } = op.intent.clone()
        else {
            return Err(Error::InvalidTransition(op.id));
        };
        if let Phase::Forget(snapshot) = op.phase().clone() {
            self.finish_forget(op, lock, &snapshot)?;
            return Ok(RecoveryAction::OrphanForgotten(snapshot));
        }
        let rejected = op.phase() == &Phase::RejectedBackup;
        if rejected || (mode == RecoveryMode::ReportOrphans && op.snapshots().1.is_none()) {
            let backend = self.scope(op.id, destination, lock)?;
            let pair = backend
                .transaction_snapshots(&repository, op.capture, op.dataset, &tokens)?
                .value;
            if rejected || pair.1.is_none() {
                let candidate = backend
                    .unpublished_candidate(&repository, op.capture, op.dataset, &tokens)?
                    .value;
                durable::remove_stage(&self.work(op.id))?;
                if rejected && candidate.is_none() {
                    self.advance(op, Phase::Cancelled)?;
                    return Ok(RecoveryAction::PublicationRejected);
                }
                return Ok(
                    candidate.map_or(RecoveryAction::PublicationPending, RecoveryAction::Orphan)
                );
            }
        }
        self.publish_locked(op, lock)?;
        Ok(RecoveryAction::PublicationCompleted)
    }

    /// Authorizes forgetting one specific unpublished snapshot from this intent.
    /// Recovery can finish the same authorized forget if interrupted.
    ///
    /// # Errors
    /// Returns a typed error if ownership, target, or orphan status is invalid.
    pub fn forget_unpublished(
        &self,
        operation: OperationId,
        snapshot: &SnapshotId,
    ) -> Result<(), Error> {
        let op = self.find(operation)?;
        let lock = self.operation_lock(&op, true)?;
        let mut op = self.find(operation)?;
        let Intent::Publish {
            destination,
            recovery: PublicationRecovery::Restic { repository, tokens },
        } = &op.intent
        else {
            return Err(Error::InvalidTransition(op.id));
        };
        if op.phase() == &Phase::Forgotten {
            return Ok(());
        }
        self.check_registration(
            &Journal::lock(&self.root)?,
            *destination,
            Some(Capability::CleanupOrphans),
        )?;
        if op.phase() != &Phase::Forget(snapshot.clone()) {
            let backend = self.scope(op.id, *destination, &lock)?;
            let candidate = backend
                .unpublished_candidate(repository, op.capture, op.dataset, tokens)?
                .value;
            if candidate.as_ref() != Some(snapshot) {
                return Err(Error::NoOwnedOrphan(op.id));
            }
            self.advance(&mut op, Phase::Forget(snapshot.clone()))?;
        }
        self.finish_forget(&mut op, &lock, snapshot)
    }

    fn finish_forget(
        &self,
        op: &mut Operation,
        lock: &File,
        snapshot: &SnapshotId,
    ) -> Result<(), Error> {
        let Intent::Publish {
            destination,
            recovery: PublicationRecovery::Restic { repository, tokens },
        } = &op.intent
        else {
            return Err(Error::InvalidTransition(op.id));
        };
        let backend = self.scope(op.id, *destination, lock)?;
        backend.forget_owned_unpublished(repository, op.capture, op.dataset, tokens, snapshot)?;
        checkpoint("native-forget");
        durable::remove_stage(&self.work(op.id))?;
        self.advance(op, Phase::Forgotten)
    }

    pub(super) fn restic_status(
        &self,
        capture: CaptureId,
        destination: RepositoryId,
    ) -> Result<PublicationStatus, Error> {
        let Some(bound) = self.bound_repository(destination)? else {
            return Ok(PublicationStatus::Failed);
        };
        let backend = self.backend(destination)?.operation_scope(
            &self.root.join("work"),
            None,
            &self.index_path(destination),
        )?;
        let log = Journal::lock(&self.root)?.read()?;
        let pending = log.operations.values().find(|op| {
            op.capture == capture
                && !op.phase().terminal()
                && matches!(op.intent, Intent::Publish { destination: id, .. } if id == destination)
        });
        if let Some(op) = pending {
            let Intent::Publish {
                recovery: PublicationRecovery::Restic { repository, tokens },
                ..
            } = &op.intent
            else {
                return Err(Error::InvalidTransition(op.id));
            };
            let observed = backend
                .transaction_snapshots(repository, capture, op.dataset, tokens)?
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

    /// Restores to an explicit absent destination.
    ///
    /// # Errors
    /// Returns a destination, verification, backend or journal error.
    pub fn restore(
        &self,
        capture: CaptureId,
        backend: RepositoryId,
        destination: &Path,
        random: &dyn RandomSource,
    ) -> Result<Report, Error> {
        let destination = destination_path(destination)?;
        require_absent(&destination)?;
        self.check_registration(
            &Journal::lock(&self.root)?,
            backend,
            Some(Capability::Restore),
        )?;
        let repo = self.backend(backend)?;
        let dataset = repo.read_metadata(capture)?.value.0.dataset();
        self.restore_from_repository(
            dataset,
            capture,
            backend,
            &destination,
            RestorePolicy::NoReplace,
            random,
        )
    }

    pub(super) fn backend(&self, id: RepositoryId) -> Result<&Repository, Error> {
        self.bindings
            .restic
            .get(&id)
            .copied()
            .ok_or(Error::BackendUnavailable(id))
    }
}
