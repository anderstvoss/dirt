use std::{collections::BTreeSet, fs::File};

use dirt_backend::{CaptureKey, Pending, Scope};
use dirt_core::identity::CaptureId;
use dirt_platform::durable;

use crate::{
    Capability, Error, Intent, Journal, Local, NativeLocator, Operation, Phase, checkpoint, seal,
};

struct CancellationPlan {
    orphans: Vec<(Operation, NativeLocator)>,
    idle: Vec<Operation>,
}

impl Local<'_> {
    /// Cancels a capture that has no committed native publication.
    ///
    /// # Errors
    /// Returns a typed error for a committed or referenced capture, unresolved
    /// native state, conflicting local objects, or a durability failure.
    pub fn cancel_capture(&self, capture: CaptureId) -> Result<(), Error> {
        let id = Journal::lock(&self.root)?
            .read()?
            .operations
            .into_values()
            .find(|op| op.capture == capture && matches!(op.intent, Intent::Capture { .. }))
            .ok_or(Error::UnknownCapture(capture))?
            .id;
        let op = self.find(id)?;
        let lock = self.operation_lock(&op, true)?;
        let mut op = self.find(id)?;
        if op.phase() == &Phase::Cancelled {
            return Ok(());
        }
        let _registry = self.cancellation_registry_lock()?;
        let plan = if matches!(
            op.phase(),
            Phase::CaptureCancelling | Phase::CaptureDiscarding
        ) {
            None
        } else {
            let plan = if op.seal().is_some() {
                let plan = self.cancellation_plan(&op, &lock)?;
                let existing = self.store.get_record(op.capture);
                if existing.is_ok() {
                    let stored = self.store.get_capture(op.capture)?;
                    seal::check_seal(&self.store, &stored, op.seal())?;
                    for id in self.store.record_ids()? {
                        if self.store.get_record(id)?.parents().contains(&op.capture) {
                            return Err(Error::CaptureReferenced {
                                capture: op.capture,
                                child: id,
                            });
                        }
                    }
                } else if seal::capture_dir(&self.store, op.capture)?.try_exists()? {
                    existing?;
                }
                Some(plan)
            } else if matches!(
                op.phase(),
                Phase::Validated | Phase::StorePublished | Phase::Done
            ) && seal::capture_dir(&self.store, op.capture)?.try_exists()?
            {
                return Err(Error::InvalidTransition(id));
            } else {
                None
            };
            self.advance(&mut op, Phase::CaptureCancelling)?;
            plan
        };
        self.discard_capture(&mut op, &lock, plan)?;
        self.ensure_catalog(false)?;
        Ok(())
    }

    pub(super) fn cancellation_registry_lock(&self) -> Result<File, Error> {
        Ok(durable::lock(
            &self.root.join("locks").join("cancel-registry"),
            true,
        )?)
    }

    pub(super) fn finish_cancellation(&self, op: &mut Operation, lock: &File) -> Result<(), Error> {
        let _registry = self.cancellation_registry_lock()?;
        self.discard_capture(op, lock, None)
    }

    fn discard_capture(
        &self,
        op: &mut Operation,
        lock: &File,
        plan: Option<CancellationPlan>,
    ) -> Result<(), Error> {
        if op.phase() == &Phase::CaptureCancelling {
            if op.seal().is_some() {
                let CancellationPlan { orphans, idle } = match plan {
                    Some(plan) => plan,
                    None => self.cancellation_plan(op, lock)?,
                };
                for (mut publication, locator) in orphans {
                    self.cleanup_publication(&mut publication, lock, &locator)?;
                }
                for mut publication in idle {
                    durable::remove_stage(&self.work(publication.id))?;
                    self.advance(&mut publication, Phase::Cancelled)?;
                }
            }
            self.advance(op, Phase::CaptureDiscarding)?;
        }
        let work = self.work(op.id);
        if op.seal().is_some() {
            let installed = seal::capture_dir(&self.store, op.capture)?;
            if installed.try_exists()? {
                let stored = self.store.get_capture(op.capture)?;
                seal::check_seal(&self.store, &stored, op.seal())?;
                crate::ensure_private_dir(&work)?;
                // Keep catalog readers from racing the disappearance of a
                // record directory they have already enumerated.
                let _journal = Journal::lock(&self.root)?;
                durable::rename_new(&installed, &work.join("cancelled-capture"))?;
                checkpoint("cancel-store-rename");
            }
            if let Some(parent) = installed.parent()
                && parent.try_exists()?
            {
                durable::sync_dir(parent)?;
            }
        }
        durable::remove_stage(&work)?;
        self.advance(op, Phase::Cancelled)
    }

    fn cancellation_plan(
        &self,
        capture: &Operation,
        lock: &File,
    ) -> Result<CancellationPlan, Error> {
        let journal = Journal::lock(&self.root)?;
        let log = journal.read()?;
        let key = CaptureKey {
            dataset: capture.dataset,
            capture: capture.capture,
        };
        let mut committed = BTreeSet::new();
        let mut destinations = match journal.registry()? {
            Some(entries) => entries.into_keys().collect::<BTreeSet<_>>(),
            None => self.bindings.keys().copied().collect(),
        };
        let mut publications = std::collections::BTreeMap::new();
        for op in log
            .operations
            .into_values()
            .filter(|op| op.capture == key.capture)
        {
            if let Intent::Publish { destination, .. } = &op.intent {
                if op.phase() == &Phase::Done {
                    committed.insert(*destination);
                } else if !op.phase().terminal() {
                    destinations.insert(*destination);
                    publications.insert(*destination, op);
                }
            }
        }
        let mut orphans = Vec::new();
        let mut idle = Vec::new();
        let mut unresolved = None;
        for destination in destinations {
            let publication = publications.remove(&destination);
            let result = (|| {
                self.check_registration(&journal, destination, Some(Capability::Inventory))?;
                let points = publication
                    .as_ref()
                    .map_or_else(Vec::new, Operation::native_checkpoints);
                let pending = publication.as_ref().and_then(|op| match &op.intent {
                    Intent::Publish { recovery, .. } => Some(Pending {
                        key,
                        payload: recovery,
                        checkpoints: &points,
                    }),
                    _ => None,
                });
                let state = self.destination_state(destination);
                if !state.try_exists()? {
                    crate::ensure_private_dir(&state)?;
                }
                self.repository_backend(destination)?
                    .cancellation_state(
                        Scope {
                            state: &state,
                            work: &self.root.join("work"),
                            lock: Some(lock),
                        },
                        key,
                        pending,
                    )
                    .map_err(Error::from)
            })();
            match result {
                Ok(state) if state.presence.record => {
                    committed.insert(destination);
                }
                Ok(state) => match (state.orphan, publication) {
                    (Some(locator), Some(op)) => {
                        if let Err(error) = self.check_registration(
                            &journal,
                            destination,
                            Some(Capability::CleanupOrphans),
                        ) {
                            unresolved.get_or_insert(error);
                        }
                        orphans.push((op, locator));
                    }
                    (_, _) if state.presence.complete => {
                        unresolved.get_or_insert(Error::UnownedPublication {
                            capture: key.capture,
                            destination,
                        });
                    }
                    (None, Some(op)) => idle.push(op),
                    _ => {}
                },
                Err(error) => {
                    unresolved.get_or_insert(error);
                }
            }
        }
        if !committed.is_empty() {
            return Err(Error::CaptureAlreadyPublished {
                capture: key.capture,
                destinations: committed.into_iter().collect(),
            });
        }
        if let Some(error) = unresolved {
            return Err(error);
        }
        Ok(CancellationPlan { orphans, idle })
    }
}
