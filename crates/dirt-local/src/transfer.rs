use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
};

use dirt_backend::{CaptureKey, CaptureSeal, Scope};
use dirt_capture::{
    level2,
    verify_tree::{self, Field, Report},
};
use dirt_core::identity::{CaptureId, DatasetId, RepositoryId};
use dirt_platform::{RandomSource, durable, new_capture_id};

use super::{
    Capability, Error, Local, OperationId, RecoveryAction, checkpoint,
    journal::{Intent, Journal, Operation, Phase},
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

        durable::private_dir(&stage)?;
        checkpoint("restore-mkdir");
        dirt_platform::set_xattr(&stage, STAGE_OWNER, id.to_string().as_bytes())?;
        durable::sync_dir(&stage)?;
        checkpoint("restore-reserved");
        let native = stage.join("native");
        let repository_state = self.destination_state(backend);
        let work = self.prepare_work(id)?;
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
        let report = level2::materialize_verified(
            &native.join("meta"),
            &native.join("data"),
            &record,
            &checked,
            &stage.join("data"),
            true,
        )?;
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
            if !path_exists(&stage.join("data"))? {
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
            let work = self.prepare_work(op.id)?;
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
                    adapter.retrieve(scope, &repository, key, &work.join("native"))?;
                if record.id() != op.capture
                    || record.dataset() != op.dataset
                    || CaptureSeal::new(&record, &checked.filesystem, checked.capture.as_ref())?
                        .digest()
                        != *expected
                {
                    return Err(Error::CaptureMismatch(op.capture));
                }
                let manifest = &checked.metadata.manifest;
                let mut report =
                    verify_tree::verify(&destination, manifest, &verify_tree::PlatformXattrs)?;
                report.report_denied_devices(manifest, denied);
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
