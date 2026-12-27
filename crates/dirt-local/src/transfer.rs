use std::{
    fs::{self, File},
    io,
    os::unix::fs::MetadataExt as _,
    path::{Path, PathBuf},
};

pub use dirt_backend::materialize::SparsePolicy;
use dirt_backend::verify_tree::{Field, Report};
use dirt_backend::{CaptureKey, CaptureSeal, Scope};
use dirt_core::{
    encoding::{decode_manifest, encode_manifest},
    identity::{CaptureId, DatasetId, RepositoryId},
    manifest::{Entry, EntryKind, EntryMetadata, EntryPath, ManifestBuilder, Ownership, Timestamp},
};
use dirt_platform::{Limit, RandomSource, durable, materialize::PinnedDirectory, new_capture_id};

use super::{
    Capability, Error, Local, OperationId, RecoveryAction, checkpoint,
    journal::{Intent, Journal, Operation, Phase, RootReplacement},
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
    /// Replace an empty directory and carry forward its root attributes.
    PreserveEmptyRoot,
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
        self.restore_with_allocation(
            dataset,
            capture,
            backend,
            destination,
            policy,
            SparsePolicy::Preserve,
            random,
        )
    }

    /// Restores with an explicit allocation policy, independent of destination replacement.
    ///
    /// # Errors
    /// Returns a destination, verification, backend or journal error.
    #[allow(clippy::too_many_arguments)]
    pub fn restore_with_allocation(
        &self,
        dataset: DatasetId,
        capture: CaptureId,
        backend: RepositoryId,
        destination: &Path,
        policy: RestorePolicy,
        sparse: SparsePolicy,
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
        self.restore_from(&mut op, policy, sparse)
    }

    fn restore_from(
        &self,
        op: &mut Operation,
        policy: RestorePolicy,
        sparse: SparsePolicy,
    ) -> Result<Report, Error> {
        let Intent::Restore {
            backend,
            destination,
            repository,
            ..
        } = op.intent.clone()
        else {
            return Err(Error::InvalidTransition(op.id));
        };
        let (id, capture, dataset) = (op.id, op.capture, op.dataset);
        let lock = self.operation_lock(op, true)?;
        let replace_empty = match policy {
            RestorePolicy::NoReplace => {
                require_absent(&destination)?;
                false
            }
            RestorePolicy::ReplaceEmpty | RestorePolicy::PreserveEmptyRoot => {
                destination_empty(&destination)?
            }
        };
        let preserved = if policy == RestorePolicy::PreserveEmptyRoot && replace_empty {
            Some(PreservedTarget::read(&destination)?)
        } else {
            None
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
        let report = dirt_backend::materialize::materialize_with_options(
            &native_metadata(&native),
            &native_data(&native),
            &record,
            &checked,
            &restore_output(&stage),
            true,
            dirt_backend::materialize::Options {
                preserved_root: preserved.as_ref().map(|target| &target.metadata),
                sparse,
            },
        )
        .map_err(|error| match error {
            dirt_backend::materialize::Error::Objects(error) => error.into(),
            dirt_backend::materialize::Error::Tree(failure) => Error::RestoreTree(failure),
        })?;
        let report = require_installable(report, preserved.is_some())?;
        durable::sync_dir(&stage)?;
        let denied = report
            .differences
            .iter()
            .filter_map(|diff| {
                (diff.field == Field::DeviceNotRestored).then_some(diff.path.clone())
            })
            .collect();
        let output = restore_output(&stage);
        let replacement = preserved
            .as_ref()
            .map(|target| target.replacement(&output))
            .transpose()?;
        self.advance(op, Phase::Materialized(denied, replacement.clone()))?;
        install_root(
            &output,
            &destination,
            replace_empty,
            preserved.as_ref().zip(replacement.as_ref()),
        )?;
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
        if detect_restore_move(op, &stage, &destination, owned)? {
            self.advance(op, Phase::Moved)?;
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
                let preserved = if let Some(replacement) = op.root_replacement() {
                    if directory_identity(&destination)? != Some(replacement.staged) {
                        return Err(Error::DestinationOccupied(destination));
                    }
                    Some(
                        decode_manifest(&replacement.manifest)
                            .map_err(|_| Error::InvalidTransition(op.id))?,
                    )
                } else {
                    None
                };
                let report = dirt_backend::materialize::verify_installed_with_root(
                    &destination,
                    &checked,
                    denied,
                    preserved
                        .as_ref()
                        .and_then(|manifest| manifest.root())
                        .map(|entry| &entry.metadata),
                )
                .map_err(Error::RestoreTree)?;
                require_installable(report, preserved.is_some())?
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

fn require_installable(report: Report, preserving: bool) -> Result<Report, Error> {
    if report.matches_except_denied_devices()
        && (!preserving
            || report.differences.iter().all(|difference| {
                !difference.path.is_root()
                    || matches!(
                        difference.field,
                        Field::PreservedRoot(_) | Field::ExtendedUnsupported { .. }
                    )
            }))
    {
        Ok(report)
    } else {
        Err(Error::RestoreDifference(Box::new(report)))
    }
}

struct PreservedTarget {
    pin: PinnedDirectory,
    metadata: EntryMetadata,
    stamp: fs::Metadata,
}

impl PreservedTarget {
    fn read(path: &Path) -> Result<Self, Error> {
        let pin = PinnedDirectory::open(path)?;
        let stamp = pin.stat()?;
        let attrs = pin.xattrs(path)?;
        if attrs
            .limits
            .iter()
            .any(|limit| matches!(limit, Limit::XattrsUnsupported { .. }))
        {
            return Err(
                io::Error::new(io::ErrorKind::Unsupported, "cannot preserve root xattrs").into(),
            );
        }
        let metadata = EntryMetadata {
            mode: Some(stamp.mode() & 0o7777),
            owner: Some(Ownership {
                uid: stamp.uid(),
                gid: stamp.gid(),
            }),
            mtime: Some(Timestamp {
                seconds: stamp.mtime(),
                nanoseconds: u32::try_from(stamp.mtime_nsec()).map_err(io::Error::other)?,
            }),
            xattrs: Some(attrs.attributes),
            ..EntryMetadata::default()
        };
        let target = Self {
            pin,
            metadata,
            stamp,
        };
        target.validate(path)?;
        Ok(target)
    }

    fn validate(&self, path: &Path) -> Result<(), Error> {
        let current = self.pin.stat()?;
        if self.pin.matches(path)?
            && self.pin.is_empty()?
            && (current.ctime(), current.ctime_nsec())
                == (self.stamp.ctime(), self.stamp.ctime_nsec())
        {
            Ok(())
        } else {
            Err(Error::DestinationOccupied(path.into()))
        }
    }

    fn replacement(&self, output: &Path) -> Result<RootReplacement, Error> {
        let staged =
            directory_identity(output)?.ok_or_else(|| Error::StagingOwnership(output.into()))?;
        let mut builder = ManifestBuilder::default();
        builder.push(Entry {
            path: EntryPath::root(),
            kind: EntryKind::Directory,
            metadata: self.metadata.clone(),
        });
        let manifest = builder.build().map_err(io::Error::other)?;
        Ok(RootReplacement {
            original: (self.stamp.dev(), self.stamp.ino()),
            staged,
            manifest: encode_manifest(&manifest).map_err(io::Error::other)?,
        })
    }
}

fn directory_identity(path: &Path) -> io::Result<Option<(u64, u64)>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => Ok(Some((metadata.dev(), metadata.ino()))),
        Ok(_) => Err(io::ErrorKind::NotADirectory.into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn detect_restore_move(
    op: &Operation,
    stage: &Path,
    destination: &Path,
    owned: bool,
) -> Result<bool, Error> {
    if !matches!(op.phase(), Phase::Materialized(..)) {
        return Ok(false);
    }
    if !owned {
        return Err(Error::StagingOwnership(stage.into()));
    }
    let output = restore_output(stage);
    let moved = if let Some(replacement) = op.root_replacement() {
        match directory_identity(&output) {
            Ok(Some(identity)) if identity == replacement.staged => false,
            _ => {
                complete_exchange(&output, destination, replacement)?;
                true
            }
        }
    } else {
        // Only installation consumes a verified output. Rollback journals
        // RestoreAborting before it removes staging.
        !path_exists(&output)?
    };
    if moved {
        sync_move(stage, destination)?;
    }
    Ok(moved)
}

fn install_root(
    output: &Path,
    destination: &Path,
    replace_empty: bool,
    preservation: Option<(&PreservedTarget, &RootReplacement)>,
) -> Result<(), Error> {
    if let Some((target, replacement)) = preservation {
        target.validate(destination)?;
        durable::exchange(output, destination)?;
        checkpoint("restore-rename");
        complete_exchange(output, destination, replacement)?;
    } else {
        if replace_empty {
            // Rename refuses nonempty directories, symlinks and files.
            destination_empty(destination)?;
            fs::rename(output, destination)?;
        } else {
            durable::rename_new(output, destination)?;
        }
        checkpoint("restore-rename");
    }
    Ok(())
}

fn complete_exchange(
    output: &Path,
    destination: &Path,
    replacement: &RootReplacement,
) -> Result<(), Error> {
    if directory_identity(destination)? != Some(replacement.staged) {
        return Err(Error::DestinationOccupied(destination.into()));
    }
    match directory_identity(output) {
        Ok(None) => Ok(()),
        Ok(Some(identity)) if identity == replacement.original => {
            let remove_if_unchanged = || -> Result<(), Error> {
                let previous = PreservedTarget::read(output)?;
                let expected = decode_manifest(&replacement.manifest).map_err(io::Error::other)?;
                if expected
                    .root()
                    .is_none_or(|entry| entry.metadata != previous.metadata)
                {
                    return Err(Error::DestinationOccupied(destination.into()));
                }
                previous.validate(output)?;
                fs::remove_dir(output)?;
                Ok(())
            };
            if let Err(error) = remove_if_unchanged() {
                durable::exchange(output, destination)?;
                return Err(error);
            }
            Ok(())
        }
        _ => {
            durable::exchange(output, destination)?;
            Err(Error::DestinationOccupied(destination.into()))
        }
    }
}
