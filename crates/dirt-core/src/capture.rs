//! Consistency checks across the canonical objects of one capture.

use std::{collections::BTreeSet, fmt};

use crate::{
    digest::{FullStateDigest, ObservationsDigest, ProvenanceDigest},
    encoding::EncodeError,
    graph::CaptureRecord,
    manifest::{EntryPath, Manifest},
    observations::{ObservationTable, Observations},
    provenance::Provenance,
    state::{full_state_digest, observations_digest, provenance_digest},
};

/// A set of objects does not describe a consistent capture.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CaptureError {
    ManifestEncoding(EncodeError),
    StateDigestMismatch {
        expected: FullStateDigest,
        actual: FullStateDigest,
    },
    MissingObservations,
    UnexpectedObservations,
    ObservationsEncoding(EncodeError),
    ObservationsDigestMismatch {
        expected: ObservationsDigest,
        actual: ObservationsDigest,
    },
    MissingProvenance,
    UnexpectedProvenance,
    ProvenanceEncoding(EncodeError),
    ProvenanceDigestMismatch {
        expected: ProvenanceDigest,
        actual: ProvenanceDigest,
    },
    ExcludedEntryPresent(EntryPath),
    UnknownBirthTimePath(EntryPath),
    UnusedUserId(u32),
    UnusedGroupId(u32),
}

impl fmt::Display for CaptureError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ManifestEncoding(error) => write!(out, "cannot encode capture manifest: {error}"),
            Self::StateDigestMismatch { expected, actual } => {
                write!(
                    out,
                    "capture state digest mismatch: expected {expected}, got {actual}"
                )
            }
            Self::MissingObservations => {
                out.write_str("capture record requires an observations object")
            }
            Self::UnexpectedObservations => {
                out.write_str("capture record has no observations reference")
            }
            Self::ObservationsEncoding(error) => {
                write!(out, "cannot encode capture observations: {error}")
            }
            Self::ObservationsDigestMismatch { expected, actual } => {
                write!(
                    out,
                    "capture observations digest mismatch: expected {expected}, got {actual}"
                )
            }
            Self::MissingProvenance => out.write_str("capture record requires provenance"),
            Self::UnexpectedProvenance => {
                out.write_str("capture record has no provenance reference")
            }
            Self::ProvenanceEncoding(error) => {
                write!(out, "cannot encode capture provenance: {error}")
            }
            Self::ProvenanceDigestMismatch { expected, actual } => write!(
                out,
                "capture provenance digest mismatch: expected {expected}, got {actual}"
            ),
            Self::ExcludedEntryPresent(path) => {
                write!(out, "excluded entry is present in the capture: {path}")
            }
            Self::UnknownBirthTimePath(path) => {
                write!(out, "birth time refers to missing entry {path}")
            }
            Self::UnusedUserId(uid) => write!(
                out,
                "observed user ID {uid} is absent from manifest ownership"
            ),
            Self::UnusedGroupId(gid) => write!(
                out,
                "observed group ID {gid} is absent from manifest ownership"
            ),
        }
    }
}

impl std::error::Error for CaptureError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::ManifestEncoding(error)
            | Self::ObservationsEncoding(error)
            | Self::ProvenanceEncoding(error) => Some(error),
            _ => None,
        }
    }
}

/// Verifies the record's object references against the manifest, observations and provenance.
///
/// Missing name rows and birth times are allowed. Unsupported sections have
/// no entries by construction.
///
/// # Errors
///
/// Returns an error if an object cannot be encoded, a record reference does
/// not match the supplied objects, observations refer to absent entries or
/// ownership IDs, or provenance excludes a present entry.
pub fn validate_capture(
    record: &CaptureRecord,
    manifest: &Manifest,
    observations: Option<&Observations>,
    provenance: Option<&Provenance>,
) -> Result<(), CaptureError> {
    let expected = record.state();
    let actual = full_state_digest(manifest, expected.0.algorithm)
        .map_err(CaptureError::ManifestEncoding)?;
    if &actual != expected {
        return Err(CaptureError::StateDigestMismatch {
            expected: expected.clone(),
            actual,
        });
    }

    validate_provenance(record, manifest, provenance)?;
    validate_observations(record, manifest, observations)
}

fn validate_provenance(
    record: &CaptureRecord,
    manifest: &Manifest,
    provenance: Option<&Provenance>,
) -> Result<(), CaptureError> {
    let (expected, provenance) = match (record.provenance(), provenance) {
        (Some(expected), Some(value)) => (expected, value),
        (Some(_), None) => return Err(CaptureError::MissingProvenance),
        (None, Some(_)) => return Err(CaptureError::UnexpectedProvenance),
        (None, None) => return Ok(()),
    };
    let actual = provenance_digest(provenance, expected.0.algorithm)
        .map_err(CaptureError::ProvenanceEncoding)?;
    if &actual != expected {
        return Err(CaptureError::ProvenanceDigestMismatch {
            expected: expected.clone(),
            actual,
        });
    }
    for path in &provenance.exclusions {
        if manifest
            .entries()
            .binary_search_by(|entry| entry.path.cmp(path))
            .is_ok()
        {
            return Err(CaptureError::ExcludedEntryPresent(path.clone()));
        }
    }
    Ok(())
}

fn validate_observations(
    record: &CaptureRecord,
    manifest: &Manifest,
    observations: Option<&Observations>,
) -> Result<(), CaptureError> {
    let (expected, observations) = match (record.observations(), observations) {
        (Some(expected), Some(observations)) => (expected, observations),
        (Some(_), None) => return Err(CaptureError::MissingObservations),
        (None, Some(_)) => return Err(CaptureError::UnexpectedObservations),
        (None, None) => return Ok(()),
    };
    let actual = observations_digest(observations, expected.0.algorithm)
        .map_err(CaptureError::ObservationsEncoding)?;
    if &actual != expected {
        return Err(CaptureError::ObservationsDigestMismatch {
            expected: expected.clone(),
            actual,
        });
    }

    let entries = manifest.entries();
    if let ObservationTable::Supported(times) = &observations.birth_times {
        for path in times.keys() {
            if entries
                .binary_search_by(|entry| entry.path.cmp(path))
                .is_err()
            {
                return Err(CaptureError::UnknownBirthTimePath(path.clone()));
            }
        }
    }

    let mut users = recorded_ids(&observations.users);
    let mut groups = recorded_ids(&observations.groups);
    for entry in entries {
        if users.is_empty() && groups.is_empty() {
            break;
        }
        if let Some(owner) = entry.metadata.owner {
            users.remove(&owner.uid);
            groups.remove(&owner.gid);
        }
    }
    if let Some(uid) = users.first() {
        return Err(CaptureError::UnusedUserId(*uid));
    }
    if let Some(gid) = groups.first() {
        return Err(CaptureError::UnusedGroupId(*gid));
    }
    Ok(())
}

fn recorded_ids(table: &ObservationTable<u32, Vec<u8>>) -> BTreeSet<u32> {
    match table {
        ObservationTable::Unsupported => BTreeSet::new(),
        ObservationTable::Supported(rows) => rows.keys().copied().collect(),
    }
}

#[cfg(test)]
mod tests;
