use std::{collections::BTreeMap, fs::File, path::Path};

use dirt_capture::{level2::CheckedParts, verify_tree::Report};
use dirt_core::{
    graph::CaptureRecord,
    identity::{CaptureId, DatasetId, RepositoryId},
};
use dirt_platform::{OsRandom, RandomSource, durable, new_capture_id};

use crate::{
    Capability, Error, GitDestination, Local, OperationId, Publication, PublicationBackend,
    PublicationStatus, RecoveryAction, RecoveryMode, RecoveryReport, Registration,
    journal::{Journal, Operation, RestoreRepository},
};

/// Native presence of the two members of a logical capture. Presence can
/// change independently of the result of content verification.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PairPresence {
    pub complete: bool,
    pub record: bool,
}

struct Scratch<'a>(&'a Path);

impl Drop for Scratch<'_> {
    fn drop(&mut self) {
        let _ = durable::remove_stage(self.0);
    }
}

pub(crate) struct Bindings<'a> {
    pub(super) restic: BTreeMap<RepositoryId, &'a dirt_restic::Repository>,
    pub(super) git: BTreeMap<RepositoryId, GitDestination<'a>>,
}

impl Bindings<'_> {
    pub(super) fn ids(&self) -> impl Iterator<Item = RepositoryId> + '_ {
        self.restic.keys().chain(self.git.keys()).copied()
    }
}

pub(crate) trait RepositoryBackend: PublicationBackend {
    fn validate_registration(&self, entry: &Registration) -> Result<(), Error>;

    fn restore_binding(&self) -> Result<RestoreRepository, Error>;

    fn retrieve(
        &self,
        local: &Local<'_>,
        op: &Operation,
        lock: &File,
        native: &Path,
    ) -> Result<(CaptureRecord, CheckedParts), Error>;

    fn verify_installed(
        &self,
        local: &Local<'_>,
        op: &Operation,
        lock: &File,
    ) -> Result<Report, Error>;

    fn recover_publication(
        &self,
        local: &Local<'_>,
        op: &mut Operation,
        lock: &File,
        mode: RecoveryMode,
    ) -> Result<RecoveryAction, Error>;

    fn status(
        &self,
        local: &Local<'_>,
        capture: CaptureId,
        id: RepositoryId,
    ) -> Result<PublicationStatus, Error>;

    fn authorize_cleanup(
        &self,
        local: &Local<'_>,
        operation: OperationId,
        native_locator: &str,
    ) -> Result<(), Error>;

    fn records(&self, dataset: Option<DatasetId>) -> Result<Vec<CaptureRecord>, Error>;

    fn presence(&self, dataset: DatasetId, capture: CaptureId) -> Result<PairPresence, Error>;

    fn verify(&self, dataset: DatasetId, capture: CaptureId, work: &Path) -> Result<(), Error>;
}

impl<'a> Local<'a> {
    /// Opens or initializes state under an existing parent and runs recovery.
    ///
    /// # Errors
    /// Returns a typed state, journal or catalog error. Per-operation failures
    /// appear in the recovery report.
    pub fn open(
        root: &Path,
        backends: BTreeMap<RepositoryId, &'a dirt_restic::Repository>,
        mode: RecoveryMode,
    ) -> Result<(Self, RecoveryReport), Error> {
        Self::open_with_git(root, backends, BTreeMap::new(), mode)
    }

    /// Opens local state with Restic and Git publication destinations.
    ///
    /// # Errors
    /// Returns a state, configuration, journal or catalog error.
    pub fn open_with_git(
        root: &Path,
        backends: BTreeMap<RepositoryId, &'a dirt_restic::Repository>,
        git_backends: BTreeMap<RepositoryId, GitDestination<'a>>,
        mode: RecoveryMode,
    ) -> Result<(Self, RecoveryReport), Error> {
        if let Some(duplicate) = git_backends.keys().find(|id| backends.contains_key(id)) {
            return Err(Error::DestinationBinding(*duplicate));
        }
        Self::open_bindings(
            root,
            Bindings {
                restic: backends,
                git: git_backends,
            },
            mode,
        )
    }
}

impl Local<'_> {
    pub(super) fn repository_backend(
        &self,
        id: RepositoryId,
    ) -> Result<&dyn RepositoryBackend, Error> {
        match self.bindings.git.get(&id) {
            Some(git) => Ok(git),
            None => Ok(self.backend(id)?),
        }
    }

    /// Authorizes cleanup of one reported native orphan from one operation.
    ///
    /// # Errors
    /// Returns an error if the locator is no longer an eligible owned orphan.
    pub fn cleanup_orphan(
        &self,
        operation: OperationId,
        native_locator: &str,
    ) -> Result<(), Error> {
        let op = self.find(operation)?;
        let crate::journal::Intent::Publish { destination, .. } = op.intent else {
            return Err(Error::InvalidTransition(operation));
        };
        self.repository_backend(destination)?
            .authorize_cleanup(self, operation, native_locator)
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
        self.repository_backend(id)?.records(dataset)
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
        self.repository_backend(id)?.presence(dataset, capture)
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
        let journal = Journal::lock(&self.root)?;
        self.check_registration(&journal, id, Some(Capability::Verify))?;
        let path = self.work(OperationId(new_capture_id(&OsRandom)?));
        durable::private_dir(&path)?;
        let _scratch = Scratch(&path);
        self.repository_backend(id)?
            .verify(dataset, capture, &path.join("native"))
    }

    /// Publishes to one explicitly selected repository.
    ///
    /// # Errors
    /// Returns a typed registration, backend, capture or transaction error.
    pub fn publish_to(
        &self,
        capture: CaptureId,
        destination: RepositoryId,
        random: &dyn RandomSource,
    ) -> Result<Publication, Error> {
        self.repository_backend(destination)?
            .publish_for(self, capture, destination, random)
    }
}

impl RepositoryBackend for GitDestination<'_> {
    fn validate_registration(&self, entry: &Registration) -> Result<(), Error> {
        use std::os::unix::fs::MetadataExt as _;
        let metadata = std::fs::symlink_metadata(self.repository.path())?;
        if !metadata.is_dir()
            || (metadata.dev(), metadata.ino()) != self.repository.identity()
            || entry.backend != crate::BackendKind::Git
            || self.repository.path().as_os_str() != entry.locator.as_os_str()
            || self.repository_binding() != entry.fingerprint
        {
            return Err(Error::DestinationBinding(entry.id));
        }
        Ok(())
    }

    fn restore_binding(&self) -> Result<RestoreRepository, Error> {
        Ok(RestoreRepository::Git(self.repository_binding()))
    }

    fn retrieve(
        &self,
        _local: &Local<'_>,
        op: &Operation,
        _lock: &File,
        native: &Path,
    ) -> Result<(CaptureRecord, CheckedParts), Error> {
        self.check_restore_binding(op)?;
        Ok(self
            .repository
            .retrieve_restore(op.dataset, op.capture, native)?)
    }

    fn verify_installed(
        &self,
        local: &Local<'_>,
        op: &Operation,
        _lock: &File,
    ) -> Result<Report, Error> {
        let destination = self.check_restore_binding(op)?;
        let denied = op.denied_devices().ok_or(Error::InvalidTransition(op.id))?;
        let work = local.work(op.id);
        durable::remove_stage(&work)?;
        durable::private_dir(&work)?;
        Ok(self.repository.verify_restore_with_denied_devices(
            op.dataset,
            op.capture,
            destination,
            &work.join("native"),
            denied,
        )?)
    }

    fn recover_publication(
        &self,
        local: &Local<'_>,
        op: &mut Operation,
        _lock: &File,
        mode: RecoveryMode,
    ) -> Result<RecoveryAction, Error> {
        local.recover_git(op, mode)
    }

    fn status(
        &self,
        local: &Local<'_>,
        capture: CaptureId,
        id: RepositoryId,
    ) -> Result<PublicationStatus, Error> {
        local.git_status(capture, id, self)
    }

    fn authorize_cleanup(
        &self,
        local: &Local<'_>,
        operation: OperationId,
        native_locator: &str,
    ) -> Result<(), Error> {
        let oid = dirt_git::Oid::parse(native_locator).ok_or(Error::NoOwnedOrphan(operation))?;
        local.delete_git_orphan(operation, &oid)
    }

    fn records(&self, dataset: Option<DatasetId>) -> Result<Vec<CaptureRecord>, Error> {
        Ok(self.repository.list_records(dataset)?)
    }

    fn presence(&self, dataset: DatasetId, capture: CaptureId) -> Result<PairPresence, Error> {
        let refs = self.repository.capture_refs(dataset, capture)?;
        Ok(PairPresence {
            complete: refs.complete.is_some(),
            record: refs.record.is_some(),
        })
    }

    fn verify(&self, dataset: DatasetId, capture: CaptureId, work: &Path) -> Result<(), Error> {
        self.repository.retrieve_restore(dataset, capture, work)?;
        Ok(())
    }
}

impl GitDestination<'_> {
    fn check_restore_binding<'a>(&self, op: &'a Operation) -> Result<&'a Path, Error> {
        let crate::journal::Intent::Restore {
            backend,
            repository,
            destination,
            ..
        } = &op.intent
        else {
            return Err(Error::InvalidTransition(op.id));
        };
        if !matches!(repository, RestoreRepository::Git(binding) if *binding == self.repository_binding())
        {
            return Err(Error::DestinationBinding(*backend));
        }
        Ok(destination)
    }
}

impl RepositoryBackend for dirt_restic::Repository {
    fn validate_registration(&self, entry: &Registration) -> Result<(), Error> {
        if entry.backend != crate::BackendKind::Restic
            || self.native_locator() != entry.locator.as_os_str()
            || self.repository_identity()?.value.as_str() != entry.fingerprint
        {
            return Err(Error::DestinationBinding(entry.id));
        }
        Ok(())
    }

    fn restore_binding(&self) -> Result<RestoreRepository, Error> {
        Ok(RestoreRepository::Restic(self.repository_identity()?.value))
    }

    fn retrieve(
        &self,
        local: &Local<'_>,
        op: &Operation,
        lock: &File,
        native: &Path,
    ) -> Result<(CaptureRecord, CheckedParts), Error> {
        let (backend, binding, _) = restic_restore(op)?;
        Ok(local
            .scope(op.id, backend, lock)?
            .retrieve_restore(binding, op.capture, native)?
            .value)
    }

    fn verify_installed(
        &self,
        local: &Local<'_>,
        op: &Operation,
        lock: &File,
    ) -> Result<Report, Error> {
        let (backend, binding, destination) = restic_restore(op)?;
        let denied = op.denied_devices().ok_or(Error::InvalidTransition(op.id))?;
        Ok(local
            .scope(op.id, backend, lock)?
            .verify_restore_with_denied_devices(binding, op.capture, destination, denied)?
            .value)
    }

    fn recover_publication(
        &self,
        local: &Local<'_>,
        op: &mut Operation,
        lock: &File,
        mode: RecoveryMode,
    ) -> Result<RecoveryAction, Error> {
        local.recover_publish(op, lock, mode)
    }

    fn status(
        &self,
        local: &Local<'_>,
        capture: CaptureId,
        id: RepositoryId,
    ) -> Result<PublicationStatus, Error> {
        local.restic_status(capture, id)
    }

    fn authorize_cleanup(
        &self,
        local: &Local<'_>,
        operation: OperationId,
        native_locator: &str,
    ) -> Result<(), Error> {
        let id = dirt_restic::SnapshotId::parse(native_locator)
            .ok_or(Error::NoOwnedOrphan(operation))?;
        local.forget_unpublished(operation, &id)
    }

    fn records(&self, dataset: Option<DatasetId>) -> Result<Vec<CaptureRecord>, Error> {
        Ok(self.list_records(dataset)?.value)
    }

    fn presence(&self, dataset: DatasetId, capture: CaptureId) -> Result<PairPresence, Error> {
        let (complete, record) = self.capture_presence(dataset, capture)?.value;
        Ok(PairPresence { complete, record })
    }

    fn verify(&self, dataset: DatasetId, capture: CaptureId, work: &Path) -> Result<(), Error> {
        let id = self.repository_identity()?.value;
        let (record, _) = self.retrieve_restore(&id, capture, work)?.value;
        if dataset != record.dataset() {
            return Err(Error::CaptureMismatch(capture));
        }
        Ok(())
    }
}

fn restic_restore(
    op: &Operation,
) -> Result<(RepositoryId, &dirt_restic::SnapshotId, &Path), Error> {
    let crate::journal::Intent::Restore {
        backend,
        repository,
        destination,
        ..
    } = &op.intent
    else {
        return Err(Error::InvalidTransition(op.id));
    };
    let RestoreRepository::Restic(binding) = repository else {
        return Err(Error::DestinationBinding(*backend));
    };
    Ok((*backend, binding, destination))
}
