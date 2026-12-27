//! Restore a private verified capture into a new filesystem tree.

use std::{collections::BTreeSet, fs, io, os::unix::ffi::OsStrExt as _, path::Path};

use dirt_core::{
    attribute::{Class, linux_data},
    encoding::digest_parts,
    graph::CaptureRecord,
    manifest::{EntryKind, EntryMetadata, EntryPath, Manifest},
    provenance::Provenance,
};
use dirt_platform::{PlatformError, materialize, sparse};

use crate::{
    level2::{self, CheckedParts, blob_path, blobs, verify_payloads},
    verify_tree::{self, Field, PlatformXattrs, Report, TreeIssue},
};

/// A filesystem verification or materialization failure after repository checks.
#[derive(Debug)]
pub struct TreeFailure {
    pub source: PlatformError,
    pub report: Report,
}

impl TreeFailure {
    fn new(root: &Path, source: PlatformError, provenance: Option<&Provenance>) -> Self {
        let (path, incompatible) = match &source {
            PlatformError::Filesystem { path, source, .. } => {
                (Some(path), source.kind() == io::ErrorKind::Unsupported)
            }
            PlatformError::SpecialFile { path } => (Some(path), true),
            PlatformError::UnsupportedPlatform { .. } => (None, true),
            _ => (None, false),
        };
        let path = path.and_then(|path| {
            let relative = path.strip_prefix(root).ok()?;
            if relative.as_os_str().is_empty() {
                return Some(EntryPath::root());
            }
            EntryPath::new(
                relative
                    .iter()
                    .map(|part| part.as_bytes().to_vec())
                    .collect(),
            )
            .ok()
        });
        let issue = TreeIssue::Operation {
            path,
            reason: source.to_string(),
        };
        let mut report = Report {
            tree_failure: Some((issue, incompatible)),
            ..Report::default()
        };
        report.record_verified_capture(provenance);
        Self { source, report }
    }
}

#[derive(Debug)]
pub enum Error {
    Objects(level2::Error),
    Tree(Box<TreeFailure>),
}

impl From<level2::Error> for Error {
    fn from(error: level2::Error) -> Self {
        Self::Objects(error)
    }
}

/// Checks that this reader can restore every critical attribute before staging.
///
/// # Errors
/// Names the entry and key of the first unsupported critical attribute.
pub fn check_compatibility(checked: &CheckedParts) -> Result<(), Box<TreeFailure>> {
    for entry in checked.metadata.manifest.all_entries() {
        for (key, attribute) in &entry.metadata.extended {
            if attribute.class == Class::Critical {
                let reason = format!(
                    "unsupported critical attribute {} on {}",
                    key.as_str(),
                    entry.path
                );
                let issue = TreeIssue::Operation {
                    path: Some(entry.path.clone()),
                    reason: reason.clone(),
                };
                let report = Report {
                    tree_failure: Some((issue, true)),
                    acquisition_coverage: crate::fidelity::coverage(
                        checked.metadata.provenance.as_ref(),
                    ),
                    ..Report::default()
                };
                let source = PlatformError::Filesystem {
                    operation: "check manifest compatibility",
                    path: entry.path.to_string().into(),
                    field: dirt_platform::Field::Entry,
                    source: io::Error::new(io::ErrorKind::Unsupported, reason),
                };
                return Err(Box::new(TreeFailure { source, report }));
            }
        }
    }
    Ok(())
}

/// Allocation strategy for files with captured Linux data ranges.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SparsePolicy {
    /// Recreate the captured logical holes.
    #[default]
    Preserve,
    /// Write every byte and report the observed allocation against the map.
    Dense,
}

/// Root metadata and allocation options for a private restore.
#[derive(Clone, Copy, Debug, Default)]
pub struct Options<'a> {
    pub preserved_root: Option<&'a EntryMetadata>,
    pub sparse: SparsePolicy,
}

/// Verifies the record and linked bundles from staged metadata, then restores
/// and verifies the filesystem tree using the manifest as authority. The data
/// directory must be disposable private staging. Each downloaded blob is
/// released after its last materialized inode has been copied.
///
/// # Errors
/// Returns an error for missing or inconsistent objects or a failed restore.
pub fn materialize_verified(
    meta: &Path,
    data: &Path,
    record: &CaptureRecord,
    checked: &CheckedParts,
    output: &Path,
    durable: bool,
) -> Result<Report, Error> {
    materialize_verified_with_root(meta, data, record, checked, output, durable, None)
}

/// Materializes with preserved sparse ranges and optional target root metadata.
///
/// # Errors
/// Returns a verification or filesystem error.
pub fn materialize_verified_with_root(
    meta: &Path,
    data: &Path,
    record: &CaptureRecord,
    checked: &CheckedParts,
    output: &Path,
    durable: bool,
    preserved: Option<&EntryMetadata>,
) -> Result<Report, Error> {
    materialize_with_options(
        meta,
        data,
        record,
        checked,
        output,
        durable,
        Options {
            preserved_root: preserved,
            ..Options::default()
        },
    )
}

/// Materializes using the selected allocation and root metadata policies.
///
/// # Errors
/// Returns a verification or filesystem error.
pub fn materialize_with_options(
    meta: &Path,
    data: &Path,
    record: &CaptureRecord,
    checked: &CheckedParts,
    output: &Path,
    durable: bool,
    options: Options<'_>,
) -> Result<Report, Error> {
    level2::verify_downloaded_metadata(meta, record, checked)?;
    let manifest = &checked.metadata.manifest;
    verify_payloads(data, &blobs(manifest)?)?;
    check_compatibility(checked).map_err(|mut failure| {
        failure
            .report
            .record_verified_capture(checked.metadata.provenance.as_ref());
        Error::Tree(failure)
    })?;
    let mut report =
        materialize_payload(data, manifest, output, durable, options).map_err(|error| {
            Error::Tree(Box::new(TreeFailure::new(
                output,
                error,
                checked.metadata.provenance.as_ref(),
            )))
        })?;
    report.record_verified_capture(checked.metadata.provenance.as_ref());
    Ok(report)
}

/// Verifies the installed tree for a caller that already verified the native pair.
///
/// # Errors
/// Returns the underlying filesystem failure and fidelity evidence collected so far.
pub fn verify_installed(
    root: &Path,
    checked: &CheckedParts,
    denied: &BTreeSet<EntryPath>,
) -> Result<Report, Box<TreeFailure>> {
    verify_installed_with_root(root, checked, denied, None)
}

/// Verifies the installed trees and the optionally preserved root metadata.
///
/// # Errors
/// Returns compatibility and filesystem verification failures.
pub fn verify_installed_with_root(
    root: &Path,
    checked: &CheckedParts,
    denied: &BTreeSet<EntryPath>,
    preserved: Option<&EntryMetadata>,
) -> Result<Report, Box<TreeFailure>> {
    check_compatibility(checked).map_err(|mut failure| {
        failure
            .report
            .record_verified_capture(checked.metadata.provenance.as_ref());
        failure
    })?;
    let manifest = &checked.metadata.manifest;
    let provenance = checked.metadata.provenance.as_ref();
    let mut report =
        verify_tree::verify_fields_with_root(root, manifest, Some(&PlatformXattrs), preserved)
            .map_err(|error| Box::new(TreeFailure::new(root, error, provenance)))?;
    report.report_denied_devices(manifest, denied);
    report.record_verified_capture(provenance);
    Ok(report)
}

fn materialize_payload(
    data: &Path,
    manifest: &Manifest,
    output: &Path,
    durable: bool,
    options: Options<'_>,
) -> Result<Report, PlatformError> {
    let mut remaining = std::collections::HashMap::new();
    let mut linked = BTreeSet::new();
    for entry in manifest.entries() {
        if let EntryKind::RegularFile { digest, size } = &entry.kind
            && *size != 0
            && entry
                .metadata
                .hardlink_group
                .as_ref()
                .is_none_or(|key| linked.insert(key))
        {
            *remaining.entry(digest).or_insert(0_usize) += 1;
        }
    }
    let mut writable_shards = BTreeSet::new();
    let outcome = materialize::build_entries(
        manifest,
        output,
        durable,
        options.preserved_root,
        |entry, digest, size, path| {
            let invalid = || PlatformError::Filesystem {
                operation: "resolve verified payload",
                path: path.to_owned(),
                field: dirt_platform::Field::Content,
                source: io::ErrorKind::InvalidData.into(),
            };
            let (_, hex) = digest_parts(&digest.0).map_err(|_| invalid())?;
            let source = blob_path(data, &hex).ok_or_else(invalid)?;
            let uses = remaining.get_mut(digest).ok_or_else(invalid)?;
            match linux_data(&entry.metadata.extended, size) {
                Some(ranges) if options.sparse == SparsePolicy::Preserve => {
                    sparse::write_ranges(&source, path, size, &ranges)?;
                }
                Some(_) => {
                    sparse::write_ranges(&source, path, size, std::slice::from_ref(&(0..size)))?;
                }
                None => dirt_platform::copy_payload(&source, path)?,
            }
            *uses -= 1;
            if *uses == 0 {
                let shard = source.parent().ok_or_else(invalid)?;
                if writable_shards.insert(shard.to_owned()) {
                    // Restic readback restores the stored 0500 shard directories.
                    // Only the caller-owned native download needs write access.
                    dirt_platform::set_mode(shard, 0o700)?;
                }
                fs::remove_file(&source).map_err(|error| PlatformError::Filesystem {
                    operation: "release downloaded payload",
                    path: source,
                    field: dirt_platform::Field::Content,
                    source: error,
                })?;
                remaining.remove(digest);
            }
            Ok(())
        },
    )?;
    let mut report = verify_tree::verify_fields_with_root(
        output,
        manifest,
        Some(&PlatformXattrs),
        options.preserved_root,
    )?;
    report.report_denied_devices(manifest, &outcome.denied_devices);
    for application in outcome.metadata_failures {
        match application.field {
            dirt_platform::Field::Xattr(name) => {
                // For newly created inodes, a known application denial gives
                // a named difference even if the verifier cannot see the attribute.
                if matches!(
                    application.reason,
                    io::ErrorKind::PermissionDenied | io::ErrorKind::Unsupported
                ) {
                    report.unverified.retain(|difference| {
                        difference.path != application.path
                            || !matches!(&difference.field, Field::XattrVisibility { name: hidden } if hidden == &name)
                    });
                }
                report.difference(
                    &application.path,
                    Field::XattrApplication {
                        name,
                        operation: application.operation,
                        reason: application.reason,
                    },
                );
            }
            dirt_platform::Field::Ownership => {
                // The verifier reports expected and observed numeric owners.
            }
            field => report.difference(
                &application.path,
                Field::MetadataApplication {
                    field,
                    operation: application.operation,
                    reason: application.reason,
                },
            ),
        }
    }
    Ok(report)
}
