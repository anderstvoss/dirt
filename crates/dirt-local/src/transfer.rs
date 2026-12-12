use std::{
    fs::{self, File},
    io::{self, Write as _},
    path::{Path, PathBuf},
};

use dirt_capture::PayloadSpool;
use dirt_core::identity::{CaptureId, DatasetId, RepositoryId};
use dirt_platform::{RandomSource, durable, new_capture_id};
use dirt_restic::{Repository, SnapshotId};

use super::{
    Error, Local, OperationId, PublicationStatus, RecoveryAction, RecoveryMode, checkpoint,
    ensure_private_dir,
    journal::{Intent, Journal, Operation, Phase, RestoreRepository},
};
use dirt_restic::{Locators, PublicationEvent, PublicationTokens, tree::Report};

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
                repository,
                tokens,
            },
        );
        let lock = self.operation_lock(&op, true)?;
        if let Intent::Publish { repository, .. } = &op.intent {
            self.bind_destination(destination, repository)?;
        }
        self.begin_transfer(&op)?;
        self.publish_locked(&mut op, &lock)
    }

    pub(super) fn begin_transfer(&self, op: &Operation) -> Result<(), Error> {
        let journal = Journal::lock(&self.root)?;
        if let Some(other) = journal.read()?.operations.values().find(|other| {
            !other.phase().terminal()
                && match (&op.intent, &other.intent) {
                    (
                        Intent::Publish { destination, .. }
                        | Intent::GitPublish { destination, .. },
                        Intent::Publish {
                            destination: pending,
                            ..
                        }
                        | Intent::GitPublish {
                            destination: pending,
                            ..
                        },
                    ) => destination == pending && other.capture == op.capture,
                    (
                        Intent::Restore { destination, .. },
                        Intent::Restore {
                            destination: pending,
                            ..
                        },
                    ) => destination == pending,
                    _ => false,
                }
        }) {
            return Err(Error::PendingOperation(other.id));
        }
        journal.begin(op)
    }

    fn scope(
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

    fn bound_repository(&self, id: RepositoryId) -> Result<Option<SnapshotId>, Error> {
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
        let _journal = Journal::lock(&self.root)?;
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
            repository,
            tokens,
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
            repository,
            tokens,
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
            repository,
            tokens,
        } = &op.intent
        else {
            return Err(Error::InvalidTransition(op.id));
        };
        if op.phase() == &Phase::Forgotten {
            return Ok(());
        }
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
            repository,
            tokens,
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

    /// Reads an independent publication status. The completed journal phase
    /// gates availability while a transaction is in flight.
    ///
    /// # Errors
    /// Returns a journal, bound backend, inventory or corruption error.
    pub fn publication_status(
        &self,
        capture: CaptureId,
        destination: RepositoryId,
    ) -> Result<PublicationStatus, Error> {
        if let Some(backend) = self.git_backends.get(&destination) {
            return self.git_status(capture, destination, backend);
        }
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
                repository, tokens, ..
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

    /// Restores into a private sibling stage and atomically installs the verified
    /// tree at an absent or empty destination.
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
        let repo = self.backend(backend)?;
        let repository = repo.repository_identity()?.value;
        let dataset = repo.read_metadata(capture)?.value.0.dataset();
        self.restore_from(
            dataset,
            capture,
            backend,
            RestoreRepository::Restic(repository),
            destination,
            random,
        )
    }

    /// Restores a verified Git capture to an explicit, absent destination.
    /// Device creation denials are returned in the verification report.
    ///
    /// # Errors
    /// Returns a destination, verification, backend or journal error.
    pub fn restore_git(
        &self,
        dataset: DatasetId,
        capture: CaptureId,
        backend: RepositoryId,
        destination: &Path,
        random: &dyn RandomSource,
    ) -> Result<Report, Error> {
        let destination = destination_path(destination)?;
        let binding = self.git_backend(backend)?.repository_binding();
        self.restore_from(
            dataset,
            capture,
            backend,
            RestoreRepository::Git(binding),
            destination,
            random,
        )
    }

    fn restore_from(
        &self,
        dataset: DatasetId,
        capture: CaptureId,
        backend: RepositoryId,
        repository: RestoreRepository,
        destination: PathBuf,
        random: &dyn RandomSource,
    ) -> Result<Report, Error> {
        let id = OperationId(new_capture_id(random)?);
        let mut op = Operation::new(
            id,
            capture,
            dataset,
            Intent::Restore {
                replace_empty: false,
                destination: destination.clone(),
                repository: repository.clone(),
                backend,
            },
        );
        let lock = self.operation_lock(&op, true)?;
        let replace_empty = match &repository {
            RestoreRepository::Restic(_) => destination_empty(&destination)?,
            RestoreRepository::Git(_) if path_exists(&destination)? => {
                return Err(Error::DestinationOccupied(destination));
            }
            RestoreRepository::Git(_) => false,
        };
        if let Intent::Restore {
            replace_empty: replace,
            ..
        } = &mut op.intent
        {
            *replace = replace_empty;
        }
        let stage = stage_path(&destination, id)?;
        if path_exists(&stage)? {
            return Err(Error::StagingOwnership(stage));
        }
        self.begin_transfer(&op)?;

        durable::private_dir(&stage)?;
        checkpoint("restore-mkdir");
        dirt_platform::set_xattr(&stage, STAGE_OWNER, id.to_string().as_bytes())?;
        durable::sync_dir(&stage)?;
        checkpoint("restore-reserved");
        let retrieved = || {
            self.advance(&mut op, Phase::Restored)
                .map_err(io::Error::other)
        };
        let report = match repository {
            RestoreRepository::Restic(repository) => {
                self.scope(id, backend, &lock)?
                    .stage_restore(&repository, capture, &stage, retrieved)?
                    .value
            }
            RestoreRepository::Git(_) => {
                let report = self
                    .git_backend(backend)?
                    .repository
                    .stage_restore(dataset, capture, &stage, retrieved)?;
                if !report.matches_except_denied_devices() {
                    return Err(dirt_git::Error::RestoreDifference(Box::new(report)).into());
                }
                report
            }
        };
        durable::sync_dir(&stage)?;
        let denied = report
            .differences
            .iter()
            .filter_map(|diff| {
                (diff.field == dirt_restic::tree::Field::DeviceNotRestored)
                    .then_some(diff.path.clone())
            })
            .collect();
        self.advance(&mut op, Phase::Materialized(denied))?;
        let output = stage.join("data");
        if replace_empty {
            // Linux directory rename refuses nonempty directories, symlinks
            // and files even if an unrelated writer races the check.
            destination_empty(&destination)?;
            fs::rename(output, &destination)?;
        } else {
            durable::rename_new(&output, &destination)?;
        }
        checkpoint("restore-rename");
        sync_move(&stage, &destination)?;
        self.advance(&mut op, Phase::Moved)?;
        self.finish_restore(&mut op, &stage)?;
        Ok(report)
    }

    pub(super) fn recover_restore(
        &self,
        op: &mut Operation,
        lock: &File,
    ) -> Result<RecoveryAction, Error> {
        let Intent::Restore {
            destination,
            repository,
            backend,
            ..
        } = op.intent.clone()
        else {
            return Err(Error::InvalidTransition(op.id));
        };
        let stage = stage_path(&destination, op.id)?;
        let owned = stage_owned(&stage, op.id)?;
        if matches!(op.phase(), Phase::Materialized(_)) {
            // Only the installation rename can consume a verified output.
            // Rollback records RestoreAborting before it removes any staging.
            if !owned {
                return Err(Error::StagingOwnership(stage));
            }
            if !path_exists(&stage.join("data"))? {
                sync_move(&stage, &destination)?;
                self.advance(op, Phase::Moved)?;
            }
        }
        if op.phase() == &Phase::Moved {
            let denied = op.denied_devices().ok_or(Error::InvalidTransition(op.id))?;
            let report = match repository {
                RestoreRepository::Restic(repository) => {
                    self.scope(op.id, backend, lock)?
                        .verify_restore_with_denied_devices(
                            &repository,
                            op.capture,
                            &destination,
                            denied,
                        )?
                        .value
                }
                RestoreRepository::Git(binding) => {
                    let git = self.git_backend(backend)?;
                    if git.repository_binding() != binding {
                        return Err(Error::DestinationBinding(backend));
                    }
                    let work = self.work(op.id);
                    durable::remove_stage(&work)?;
                    durable::private_dir(&work)?;
                    git.repository.verify_restore_with_denied_devices(
                        op.dataset,
                        op.capture,
                        &destination,
                        &work.join("native"),
                        denied,
                    )?
                }
            };
            self.finish_restore(op, &stage)?;
            Ok(RecoveryAction::RestoreCompleted(report))
        } else {
            if op.phase() != &Phase::RestoreAborting {
                self.advance(op, Phase::RestoreAborting)?;
            }
            clean_restore_stage(&stage, op.id)?;
            durable::remove_stage(&self.work(op.id))?;
            self.advance(op, Phase::Cancelled)?;
            Ok(RecoveryAction::RestoreCancelled)
        }
    }

    fn finish_restore(&self, op: &mut Operation, stage: &Path) -> Result<(), Error> {
        clean_restore_stage(stage, op.id)?;
        durable::remove_stage(&self.work(op.id))?;
        checkpoint("restore-clean");
        self.advance(op, Phase::Done)
    }
}

fn destination_path(destination: &Path) -> Result<PathBuf, Error> {
    let path = std::env::current_dir()?.join(destination);
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?
        .canonicalize()?;
    Ok(parent.join(name))
}

fn destination_empty(destination: &Path) -> Result<bool, Error> {
    match fs::symlink_metadata(destination) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
        Ok(meta) if meta.is_dir() && fs::read_dir(destination)?.next().transpose()?.is_none() => {
            Ok(true)
        }
        Ok(_) => Err(Error::DestinationOccupied(destination.into())),
    }
}

fn stage_path(destination: &Path, id: OperationId) -> io::Result<PathBuf> {
    let stage = destination
        .parent()
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?
        .join(format!(".dirt-stage-{id}"));
    if stage == destination {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(stage)
}

fn path_exists(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn stage_owned(path: &Path, id: OperationId) -> Result<bool, Error> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => return Err(Error::StagingOwnership(path.into())),
    }
    let attrs = dirt_platform::read_xattrs(path)?;
    match attrs.attributes.get(STAGE_OWNER) {
        Some(owner) if owner == id.to_string().as_bytes() => Ok(true),
        None if fs::read_dir(path)?.next().transpose()?.is_none() => Ok(false),
        _ => Err(Error::StagingOwnership(path.into())),
    }
}

const STAGE_OWNER: &[u8] = b"user.dirt.stage";

fn clean_restore_stage(path: &Path, id: OperationId) -> Result<(), Error> {
    if stage_owned(path, id)? {
        durable::remove_stage(path)?;
    } else if path_exists(path)? {
        // The staging name was reserved at intent only after checking it did
        // not exist. An interruption before marking can leave an empty mkdir.
        // The kernel refuses to remove any entry containing data.
        fs::remove_dir(path)?;
        durable::sync_dir(
            path.parent()
                .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?,
        )?;
    }
    Ok(())
}

fn sync_move(stage: &Path, destination: &Path) -> io::Result<()> {
    durable::sync_dir(
        destination
            .parent()
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?,
    )?;
    durable::sync_dir(stage)
}

#[cfg(test)]
mod tests {
    use super::{OperationId, Path, io, stage_path};

    #[test]
    fn staging_name_cannot_alias_the_destination() {
        let id: OperationId = "00000000-0000-4000-8000-000000000001".parse().unwrap();
        let name = format!(".dirt-stage-{id}");
        let target = Path::new("/").join(name);
        assert_eq!(
            stage_path(&target, id).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }
}
