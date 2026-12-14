//! Installed local payload and complete native repository pairs.
use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
};

use dirt_backend::PayloadSpool;
use dirt_backend::{CaptureKey, SealDigest};
use dirt_core::{
    identity::{CaptureId, DatasetId, RepositoryId},
    manifest::{EntryKind, Manifest},
};
use dirt_store::{Capture, Store, StoreError};

use crate::{Capability, Error, Intent, Journal, Local, Phase, catalog_storage::check_seal};

/// Observed durable storage locations for one capture.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct CapturePlacement {
    pub local: bool,
    pub repositories: BTreeSet<RepositoryId>,
}

pub(super) fn payload_path(store: &Store, id: CaptureId) -> PathBuf {
    store.payload_dir(id)
}

pub(super) fn initialize(root: &Path) -> io::Result<()> {
    crate::ensure_private_dir(&root.join("destinations"))
}

impl Local<'_> {
    pub(super) fn destination_state(&self, id: RepositoryId) -> PathBuf {
        self.root.join("destinations").join(id.to_string())
    }

    /// Reports installed local data and native destinations with both a complete
    /// object and a committed record marker. Native presence is inventory
    /// evidence. Use repository verification to check native bytes.
    ///
    /// # Errors
    /// Returns an error when a registered destination cannot be inventoried,
    /// local verification fails, or the capture has a conflicting dataset.
    pub fn placement(
        &self,
        dataset: DatasetId,
        capture: CaptureId,
    ) -> Result<CapturePlacement, Error> {
        let _lock = self.capture_lock(dataset, true)?;
        let journal = Journal::lock(&self.root)?;
        let key = CaptureKey { dataset, capture };
        let log = journal.read()?;
        let operation = log
            .operations
            .values()
            .find(|op| op.capture == capture && matches!(op.intent, Intent::Capture { .. }));
        let local = match operation {
            Some(op) if op.dataset != dataset => return Err(Error::CaptureMismatch(capture)),
            Some(op) if !matches!(op.phase(), Phase::StorePublished | Phase::Done) => false,
            _ => self.local_payload_present(key, operation.and_then(crate::Operation::seal))?,
        };

        let mut repositories = BTreeSet::new();
        let destinations: Vec<_> = match journal.registry()? {
            Some(entries) => entries.into_keys().collect(),
            None => self.bindings.keys().copied().collect(),
        };
        for destination in destinations {
            self.check_registration(&journal, destination, Some(Capability::Inventory))?;
            let native = self.repository_backend(destination)?.presence(key)?;
            if native.complete && native.record {
                repositories.insert(destination);
            }
        }
        Ok(CapturePlacement {
            local,
            repositories,
        })
    }

    fn local_payload_present(
        &self,
        key: CaptureKey,
        seal: Option<&SealDigest>,
    ) -> Result<bool, Error> {
        match self.catalog_storage.record(key.capture) {
            Ok(record) if record.dataset() != key.dataset => {
                return Err(Error::CaptureMismatch(key.capture));
            }
            Ok(_) => {}
            Err(StoreError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(false);
            }
            Err(error) => return Err(error.into()),
        }
        let path = payload_path(self.catalog_storage.store(), key.capture);
        if !path.try_exists()? {
            return Ok(false);
        }
        let capture = self.catalog_storage.objects(key.capture)?;
        match self.verify_capture_payload(&capture) {
            Ok(()) => {
                if let Some(seal) = seal {
                    check_seal(self.catalog_storage.store(), &capture, Some(seal))?;
                }
                Ok(true)
            }
            Err(Error::Io(error)) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    pub(super) fn verify_capture_payload(&self, capture: &Capture) -> Result<(), Error> {
        let dir = payload_path(self.catalog_storage.store(), capture.record.id());
        if !fs::symlink_metadata(&dir)?.is_dir() {
            return Err(Error::CaptureMismatch(capture.record.id()));
        }
        verify_payloads(&PayloadSpool::retained(dir), &capture.metadata.manifest)?;
        Ok(())
    }
}

fn verify_payloads(spool: &PayloadSpool, manifest: &Manifest) -> io::Result<()> {
    let mut verified = std::collections::HashSet::new();
    for entry in manifest.entries() {
        if let EntryKind::RegularFile { digest, size } = &entry.kind
            && *size != 0
            && verified.insert((digest, size))
        {
            spool.verify(digest, *size)?;
        }
    }
    Ok(())
}
