use std::{
    collections::BTreeMap,
    fs,
    io::{self, Write},
    path::PathBuf,
};

use dirt_capture::PayloadSpool;
use dirt_core::identity::{CaptureId, RepositoryId};
use dirt_git::{Locators, Oid, PublicationEvent, Remote, Repository};
use dirt_platform::{RandomSource, durable, new_capture_id};

use super::{
    Capability, Error, Local, OperationId, PublicationStatus, RecoveryAction, RecoveryMode,
    checkpoint, ensure_private_dir,
    journal::{self, Intent, Journal, Operation, Phase, PublicationRecovery},
};

/// One Git repository and its independently tracked replication targets.
pub struct GitDestination<'a> {
    pub repository: &'a Repository,
    pub remotes: BTreeMap<RepositoryId, Remote>,
}

/// Verified locators from one registered publication backend.
#[derive(Debug)]
pub enum Publication {
    Restic(dirt_restic::Locators),
    Git(Locators),
}

/// Publication contract for a registered local destination.
pub trait PublicationBackend {
    /// Publishes one stored capture through the installation's transaction journal.
    ///
    /// # Errors
    /// Reports an unavailable destination, conflicting intent or failed publication.
    fn publish_for(
        &self,
        local: &Local<'_>,
        capture: CaptureId,
        destination: RepositoryId,
        random: &dyn RandomSource,
    ) -> Result<Publication, Error>;
}

impl PublicationBackend for dirt_restic::Repository {
    fn publish_for(
        &self,
        local: &Local<'_>,
        capture: CaptureId,
        destination: RepositoryId,
        random: &dyn RandomSource,
    ) -> Result<Publication, Error> {
        if !std::ptr::eq(self, local.backend(destination)?) {
            return Err(Error::DestinationBinding(destination));
        }
        Ok(Publication::Restic(local.publish(
            capture,
            destination,
            random,
        )?))
    }
}

impl PublicationBackend for GitDestination<'_> {
    fn publish_for(
        &self,
        local: &Local<'_>,
        capture: CaptureId,
        destination: RepositoryId,
        random: &dyn RandomSource,
    ) -> Result<Publication, Error> {
        if !std::ptr::eq(self, local.git_backend(destination)?) {
            return Err(Error::DestinationBinding(destination));
        }
        Ok(Publication::Git(local.publish_git(
            capture,
            destination,
            random,
        )?))
    }
}

impl GitDestination<'_> {
    /// Returns the registry binding fingerprint for this opened repository.
    #[must_use]
    pub fn repository_binding(&self) -> String {
        let (device, inode) = self.repository.identity();
        journal::checksum(format!("git {device} {inode}").as_bytes())
    }

    pub(super) fn intent(&self, destination: RepositoryId) -> Result<Intent, Error> {
        let repository = self.repository_binding();
        let remotes = self
            .remotes
            .iter()
            .map(|(&id, remote)| {
                let kind = if remote.is_direct()? {
                    "direct"
                } else {
                    "network"
                };
                let fingerprint = journal::checksum(
                    remote
                        .binding_with_git(self.repository.git_program())?
                        .as_encoded_bytes(),
                );
                Ok((id, format!("{kind}:{fingerprint}")))
            })
            .collect::<Result<_, Error>>()?;
        Ok(Intent::Publish {
            destination,
            recovery: PublicationRecovery::Git {
                repository,
                remotes,
            },
        })
    }

    fn check_binding(&self, op: &Operation, destination: RepositoryId) -> Result<(), Error> {
        let Intent::Publish {
            recovery:
                PublicationRecovery::Git {
                    repository,
                    remotes,
                },
            ..
        } = &op.intent
        else {
            return Err(Error::InvalidTransition(op.id));
        };
        if !matches!(self.intent(destination)?, Intent::Publish { recovery: PublicationRecovery::Git { repository: bound, remotes: configured }, .. }
            if &bound == repository && &configured == remotes)
        {
            return Err(Error::DestinationBinding(destination));
        }
        Ok(())
    }
}

impl Local<'_> {
    /// Publishes to a Git destination and verifies every configured replication.
    ///
    /// # Errors
    /// Returns a capture, binding, repository, transfer or journal error.
    pub fn publish_git(
        &self,
        capture: CaptureId,
        destination: RepositoryId,
        random: &dyn RandomSource,
    ) -> Result<Locators, Error> {
        let stored = self.read_capture(capture)?;
        let backend = self.git_backend(destination)?;
        let mut op = Operation::new(
            OperationId(new_capture_id(random)?),
            capture,
            stored.record.dataset(),
            backend.intent(destination)?,
        );
        let _lock = self.operation_lock(&op, true)?;
        self.begin_transfer(&op)?;
        self.publish_git_locked(&mut op)
    }

    pub(super) fn git_backend(
        &self,
        destination: RepositoryId,
    ) -> Result<&GitDestination<'_>, Error> {
        self.bindings
            .git
            .get(&destination)
            .ok_or(Error::BackendUnavailable(destination))
    }

    fn git_scope(&self, op: &Operation) -> Result<(RepositoryId, &GitDestination<'_>), Error> {
        let Intent::Publish {
            destination,
            recovery: PublicationRecovery::Git { .. },
        } = op.intent
        else {
            return Err(Error::InvalidTransition(op.id));
        };
        let backend = self.git_backend(destination)?;
        backend.check_binding(op, destination)?;
        Ok((destination, backend))
    }

    pub(super) fn publish_git_locked(&self, op: &mut Operation) -> Result<Locators, Error> {
        let (destination, backend) = self.git_scope(op)?;
        let stored = self.store.get_capture(op.capture)?;
        if stored.record.dataset() != op.dataset {
            return Err(Error::CaptureMismatch(op.capture));
        }
        let work = self.work(op.id);
        durable::remove_stage(&work)?;
        ensure_private_dir(&work)?;
        let spool = PayloadSpool::retained(self.store.payload_dir(op.capture));
        let known = op.git_complete().cloned();
        let pair = backend.repository.publish_transaction(
            &spool,
            (&stored.record, &stored.filesystem, stored.capture.as_ref()),
            &work,
            known.as_ref(),
            |event| self.git_progress(op, event).map_err(io::Error::other),
        )?;
        for (&remote_id, remote) in &backend.remotes {
            checkpoint("git-before-remote");
            let confirmed = backend.repository.push_transaction(
                op.dataset,
                op.capture,
                remote,
                &work,
                |point| {
                    checkpoint(point);
                    Ok(())
                },
            )?;
            if confirmed != pair {
                return Err(Error::CaptureMismatch(op.capture));
            }
            checkpoint("git-after-remote");
            if !op.pushed(remote_id) {
                let (phase, label) = if remote.is_direct()? {
                    (Phase::GitDirect(remote_id), "git-direct-written")
                } else {
                    (Phase::GitPushed(remote_id), "git-pushed")
                };
                self.advance(op, phase)?;
                checkpoint(&format!("{label}-{remote_id}"));
            }
        }
        if op.phase() != &Phase::Indexed {
            self.git_index(destination, op, &pair)?;
            self.advance(op, Phase::Indexed)?;
        } else if self.read_git_index(destination, op)? != Some(git_index_line(op, &pair)) {
            return Err(Error::DestinationBinding(destination));
        }
        durable::remove_stage(&work)?;
        self.advance(op, Phase::Done)?;
        Ok(pair)
    }

    fn git_progress(&self, op: &mut Operation, event: PublicationEvent<'_>) -> Result<(), Error> {
        let phase = match event {
            PublicationEvent::Boundary(point) => {
                checkpoint(point);
                return Ok(());
            }
            PublicationEvent::Complete(id) if op.phase() == &Phase::Intent => {
                checkpoint("git-native-complete");
                Phase::GitComplete(id.clone())
            }
            PublicationEvent::CaptureRef if matches!(op.phase(), Phase::GitComplete(_)) => {
                Phase::GitCaptureRef
            }
            PublicationEvent::Verified if op.phase() == &Phase::GitCaptureRef => Phase::Verified,
            PublicationEvent::RecordRef(id) if op.phase() == &Phase::Verified => {
                Phase::GitRecord(id.clone())
            }
            PublicationEvent::RecordRef(id) if op.git_record() != Some(id) => {
                return Err(Error::CaptureMismatch(op.capture));
            }
            _ => return Ok(()),
        };
        self.advance(op, phase)
    }

    fn git_index_path(&self, destination: RepositoryId) -> PathBuf {
        self.destination_state(destination).join("git-published")
    }

    fn git_index(
        &self,
        destination: RepositoryId,
        op: &Operation,
        pair: &Locators,
    ) -> Result<(), Error> {
        let root = self.git_index_path(destination);
        ensure_private_dir(&self.destination_state(destination))?;
        durable::sync_dir(&self.root.join("destinations"))?;
        ensure_private_dir(&root)?;
        durable::sync_dir(&self.destination_state(destination))?;
        journal::replace(&root, &op.capture.to_string(), "git-index", |file| {
            file.write_all(git_index_line(op, pair).as_bytes())
        })
    }

    fn read_git_index(
        &self,
        destination: RepositoryId,
        op: &Operation,
    ) -> Result<Option<String>, Error> {
        read_index(
            self.git_index_path(destination)
                .join(op.capture.to_string()),
        )
    }

    pub(super) fn recover_git(
        &self,
        op: &mut Operation,
        mode: RecoveryMode,
    ) -> Result<RecoveryAction, Error> {
        let (_, backend) = self.git_scope(op)?;
        if let Phase::GitDelete(oid) = op.phase().clone() {
            self.finish_git_delete(op, &oid)?;
            return Ok(RecoveryAction::GitOrphanDeleted(oid));
        }
        if mode == RecoveryMode::ReportOrphans && op.git_record().is_none() {
            let state = backend.repository.capture_refs(op.dataset, op.capture)?;
            if state.record.is_none() {
                return Ok(state.complete.map_or(
                    RecoveryAction::PublicationPending,
                    RecoveryAction::GitOrphan,
                ));
            }
        }
        self.publish_git_locked(op)?;
        Ok(RecoveryAction::PublicationCompleted)
    }

    /// Authorizes deletion of the specific unpublished ref for this operation.
    ///
    /// # Errors
    /// Rejects changed, published or unbound destinations and orphan candidates.
    pub fn delete_git_orphan(&self, operation: OperationId, oid: &Oid) -> Result<(), Error> {
        let op = self.find(operation)?;
        let _lock = self.operation_lock(&op, true)?;
        let mut op = self.find(operation)?;
        let (destination, backend) = self.git_scope(&op)?;
        if op.phase() == &Phase::Forgotten {
            return Ok(());
        }
        self.check_registration(
            &Journal::lock(&self.root)?,
            destination,
            Some(Capability::CleanupOrphans),
        )?;
        if op.phase() != &Phase::GitDelete(oid.clone()) {
            let state = backend.repository.capture_refs(op.dataset, op.capture)?;
            if state.record.is_some() || state.complete.as_ref() != Some(oid) {
                return Err(Error::NoOwnedOrphan(operation));
            }
            self.advance(&mut op, Phase::GitDelete(oid.clone()))?;
        }
        self.finish_git_delete(&mut op, oid)
    }

    fn finish_git_delete(&self, op: &mut Operation, oid: &Oid) -> Result<(), Error> {
        let (_, backend) = self.git_scope(op)?;
        let state = backend.repository.capture_refs(op.dataset, op.capture)?;
        if state.record.is_some() {
            return Err(Error::NoOwnedOrphan(op.id));
        }
        if state.complete.is_some() {
            backend
                .repository
                .delete_unpublished(op.dataset, op.capture, oid)?;
        }
        checkpoint("git-native-delete");
        durable::remove_stage(&self.work(op.id))?;
        self.advance(op, Phase::Forgotten)
    }

    pub(super) fn git_status(
        &self,
        capture: CaptureId,
        destination: RepositoryId,
        backend: &GitDestination<'_>,
    ) -> Result<PublicationStatus, Error> {
        let (dataset, expected) = {
            let log = Journal::lock(&self.root)?.read()?;
            let requested = backend.intent(destination)?;
            let pending = log.operations.values().find(|op| op.capture == capture && !op.phase().terminal()
                && matches!(op.intent, Intent::Publish { destination: id, recovery: PublicationRecovery::Git { .. } } if id == destination));
            if let Some(op) = pending {
                backend.check_binding(op, destination)?;
                (op.dataset, None)
            } else {
                let path = self.git_index_path(destination).join(capture.to_string());
                let Some(actual) = read_index(path)? else {
                    return Ok(PublicationStatus::Failed);
                };
                let fields: Vec<_> = actual.trim_end_matches('\n').split(' ').collect();
                let [dataset, binding, complete, record] = fields.as_slice() else {
                    return Err(Error::DestinationBinding(destination));
                };
                if *binding != intent_checksum(&requested) {
                    return Err(Error::DestinationBinding(destination));
                }
                let dataset = dataset
                    .parse()
                    .map_err(|_| Error::DestinationBinding(destination))?;
                let complete =
                    Oid::parse(complete).ok_or(Error::DestinationBinding(destination))?;
                let record = Oid::parse(record).ok_or(Error::DestinationBinding(destination))?;
                (dataset, Some(Locators { complete, record }))
            }
        };
        let actual = backend.repository.capture_refs(dataset, capture)?;
        if let Some(expected) = expected
            && actual.complete.as_ref() == Some(&expected.complete)
            && actual.record.as_ref() == Some(&expected.record)
        {
            return Ok(PublicationStatus::Available);
        }
        Ok(if actual.complete.is_some() || actual.record.is_some() {
            PublicationStatus::Partial
        } else {
            PublicationStatus::Failed
        })
    }
}

fn intent_checksum(intent: &Intent) -> String {
    journal::checksum(intent.fields().as_bytes())
}

fn git_index_line(op: &Operation, pair: &Locators) -> String {
    format!(
        "{} {} {} {}\n",
        op.dataset,
        intent_checksum(&op.intent),
        pair.complete.as_str(),
        pair.record.as_str()
    )
}

fn read_index(path: PathBuf) -> Result<Option<String>, Error> {
    match fs::read_to_string(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}
