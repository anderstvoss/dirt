use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
};

use dirt_backend::verify_tree::{Field, Report};
use dirt_backend::{CaptureKey, CaptureSeal, Scope};
use dirt_core::identity::{CaptureId, DatasetId, RepositoryId};
use dirt_platform::{RandomSource, durable, new_capture_id};

use super::{
    Capability, Error, Local, OperationId, RecoveryAction, checkpoint,
    journal::{Intent, Journal, Operation, Phase},
    staging::{
        clean_restore_stage, native_data, native_download, native_metadata, path_exists,
        reserve_restore, restore_output, stage_owned, stage_path, sync_move,
    },
};

/// Whether installation may atomically replace an empty destination directory.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum RestorePolicy {
    #[default]
    NoReplace,
    ReplaceEmpty,
}

impl Local<'_> {
    pub(super) fn begin_transfer(&self, op: &Operation) -> Result<(), Error> {
        let journal = Journal::lock(&self.root)?;
        match op.intent {
            Intent::Publish {
                destination,
                ref recovery,
                ..
            } => {
                self.check_registration(&journal, destination, Some(Capability::Publish))?;
                let (_, replicas) = self
                    .repository_backend(destination)?
                    .publication_bindings(recovery)?;
                if journal.registry()?.is_some() && !replicas.is_empty() {
                    return Err(Error::DestinationBinding(destination));
                }
            }
            Intent::Restore { backend, .. } => {
                self.check_registration(&journal, backend, Some(Capability::Restore))?;
            }
            Intent::Capture { .. } => return Err(Error::InvalidTransition(op.id)),
        }
        if let Some(other) = journal.read()?.operations.values().find(|other| {
            !other.phase().terminal()
                && match (&op.intent, &other.intent) {
                    (
                        Intent::Publish { destination, .. },
                        Intent::Publish {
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

    /// Retrieves verified objects from the named repository and atomically
    /// installs a staged tree under the given destination policy.
    ///
    /// # Errors
    /// Returns a destination, verification, backend or journal error.
    pub fn restore_from_repository(
        &self,
        dataset: DatasetId,
        capture: CaptureId,
        backend: RepositoryId,
        destination: &Path,
        policy: RestorePolicy,
        random: &dyn RandomSource,
    ) -> Result<Report, Error> {
        let destination = destination_path(destination)?;
        if policy == RestorePolicy::NoReplace {
            require_absent(&destination)?;
        } else {
            destination_empty(&destination)?;
        }
        self.check_registration(
            &Journal::lock(&self.root)?,
            backend,
            Some(Capability::Restore),
        )?;
        let key = CaptureKey { dataset, capture };
        let repository = self.repository_backend(backend)?.prepare_restore(key)?;
        let mut op = Operation::new(
            OperationId(new_capture_id(random)?),
            capture,
            dataset,
            Intent::Restore {
                replace_empty: false,
                destination,
                repository,
                backend,
            },
        );
        self.restore_from(&mut op, policy)
    }

    fn restore_from(&self, op: &mut Operation, policy: RestorePolicy) -> Result<Report, Error> {
        let Intent::Restore {
            backend,
            destination,
            ..
        } = op.intent.clone()
        else {
            return Err(Error::InvalidTransition(op.id));
        };
        let Intent::Restore { repository, .. } = &op.intent else {
            return Err(Error::InvalidTransition(op.id));
        };
        let repository = repository.clone();
        let (id, capture, dataset) = (op.id, op.capture, op.dataset);
        let lock = self.operation_lock(op, true)?;
        let replace_empty = match policy {
            RestorePolicy::NoReplace => {
                require_absent(&destination)?;
                false
            }
            RestorePolicy::ReplaceEmpty => destination_empty(&destination)?,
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
        self.begin_transfer(op)?;

        reserve_restore(&stage, id)?;
        let native = native_download(&stage);
        let repository_state = self.destination_state(backend);
        let work = self.staging.prepare(id)?;
        let scope = Scope {
            state: &repository_state,
            work: &work,
            lock: Some(&lock),
        };
        let (record, checked) = self.repository_backend(backend)?.retrieve(
            scope,
            &repository,
            CaptureKey { dataset, capture },
            &native,
        )?;
        if record.id() != capture || record.dataset() != dataset {
            return Err(Error::CaptureMismatch(capture));
        }
        let native_seal = self.bind_restore_objects(&record, &checked)?;
        checkpoint("restored");
        self.advance(op, Phase::RestoreSealed(native_seal))?;
        let report = dirt_backend::materialize::materialize_verified(
            &native_metadata(&native),
            &native_data(&native),
            &record,
            &checked,
            &restore_output(&stage),
            true,
        )
        .map_err(|error| match error {
            dirt_backend::materialize::Error::Objects(error) => error.into(),
            dirt_backend::materialize::Error::Tree(failure) => Error::RestoreTree(failure),
        })?;
        if !report.matches_except_denied_devices() {
            return Err(Error::RestoreDifference(Box::new(report)));
        }
        durable::sync_dir(&stage)?;
        let denied = report
            .differences
            .iter()
            .filter_map(|diff| {
                (diff.field == Field::DeviceNotRestored).then_some(diff.path.clone())
            })
            .collect();
        self.advance(op, Phase::Materialized(denied))?;
        let output = restore_output(&stage);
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
        self.advance(op, Phase::Moved)?;
        self.finish_restore(op, &stage)?;
        Ok(report)
    }

    pub(super) fn recover_restore(
        &self,
        op: &mut Operation,
        lock: &File,
    ) -> Result<RecoveryAction, Error> {
        let Intent::Restore {
            destination,
            backend,
            repository,
            ..
        } = op.intent.clone()
        else {
            return Err(Error::InvalidTransition(op.id));
        };
        let adapter = self.repository_backend(backend)?;
        let binding = adapter.restore_fingerprint(&repository)?;
        let stage = stage_path(&destination, op.id)?;
        let owned = stage_owned(&stage, op.id)?;
        if matches!(op.phase(), Phase::Materialized(_)) {
            // Only the installation rename can consume a verified output.
            // Rollback records RestoreAborting before it removes any staging.
            if !owned {
                return Err(Error::StagingOwnership(stage));
            }
            if !path_exists(&restore_output(&stage))? {
                sync_move(&stage, &destination)?;
                self.advance(op, Phase::Moved)?;
            }
        }
        if op.phase() == &Phase::Moved {
            self.check_registration(
                &Journal::lock(&self.root)?,
                backend,
                Some(Capability::Recover),
            )?;
            if adapter.fingerprint()? != binding {
                return Err(Error::DestinationBinding(backend));
            }
            let repository_state = self.destination_state(backend);
            let work = self.staging.prepare(op.id)?;
            let scope = Scope {
                state: &repository_state,
                work: &work,
                lock: Some(lock),
            };
            let denied = op.denied_devices().ok_or(Error::InvalidTransition(op.id))?;
            let key = CaptureKey {
                dataset: op.dataset,
                capture: op.capture,
            };
            let report = if let Some(expected) = op.seal() {
                let (record, checked) =
                    adapter.retrieve(scope, &repository, key, &native_download(&work))?;
                if record.id() != op.capture
                    || record.dataset() != op.dataset
                    || CaptureSeal::new(&record, &checked.filesystem, checked.capture.as_ref())?
                        .digest()
                        != *expected
                {
                    return Err(Error::CaptureMismatch(op.capture));
                }
                let report =
                    dirt_backend::materialize::verify_installed(&destination, &checked, denied)
                        .map_err(Error::RestoreTree)?;
                if !report.matches_except_denied_devices() {
                    return Err(Error::RestoreDifference(Box::new(report)));
                }
                report
            } else {
                adapter.verify_installed(scope, &repository, key, &destination, denied)?
            };
            self.finish_restore(op, &stage)?;
            Ok(RecoveryAction::RestoreCompleted(report))
        } else {
            if op.phase() != &Phase::RestoreAborting {
                self.advance(op, Phase::RestoreAborting)?;
            }
            clean_restore_stage(&stage, op.id)?;
            self.staging.remove(op.id)?;
            self.advance(op, Phase::Cancelled)?;
            Ok(RecoveryAction::RestoreCancelled)
        }
    }

    fn finish_restore(&self, op: &mut Operation, stage: &Path) -> Result<(), Error> {
        clean_restore_stage(stage, op.id)?;
        self.staging.remove(op.id)?;
        checkpoint("restore-clean");
        self.advance(op, Phase::Done)
    }
}

pub(super) fn destination_path(destination: &Path) -> Result<PathBuf, Error> {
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

pub(super) fn require_absent(destination: &Path) -> Result<(), Error> {
    if path_exists(destination)? {
        return Err(Error::DestinationOccupied(destination.into()));
    }
    Ok(())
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
