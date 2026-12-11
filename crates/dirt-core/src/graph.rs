//! Immutable capture records and a per-dataset revision catalog.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
};

use crate::{
    digest::{FullStateDigest, ObservationsDigest, ProvenanceDigest},
    identity::{CaptureId, DatasetId, WorkspaceId},
    manifest::Timestamp,
};

/// Immutable history for one capture. It refers to state and optional
/// observations and provenance by digest. Capture data, placement and labels live separately.
///
/// Parent order is significant. The first parent is the capture's base, the
/// capture this one was taken from. Additional parents are extra sources, such
/// as for a future merge (issue #7). Parents must belong to the same dataset.
/// A workspace's current base is separate mutable workspace state.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CaptureRecord {
    id: CaptureId,
    dataset: DatasetId,
    captured: Timestamp,
    parents: Vec<CaptureId>,
    state: FullStateDigest,
    observations: Option<ObservationsDigest>,
    provenance: Option<ProvenanceDigest>,
}

impl CaptureRecord {
    /// Constructs a record after validating that its parent IDs are distinct.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogError::RepeatedParent`] if a parent ID occurs twice.
    pub fn try_new(
        id: CaptureId,
        dataset: DatasetId,
        captured: Timestamp,
        parents: Vec<CaptureId>,
        state: FullStateDigest,
    ) -> Result<Self, CatalogError> {
        Self::check_parents(id, &parents)?;
        Ok(Self {
            id,
            dataset,
            captured,
            parents,
            state,
            observations: None,
            provenance: None,
        })
    }

    pub(crate) fn check_parents(id: CaptureId, parents: &[CaptureId]) -> Result<(), CatalogError> {
        let mut seen = BTreeSet::new();
        for &parent in parents {
            if !seen.insert(parent) {
                return Err(CatalogError::RepeatedParent {
                    capture: id,
                    parent,
                });
            }
        }
        Ok(())
    }

    #[must_use]
    pub fn id(&self) -> CaptureId {
        self.id
    }

    #[must_use]
    pub fn dataset(&self) -> DatasetId {
        self.dataset
    }

    /// The Unix time at which source acquisition started.
    #[must_use]
    pub fn captured(&self) -> Timestamp {
        self.captured
    }

    #[must_use]
    pub fn parents(&self) -> &[CaptureId] {
        &self.parents
    }

    #[must_use]
    pub fn state(&self) -> &FullStateDigest {
        &self.state
    }

    /// Attaches the digest of a separate capture observations object.
    #[must_use]
    pub fn with_observations(mut self, digest: ObservationsDigest) -> Self {
        self.observations = Some(digest);
        self
    }

    /// Attaches the digest of a separate capture provenance object.
    #[must_use]
    pub fn with_provenance(mut self, digest: ProvenanceDigest) -> Self {
        self.provenance = Some(digest);
        self
    }

    #[must_use]
    pub fn provenance(&self) -> Option<&ProvenanceDigest> {
        self.provenance.as_ref()
    }

    #[must_use]
    pub fn observations(&self) -> Option<&ObservationsDigest> {
        self.observations.as_ref()
    }
}

/// Provisional capture context carried separately from the immutable record.
#[derive(Clone, Debug, Default)]
pub struct CaptureContext {
    pub source_workspace: Option<WorkspaceId>,
    pub provenance: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CatalogError {
    WrongDataset {
        expected: DatasetId,
        actual: DatasetId,
    },
    ConflictingRecord(CaptureId),
    RepeatedParent {
        capture: CaptureId,
        parent: CaptureId,
    },
    Cycle(CaptureId),
}

impl fmt::Display for CatalogError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WrongDataset { expected, actual } => {
                write!(formatter, "expected dataset {expected}, got {actual}")
            }
            Self::ConflictingRecord(id) => {
                write!(formatter, "conflicting records for capture {id}")
            }
            Self::RepeatedParent { capture, parent } => {
                write!(formatter, "capture {capture} repeats parent {parent}")
            }
            Self::Cycle(id) => write!(formatter, "capture {id} would close a cycle"),
        }
    }
}

impl std::error::Error for CatalogError {}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Catalog {
    dataset: DatasetId,
    records: BTreeMap<CaptureId, CaptureRecord>,
    // Index unresolved parent IDs so cycle checks can see references to late arrivals.
    children: BTreeMap<CaptureId, BTreeSet<CaptureId>>,
}

impl Catalog {
    #[must_use]
    pub fn new(dataset: DatasetId) -> Self {
        Self {
            dataset,
            records: BTreeMap::new(),
            children: BTreeMap::new(),
        }
    }

    /// Replays records in any order. Identical duplicates are allowed.
    ///
    /// # Errors
    ///
    /// Returns the first error from [`Self::insert`].
    pub fn rebuild(
        dataset: DatasetId,
        records: impl IntoIterator<Item = CaptureRecord>,
    ) -> Result<Self, CatalogError> {
        let mut catalog = Self::new(dataset);
        for record in records {
            catalog.insert(record)?;
        }
        Ok(catalog)
    }

    /// Inserts a record or leaves the catalog unchanged for an identical replay.
    ///
    /// # Errors
    ///
    /// Rejects a different dataset, repeated parent, conflicting record, or cycle
    /// without changing the catalog.
    pub fn insert(&mut self, record: CaptureRecord) -> Result<(), CatalogError> {
        let id = record.id;
        if record.dataset != self.dataset {
            return Err(CatalogError::WrongDataset {
                expected: self.dataset,
                actual: record.dataset,
            });
        }
        CaptureRecord::check_parents(id, &record.parents)?;
        if let Some(existing) = self.record(id) {
            return if *existing == record {
                Ok(())
            } else {
                Err(CatalogError::ConflictingRecord(id))
            };
        }
        if record.parents.contains(&id)
            || (self.children.contains_key(&id) && self.walk_parents(&record.parents).contains(&id))
        {
            return Err(CatalogError::Cycle(id));
        }

        for &parent in &record.parents {
            self.children.entry(parent).or_default().insert(id);
        }
        self.records.insert(id, record);
        Ok(())
    }

    #[must_use]
    pub fn record(&self, id: CaptureId) -> Option<&CaptureRecord> {
        self.records.get(&id)
    }

    /// Only records with an empty parent vector are roots.
    pub fn roots(&self) -> impl Iterator<Item = CaptureId> + '_ {
        self.records
            .values()
            .filter(|record| record.parents.is_empty())
            .map(CaptureRecord::id)
    }

    /// Preserves the ordered parent vector, including unresolved IDs.
    #[must_use]
    pub fn parents(&self, id: CaptureId) -> Option<&[CaptureId]> {
        self.record(id).map(CaptureRecord::parents)
    }

    /// Returns known children even if the queried parent is unresolved.
    pub fn children(&self, id: CaptureId) -> impl Iterator<Item = CaptureId> + '_ {
        self.children.get(&id).into_iter().flatten().copied()
    }

    pub fn unresolved_parents(&self) -> impl Iterator<Item = CaptureId> + '_ {
        self.children
            .keys()
            .copied()
            .filter(|id| !self.records.contains_key(id))
    }

    /// Returns reachable ancestors, including unresolved IDs at the frontier.
    /// An unknown capture has no record from which to start the walk.
    #[must_use]
    pub fn ancestors(&self, id: CaptureId) -> Option<BTreeSet<CaptureId>> {
        self.parents(id).map(|parents| self.walk_parents(parents))
    }

    fn walk_parents(&self, parents: &[CaptureId]) -> BTreeSet<CaptureId> {
        let mut pending = parents.to_vec();
        let mut visited = BTreeSet::new();
        while let Some(id) = pending.pop() {
            if visited.insert(id) {
                pending.extend_from_slice(self.parents(id).unwrap_or_default());
            }
        }
        visited
    }

    /// Orders the known records parent-first, choosing the smallest ready ID.
    /// Unresolved IDs are excluded, and become ordering constraints when resolved.
    #[must_use]
    pub fn topological_order(&self) -> Vec<CaptureId> {
        let mut incoming = BTreeMap::<_, usize>::new();
        for (parent, children) in &self.children {
            if self.records.contains_key(parent) {
                for &child in children {
                    *incoming.entry(child).or_default() += 1;
                }
            }
        }
        let mut ready: BTreeSet<_> = self
            .records
            .keys()
            .copied()
            .filter(|id| !incoming.contains_key(id))
            .collect();
        let mut ordered = Vec::with_capacity(self.records.len());
        while let Some(parent) = ready.pop_first() {
            ordered.push(parent);
            for child in self.children(parent) {
                let count = incoming.entry(child).or_default();
                *count -= 1;
                if *count == 0 {
                    ready.insert(child);
                }
            }
        }
        ordered
    }
}

#[cfg(test)]
mod tests;
