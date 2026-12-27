//! Recoverable publication using the existing level-2 native host and tag fields.

use std::{fs, io, path::Path};

use dirt_backend::PayloadSpool;
use dirt_core::{
    capture::validate_capture,
    encoding::encode_record,
    graph::CaptureRecord,
    identity::{CaptureId, DatasetId},
    part::Part,
};

use super::{
    Cli, Error, Locators, RecordCopy, Repository, ResultOf, Snapshot, SnapshotId, check_published,
    compare_record, index, json, namespace, restic, restore_error, snapshots_by_role, tree::Report,
    valid_tags,
};

/// Independently random host tokens reserved before running either backup.
#[derive(Clone, Debug)]
pub struct PublicationTokens {
    complete: String,
    record: String,
}

impl PublicationTokens {
    /// Generates the two tokens.
    ///
    /// # Errors
    /// Fails if random bytes are unavailable.
    pub fn generate() -> Result<Self, Error> {
        Ok(Self {
            complete: namespace::host_token()?,
            record: namespace::host_token()?,
        })
    }

    /// Parses the exact tokens read from local intent.
    #[must_use]
    pub fn parse(complete: &str, record: &str) -> Option<Self> {
        (complete != record && namespace::valid_host(complete) && namespace::valid_host(record))
            .then(|| Self {
                complete: complete.into(),
                record: record.into(),
            })
    }

    #[must_use]
    pub fn as_pair(&self) -> (&str, &str) {
        (&self.complete, &self.record)
    }
}

/// Milestones observed in order under the publication index lock.
#[derive(Clone, Copy)]
pub enum PublicationEvent<'a> {
    Complete(&'a SnapshotId),
    Verified,
    Record(&'a SnapshotId),
    Indexed,
    WriteBoundary(&'static str),
}

impl Repository {
    /// Uses caller-owned scratch and passes the held operation lock to native
    /// subprocesses. Keep the lock file named throughout the operation.
    ///
    /// # Errors
    /// Returns an error if the scratch path or lock descriptor is invalid.
    pub fn operation_scope(
        &self,
        scratch: &Path,
        lock: Option<&fs::File>,
        published_index: &Path,
    ) -> io::Result<Self> {
        Ok(Self {
            published_index: self.cli.workdir.join(published_index),
            cli: Cli {
                program: self.cli.program.clone(),
                location: self.cli.location.clone(),
                password: self.cli.password.clone(),
                workdir: self.cli.workdir.clone(),
                scratch: scratch.canonicalize()?,
                cache: self.cli.cache.clone(),
                mount: self.cli.mount.clone(),
                operation_lock: lock.map(fs::File::try_clone).transpose()?,
            },
        })
    }

    /// Reads the native repository identity for local intent binding.
    ///
    /// # Errors
    /// Returns an error on repository access or an invalid config.
    pub fn repository_identity(&self) -> ResultOf<SnapshotId> {
        self.operation(|| self.read_identity())
    }

    fn read_identity(&self) -> Result<SnapshotId, Error> {
        let bytes = self.cli.run("cat", ["config"])?;
        restic::json(&bytes, "repository config")?
            .get("id")
            .and_then(json::Value::text)
            .and_then(SnapshotId::parse)
            .ok_or(Error::Protocol("repository identity"))
    }

    fn require_identity(&self, expected: &SnapshotId) -> Result<(), Error> {
        if &self.read_identity()? != expected {
            return Err(Error::Protocol("repository identity changed"));
        }
        Ok(())
    }

    /// Finds this operation's complete snapshot by its exact tag set and host.
    ///
    /// # Errors
    /// Returns an error on repository mismatch, ambiguity or inventory failure.
    pub fn unpublished_candidate(
        &self,
        repository: &SnapshotId,
        id: CaptureId,
        dataset: DatasetId,
        tokens: &PublicationTokens,
    ) -> ResultOf<Option<SnapshotId>> {
        self.operation(|| {
            let _lock = index::lock(&self.published_index)?;
            self.require_identity(repository)?;
            let inventory = self.inventory()?;
            let (_, markers) = snapshots_by_role(&inventory, id);
            if !markers.is_empty() || index::read(&self.published_index)?.contains(&id) {
                return Ok(None);
            }
            owned(&inventory, id, dataset, "complete", &tokens.complete)
        })
    }

    /// Looks up the complete and promoted record snapshots reserved by an intent.
    ///
    /// # Errors
    /// Returns a repository or inventory error.
    pub fn transaction_snapshots(
        &self,
        repository: &SnapshotId,
        id: CaptureId,
        dataset: DatasetId,
        tokens: &PublicationTokens,
    ) -> ResultOf<(Option<SnapshotId>, Option<SnapshotId>)> {
        self.operation(|| {
            let _lock = index::lock(&self.published_index)?;
            self.require_identity(repository)?;
            let inventory = self.inventory()?;
            Ok((
                owned(&inventory, id, dataset, "complete", &tokens.complete)?,
                owned(&inventory, id, dataset, "record", &tokens.record)?,
            ))
        })
    }

    /// Forgets only this intent's unpublished snapshot. The caller authorizes
    /// this exact ID. An already absent ID is accepted for recovery after forget.
    ///
    /// # Errors
    /// Returns an error if the snapshot is foreign, published, or repository
    /// access fails.
    pub fn forget_owned_unpublished(
        &self,
        repository: &SnapshotId,
        id: CaptureId,
        dataset: DatasetId,
        tokens: &PublicationTokens,
        snapshot: &SnapshotId,
    ) -> ResultOf<()> {
        self.operation(|| {
            let _lock = index::lock(&self.published_index)?;
            self.require_identity(repository)?;
            let inventory = self.inventory()?;
            let (_, markers) = snapshots_by_role(&inventory, id);
            if !markers.is_empty() || index::read(&self.published_index)?.contains(&id) {
                return Err(Error::CleanupRefused(snapshot.clone()));
            }
            let target = owned(&inventory, id, dataset, "complete", &tokens.complete)?;
            if target.as_ref() == Some(snapshot) {
                // This marker is unpublished and belongs to the same journal
                // intent. Remove it before the complete snapshot so an
                // interruption leaves the same authorization available.
                if let Some(pending) =
                    owned(&inventory, id, dataset, "pending-record", &tokens.record)?
                {
                    self.cli.forget(&pending)?;
                }
                self.cli.forget(snapshot)
            } else if target.is_none()
                && !self
                    .cli
                    .snapshots(&[])?
                    .iter()
                    .any(|item| &item.id == snapshot)
            {
                Ok(())
            } else {
                Err(Error::CleanupRefused(snapshot.clone()))
            }
        })
    }

    /// Continues a publication with the same tokens, checking owned snapshots
    /// before reusing them. The callback must record milestones durably.
    ///
    /// # Errors
    /// Returns a repository, loss detection, verification or callback error.
    #[allow(clippy::too_many_arguments)]
    pub fn publish_transaction(
        &self,
        repository: &SnapshotId,
        tokens: &PublicationTokens,
        spool: &PayloadSpool,
        objects: (&CaptureRecord, &Part, Option<&Part>),
        expected: (Option<&SnapshotId>, Option<&SnapshotId>),
        mut advance: impl FnMut(PublicationEvent<'_>) -> io::Result<()>,
    ) -> ResultOf<Locators> {
        self.operation(|| {
            let _lock = index::lock(&self.published_index)?;
            self.require_identity(repository)?;
            let (record, filesystem, capture) = objects;
            let id = record.id();
            let dataset = record.dataset();
            let metadata = validate_capture(record, filesystem, capture)?;
            let bytes = encode_record(record)?;
            let copy = RecordCopy {
                record: record.clone(),
                bytes: bytes.as_bytes().to_vec(),
            };
            let inventory = self.inventory()?;
            let mut published = index::read(&self.published_index)?;
            check_published(&published, &inventory)?;
            let (_, markers) = snapshots_by_role(&inventory, id);
            for marker in markers {
                compare_record(&marker.id, &copy, &self.checked_record(marker)?)?;
            }
            let complete = owned(&inventory, id, dataset, "complete", &tokens.complete)?;
            require_snapshot(expected.0, complete.as_ref())?;
            let marker = owned(&inventory, id, dataset, "record", &tokens.record)?;
            require_snapshot(expected.1, marker.as_ref())?;
            let complete = match complete {
                Some(snapshot) => snapshot,
                None => self.write_complete(
                    spool,
                    record,
                    filesystem,
                    capture,
                    &metadata,
                    &tokens.complete,
                )?,
            };
            advance(PublicationEvent::Complete(&complete))?;
            self.verify_complete(&complete, &copy, filesystem, capture, &tokens.complete)?;
            advance(PublicationEvent::Verified)?;

            let marker = if let Some(marker) = marker {
                // The inventory binds the token. Header verification also checks
                // the promotion's original snapshot ID and exact contents.
                self.check_marker(&marker, &copy, "record", None)?;
                marker
            } else if let Some(pending) =
                owned(&inventory, id, dataset, "pending-record", &tokens.record)?
            {
                self.promote_marker(&pending, &copy, &tokens.record)?
            } else {
                let pending = self.write_pending_marker(&copy, &bytes, &tokens.record)?;
                advance(PublicationEvent::WriteBoundary("native-pending-record"))?;
                self.promote_marker(&pending, &copy, &tokens.record)?
            };
            advance(PublicationEvent::Record(&marker))?;
            published.insert(id);
            index::write_transaction(&self.published_index, &published, |point| {
                advance(PublicationEvent::WriteBoundary(point))
            })?;
            advance(PublicationEvent::Indexed)?;
            Ok(Locators {
                complete,
                record: marker,
            })
        })
    }

    /// Reports presence of the complete and record roles without opening payloads.
    ///
    /// # Errors
    /// Returns an error if native inventory is malformed or inaccessible.
    pub fn capture_presence(
        &self,
        dataset: DatasetId,
        capture: CaptureId,
    ) -> ResultOf<(bool, bool)> {
        self.operation(|| {
            let inventory = self.inventory()?;
            Ok((
                inventory
                    .iter()
                    .any(|snapshot| valid_tags(snapshot, capture, dataset, "complete")),
                inventory
                    .iter()
                    .any(|snapshot| valid_tags(snapshot, capture, dataset, "record")),
            ))
        })
    }

    /// Returns the presence of a complete snapshot, a record and an index entry.
    ///
    /// # Errors
    /// Returns an inventory, index or repository error.
    pub fn publication_presence(
        &self,
        repository: &SnapshotId,
        id: CaptureId,
    ) -> ResultOf<(bool, bool, bool)> {
        self.operation(|| {
            let _lock = index::lock(&self.published_index)?;
            self.require_identity(repository)?;
            let inventory = self.inventory()?;
            let (complete, record) = snapshots_by_role(&inventory, id);
            let indexed = index::read(&self.published_index)?.contains(&id);
            Ok((!complete.is_empty(), !record.is_empty(), indexed))
        })
    }

    /// Restores and verifies a capture in an empty private staging directory.
    /// The resulting tree is at `staging/data`.
    ///
    /// # Errors
    /// Returns an error on repository mismatch, materialization failure or
    /// a verification difference that disallows installation.
    pub fn stage_restore(
        &self,
        repository: &SnapshotId,
        id: CaptureId,
        staging: &Path,
        restored: impl FnOnce() -> io::Result<()>,
    ) -> ResultOf<Report> {
        self.operation(|| {
            self.require_identity(repository)?;
            let (snapshot, copy, parts) = self.checked_capture(id)?;
            dirt_backend::materialize::check_compatibility(&parts).map_err(Error::RestoreTree)?;
            self.cli.restore_data(&snapshot, &staging.join("native"))?;
            restored()?;
            let report = Self::materialize_download(
                &snapshot,
                &copy,
                &parts,
                staging,
                true,
                super::SparsePolicy::Preserve,
            )?;
            if !report.matches_except_denied_devices() {
                return Err(restore_error(&snapshot, report));
            }
            Ok(report)
        })
    }

    /// Downloads a verified complete pair into an absent private directory.
    ///
    /// # Errors
    /// Returns an error for a changed repository, missing pair or damaged objects.
    pub fn retrieve_restore(
        &self,
        repository: &SnapshotId,
        id: CaptureId,
        native: &Path,
    ) -> ResultOf<(CaptureRecord, super::CheckedParts)> {
        self.operation(|| {
            self.require_identity(repository)?;
            let (snapshot, copy, parts) = self.checked_capture(id)?;
            self.download_verified(&snapshot, &copy, &parts, native)?;
            Ok((copy.record, parts))
        })
    }

    pub(super) fn download_verified(
        &self,
        snapshot: &SnapshotId,
        copy: &RecordCopy,
        parts: &super::CheckedParts,
        native: &Path,
    ) -> Result<(), Error> {
        self.cli.restore_data(snapshot, native)?;
        dirt_backend::level2::verify_download(
            &native.join("meta"),
            &native.join("data"),
            &copy.record,
            parts,
        )
        .map_err(|error| super::layout_error(snapshot, error))
    }

    /// Verifies an installed restore without modifying it.
    ///
    /// # Errors
    /// Returns an error on repository mismatch, read or verification failure.
    pub fn verify_restore(
        &self,
        repository: &SnapshotId,
        id: CaptureId,
        destination: &Path,
    ) -> ResultOf<Report> {
        self.verify_restore_with_denied_devices(
            repository,
            id,
            destination,
            &std::collections::BTreeSet::new(),
        )
    }

    /// Verifies an installed restore using journaled device creation denials.
    ///
    /// # Errors
    /// Returns an error on repository mismatch, read or verification failure.
    pub fn verify_restore_with_denied_devices(
        &self,
        repository: &SnapshotId,
        id: CaptureId,
        destination: &Path,
        denied: &std::collections::BTreeSet<dirt_core::manifest::EntryPath>,
    ) -> ResultOf<Report> {
        self.operation(|| {
            self.require_identity(repository)?;
            let (snapshot, copy, parts) = self.checked_capture(id)?;
            let work = super::Scratch::new(&self.cli.scratch)?;
            self.download_verified(&snapshot, &copy, &parts, &work.0.join("native"))?;
            let report = dirt_backend::materialize::verify_installed(destination, &parts, denied)
                .map_err(Error::RestoreTree)?;
            if !report.matches_except_denied_devices() {
                return Err(restore_error(&snapshot, report));
            }
            Ok(report)
        })
    }
}

fn owned(
    inventory: &[Snapshot],
    id: CaptureId,
    dataset: DatasetId,
    role: &str,
    host: &str,
) -> Result<Option<SnapshotId>, Error> {
    let mut matching = inventory
        .iter()
        .filter(|snapshot| snapshot.host == host && valid_tags(snapshot, id, dataset, role));
    let match_id = matching.next().map(|snapshot| snapshot.id.clone());
    if matching.next().is_some() {
        return Err(Error::Protocol("ambiguous operation snapshots"));
    }
    Ok(match_id)
}

fn require_snapshot(
    expected: Option<&SnapshotId>,
    observed: Option<&SnapshotId>,
) -> Result<(), Error> {
    if expected.is_some() && expected != observed {
        return Err(Error::Protocol("journaled snapshot missing or changed"));
    }
    Ok(())
}
