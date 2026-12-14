//! Consistency checks across the canonical objects of one capture.

use std::{collections::BTreeSet, fmt};

use crate::{
    digest::{FullStateDigest, PartDigest},
    encoding::{DecodeError, EncodeError, decode_manifest, decode_observations, decode_provenance},
    graph::CaptureRecord,
    manifest::{EntryPath, Manifest},
    observations::{ObservationTable, Observations},
    part::{Part, PartKind},
    provenance::{DeclaredLimit, Provenance},
    state::full_state_digest,
};

/// The known sections of a verified capture. The supplied parts retain all
/// original sections, including ancillary data this reader does not know.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CaptureMetadata {
    pub manifest: Manifest,
    pub observations: Option<Observations>,
    pub provenance: Option<Provenance>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CaptureError {
    ManifestEncoding(EncodeError),
    StateDigestMismatch {
        expected: FullStateDigest,
        actual: FullStateDigest,
    },
    MissingCapturePart,
    UnexpectedCapturePart,
    WrongPart(PartKind),
    PartDigestMismatch {
        kind: PartKind,
        expected: PartDigest,
        actual: PartDigest,
    },
    Section {
        name: &'static str,
        source: DecodeError,
    },
    MissingEntries,
    ExcludedEntry(EntryPath),
    SkippedSocketEntry(EntryPath),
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
            Self::MissingCapturePart => out.write_str("record requires a capture part"),
            Self::UnexpectedCapturePart => out.write_str("record has no capture part reference"),
            Self::WrongPart(kind) => write!(out, "expected {} part", kind.name()),
            Self::PartDigestMismatch {
                kind,
                expected,
                actual,
            } => write!(
                out,
                "{} part digest mismatch: expected {expected}, got {actual}",
                kind.name(),
            ),
            Self::Section { name, source } => write!(out, "{name} section: {source}"),
            Self::MissingEntries => out.write_str("filesystem part is missing entries"),
            Self::SkippedSocketEntry(path) => {
                write!(out, "skipped socket path is present in entries: {path}")
            }
            Self::ExcludedEntry(path) => write!(out, "excluded path is present in entries: {path}"),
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
            Self::ManifestEncoding(error) => Some(error),
            Self::Section { source, .. } => Some(source),
            _ => None,
        }
    }
}

/// Verifies metadata part references, state, observations and exclusions.
///
/// # Errors
/// Returns an error for inconsistent references, invalid known section
/// grammars or contradictions across the sections.
pub fn validate_capture(
    record: &CaptureRecord,
    filesystem: &Part,
    capture: Option<&Part>,
) -> Result<CaptureMetadata, CaptureError> {
    verify_part(PartKind::Filesystem, record.filesystem(), filesystem)?;
    match (record.capture(), capture) {
        (Some(expected), Some(part)) => verify_part(PartKind::Capture, expected, part)?,
        (Some(_), None) => return Err(CaptureError::MissingCapturePart),
        (None, Some(_)) => return Err(CaptureError::UnexpectedCapturePart),
        (None, None) => {}
    }

    let entries = filesystem
        .section("entries")
        .ok_or(CaptureError::MissingEntries)?;
    let manifest = decode_manifest(entries).map_err(|source| CaptureError::Section {
        name: "entries",
        source,
    })?;
    let expected = record.state();
    let actual = full_state_digest(&manifest, expected.0.algorithm)
        .map_err(CaptureError::ManifestEncoding)?;
    if &actual != expected {
        return Err(CaptureError::StateDigestMismatch {
            expected: expected.clone(),
            actual,
        });
    }

    let observations = filesystem
        .section("observations")
        .map(decode_observations)
        .transpose()
        .map_err(|source| CaptureError::Section {
            name: "observations",
            source,
        })?;
    if let Some(observations) = &observations {
        validate_observations(&manifest, observations)?;
    }

    let provenance = capture
        .and_then(|part| part.section("provenance"))
        .map(decode_provenance)
        .transpose()
        .map_err(|source| CaptureError::Section {
            name: "provenance",
            source,
        })?;
    if let Some(provenance) = &provenance {
        let exclusions = provenance.exclusions.iter().map(|path| (path, false));
        let sockets = provenance.limits.iter().filter_map(|limit| match limit {
            DeclaredLimit::SocketSkipped(path) => Some((path, true)),
            _ => None,
        });
        for (path, socket) in exclusions.chain(sockets) {
            let index = manifest
                .entries()
                .partition_point(|entry| entry.path < *path);
            if let Some(entry) = manifest.entries().get(index)
                && entry.path.components().starts_with(path.components())
            {
                return Err(if socket {
                    CaptureError::SkippedSocketEntry(entry.path.clone())
                } else {
                    CaptureError::ExcludedEntry(entry.path.clone())
                });
            }
        }
    }

    Ok(CaptureMetadata {
        manifest,
        observations,
        provenance,
    })
}

fn verify_part(kind: PartKind, expected: &PartDigest, part: &Part) -> Result<(), CaptureError> {
    if part.kind() != kind {
        return Err(CaptureError::WrongPart(kind));
    }
    let actual = part.digest(expected.0.algorithm);
    if &actual != expected {
        return Err(CaptureError::PartDigestMismatch {
            kind,
            expected: expected.clone(),
            actual,
        });
    }
    Ok(())
}

fn validate_observations(
    manifest: &Manifest,
    observations: &Observations,
) -> Result<(), CaptureError> {
    let entries = manifest.entries();
    if let ObservationTable::Supported(times) = &observations.birth_times {
        for path in times.keys() {
            if if path.is_root() {
                manifest.root().is_none()
            } else {
                entries
                    .binary_search_by(|entry| entry.path.cmp(path))
                    .is_err()
            } {
                return Err(CaptureError::UnknownBirthTimePath(path.clone()));
            }
        }
    }

    let mut users = recorded_ids(&observations.users);
    let mut groups = recorded_ids(&observations.groups);
    for entry in manifest.all_entries() {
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
