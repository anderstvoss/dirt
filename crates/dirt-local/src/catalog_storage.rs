//! Local history and seals. The installed object set is moved out only by
//! the journaled cancellation path. The history index can be rebuilt.
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Write as _},
    path::{Path, PathBuf},
};

use dirt_backend::{CaptureSeal, SealDigest};
use dirt_capture::PayloadSpool;
use dirt_core::{
    encoding::encode_record,
    graph::{CaptureRecord, Catalog},
    identity::{CaptureId, DatasetId},
};
use dirt_platform::durable;
use dirt_store::{Capture, Store, StoreError};

use crate::{
    Error, HASH, Intent, Journal, Operation, Phase, checkpoint, journal,
    staging::TransactionStaging,
};

pub(super) struct CatalogStorage {
    root: PathBuf,
    store: Store,
}

impl CatalogStorage {
    pub(super) fn new(root: &Path) -> Self {
        Self {
            root: root.to_owned(),
            store: Store::new(root.join("store"), HASH),
        }
    }

    pub(super) fn store(&self) -> &Store {
        &self.store
    }

    pub(super) fn record(&self, id: CaptureId) -> Result<CaptureRecord, StoreError> {
        self.store.get_record(id)
    }

    pub(super) fn objects(&self, id: CaptureId) -> Result<Capture, StoreError> {
        self.store.get_capture(id)
    }

    pub(super) fn contains_directory(&self, id: CaptureId) -> io::Result<bool> {
        self.store.capture_dir(id).try_exists()
    }

    pub(super) fn history(&self, dataset: DatasetId) -> Result<Catalog, StoreError> {
        self.store.rebuild_catalog(dataset)
    }

    pub(super) fn child_of(&self, id: CaptureId) -> Result<Option<CaptureId>, StoreError> {
        for child in self.store.record_ids()? {
            if self.record(child)?.parents().contains(&id) {
                return Ok(Some(child));
            }
        }
        Ok(None)
    }

    pub(super) fn retire_cancelled(
        &self,
        op: &Operation,
        staging: &TransactionStaging,
    ) -> Result<(), Error> {
        let id = op.capture;
        let seal = op
            .seal()
            .filter(|_| {
                matches!(op.intent, Intent::Capture { .. })
                    && op.phase() == &Phase::CaptureDiscarding
            })
            .ok_or(Error::InvalidTransition(op.id))?;
        let installed = self.store.capture_dir(id);
        if installed.try_exists()? {
            let stored = self.objects(id)?;
            check_seal(&self.store, &stored, Some(seal))?;
            // Catalog readers serialize with the removal of the record namespace.
            let _journal = Journal::lock(&self.root)?;
            durable::rename_new(&installed, &staging.retirement(op.id)?)?;
            checkpoint("cancel-store-rename");
        }
        if let Some(parent) = installed.parent()
            && parent.try_exists()?
        {
            durable::sync_dir(parent)?;
        }
        Ok(())
    }

    pub(super) fn refresh_index(&self, force: bool) -> Result<bool, Error> {
        let mut catalogs = BTreeMap::new();
        let mut canonical = b"dirt-local-catalog 1\n".to_vec();
        for id in self.store.record_ids()? {
            let record = self.store.get_record(id)?;
            let bytes = encode_record(&record)?;
            writeln!(canonical, "record {}", bytes.len())?;
            canonical.extend_from_slice(bytes.as_bytes());
            catalogs
                .entry(record.dataset())
                .or_insert_with(|| Catalog::new(record.dataset()))
                .insert(record)?;
        }
        match fs::read(self.root.join("catalog")) {
            Ok(bytes) if !force && bytes == canonical => {
                journal::discard_replacement(&self.root, "catalog")?;
                return Ok(false);
            }
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        }
        journal::replace(&self.root, "catalog", "catalog", |file| {
            file.write_all(&canonical)
        })?;
        Ok(true)
    }
}

pub(super) fn write_seal(dir: &Path, seal: &CaptureSeal) -> Result<(), Error> {
    journal::replace(dir, "seal", "seal", |file| file.write_all(seal.bytes()))
}

pub(super) fn check_seal(
    store: &Store,
    stored: &Capture,
    expected: Option<&SealDigest>,
) -> Result<CaptureSeal, Error> {
    let id = stored.record.id();
    let seal = CaptureSeal::new(&stored.record, &stored.filesystem, stored.capture.as_ref())?;
    let dir = store.capture_dir(id);
    match fs::read(dir.join("seal")) {
        Ok(bytes) if bytes == seal.bytes() => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound && expected.is_none() => {
            // Old installations already retained canonical objects. Only
            // adopt a seal after verifying that those objects are complete.
            seal.verify_payloads(
                id,
                &PayloadSpool::retained(crate::placement::payload_path(store, id)),
            )?;
            write_seal(&dir, &seal)?;
        }
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error.into()),
        _ => return Err(Error::CaptureMismatch(id)),
    }
    if expected.is_some_and(|expected| seal.digest() != *expected) {
        return Err(Error::CaptureMismatch(id));
    }
    Ok(seal)
}
