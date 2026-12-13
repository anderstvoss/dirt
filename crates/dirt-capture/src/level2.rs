//! Shared level-2 capture layout and verified reconstruction.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
};

use dirt_core::{
    capture::{CaptureMetadata, validate_capture},
    digest::ContentDigest,
    encoding::{
        DecodeError, EncodeError, decode_digest, decode_record, digest_parts, encode_record,
    },
    graph::CaptureRecord,
    hash::HashAlgorithm,
    manifest::{EntryKind, Manifest},
    part::{Part, PartForm, PartKind, StoredPart},
    state::record_digest,
};
use dirt_platform::{PlatformError, materialize};

use crate::{
    PayloadSpool,
    verify_tree::{self, Field, PlatformXattrs, Report},
};

// Preserve the native README blob for captures using the original entry kinds.
pub const RESTIC_README: &str = include_str!("../RECOVERY-LEGACY.txt");
const SPECIAL_FILES_README: &str = include_str!("../RECOVERY.txt");

#[must_use]
pub fn has_special_files(manifest: &Manifest) -> bool {
    manifest
        .entries()
        .iter()
        .any(|entry| matches!(entry.kind, EntryKind::Fifo | EntryKind::Device { .. }))
}

#[must_use]
pub fn recovery_readme(manifest: &Manifest) -> &'static str {
    if has_special_files(manifest) {
        SPECIAL_FILES_README
    } else {
        RESTIC_README
    }
}

#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    Platform(PlatformError),
    Encode(EncodeError),
    Decode(DecodeError),
    Protocol(&'static str),
    MissingSpoolBlob(String),
    BlobSize {
        digest: String,
        expected: u64,
        actual: u64,
    },
    BlobDigest {
        expected: String,
        actual: String,
    },
    InvalidMetadata(&'static str, String),
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<PlatformError> for Error {
    fn from(error: PlatformError) -> Self {
        Self::Platform(error)
    }
}

impl From<EncodeError> for Error {
    fn from(error: EncodeError) -> Self {
        Self::Encode(error)
    }
}

impl From<DecodeError> for Error {
    fn from(error: DecodeError) -> Self {
        Self::Decode(error)
    }
}

pub struct Blob<'a> {
    digest: &'a ContentDigest,
    pub size: u64,
}

pub type Blobs<'a> = BTreeMap<String, Blob<'a>>;

/// Enumerates nonempty payloads in the layout.
///
/// # Errors
/// Rejects invalid digests and inconsistent sizes.
pub fn blobs(manifest: &Manifest) -> Result<Blobs<'_>, Error> {
    let mut result = Blobs::new();
    for entry in manifest.entries() {
        if let EntryKind::RegularFile { size, digest } = &entry.kind {
            if *size == 0 {
                continue;
            }
            let (_, hex) = digest_parts(&digest.0)?;
            let blob = result.entry(hex.clone()).or_insert(Blob {
                digest,
                size: *size,
            });
            if blob.size != *size {
                return Err(Error::BlobSize {
                    digest: hex,
                    expected: blob.size,
                    actual: *size,
                });
            }
        }
    }
    Ok(result)
}

/// Returns the layout path for a canonical SHA-256 digest.
#[must_use]
pub fn blob_path(data: &Path, hex: &str) -> Option<PathBuf> {
    (hex.len() == 64
        && hex
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
    .then(|| data.join(&hex[..2]).join(hex))
}

/// Returns the exact metadata names for the given role.
#[must_use]
pub fn expected_meta(capture: bool, complete: bool) -> BTreeSet<String> {
    let mut names: BTreeSet<_> = ["record", "record.digest"].map(str::to_owned).into();
    if complete {
        names.extend(["README", "filesystem"].map(str::to_owned));
        if capture {
            names.insert("capture".to_owned());
        }
    }
    names
}

/// Copies and verifies the payload spool in layout order.
///
/// # Errors
/// Rejects absent or inconsistent payloads and reports I/O failures.
pub fn stage(spool: &PayloadSpool, data: &Path, blobs: &Blobs<'_>) -> Result<(), Error> {
    let mut current_shard = None;
    fs::create_dir(data)?;
    for (hex, blob) in blobs {
        let path = blob_path(data, hex).ok_or(Error::Protocol("blob name"))?;
        let shard = path.parent().ok_or(Error::Protocol("blob shard"))?;
        if current_shard.as_deref() != Some(shard) {
            fs::create_dir(shard)?;
            current_shard = Some(shard.to_path_buf());
        }
        let missing = || Error::MissingSpoolBlob(blob.digest.to_string());
        let source = spool.blob_path(blob.digest).ok_or_else(missing)?;
        match fs::symlink_metadata(&source) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Err(missing()),
            result => {
                result?;
            }
        }
        dirt_platform::copy_payload(&source, &path)?;
        verify_blob(&path, blob)?;
    }
    Ok(())
}

fn verify_blob(path: &Path, blob: &Blob<'_>) -> Result<(), Error> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() {
        return Err(
            io::Error::new(io::ErrorKind::InvalidData, "blob is not a regular file").into(),
        );
    }
    if metadata.len() != blob.size {
        return Err(Error::BlobSize {
            digest: blob.digest.to_string(),
            expected: blob.size,
            actual: metadata.len(),
        });
    }
    let actual = verify_tree::file_digest(path, &blob.digest.0)?;
    if actual != blob.digest.0 {
        return Err(Error::BlobDigest {
            expected: blob.digest.to_string(),
            actual: actual.to_string(),
        });
    }
    Ok(())
}

/// Checks the length and digest of every required payload.
///
/// # Errors
/// Rejects missing or inconsistent payloads and reports I/O failures.
pub fn verify_payloads(data: &Path, blobs: &Blobs<'_>) -> Result<(), Error> {
    for (hex, blob) in blobs {
        verify_blob(
            &blob_path(data, hex).ok_or(Error::Protocol("blob name"))?,
            blob,
        )?;
    }
    Ok(())
}

/// Writes the record-only metadata file set.
///
/// # Errors
/// Returns an encoding or I/O error.
pub fn write_record(meta: &Path, record: &CaptureRecord, bytes: &str) -> Result<(), Error> {
    fs::create_dir(meta)?;
    fs::write(meta.join("record"), bytes)?;
    fs::write(meta.join("record.digest"), sidecar(record)?)?;
    Ok(())
}

/// Writes the canonical bundle bytes under the part name.
///
/// # Errors
/// Returns an encoding or I/O error.
pub fn write_bundle(meta: &Path, part: &Part) -> Result<(), Error> {
    let StoredPart::Bundle(bytes) = part.store(PartForm::Bundle) else {
        return Err(Error::Protocol("bundle storage form"));
    };
    Ok(fs::write(meta.join(part.kind().name()), bytes)?)
}

fn sidecar(record: &CaptureRecord) -> Result<String, Error> {
    let digest = record_digest(record, HashAlgorithm::Sha256)?;
    let (algorithm, hex) = digest_parts(&digest.0)?;
    Ok(format!("{algorithm}:{hex}\n"))
}

pub struct CheckedParts {
    pub filesystem: Part,
    pub capture: Option<Part>,
    pub metadata: CaptureMetadata,
}

/// Checks canonical bundles and their links to the record.
///
/// # Errors
/// Rejects inconsistent or invalid metadata.
pub fn validate_objects(
    record: &CaptureRecord,
    filesystem: Vec<u8>,
    capture: Option<Vec<u8>>,
) -> Result<CheckedParts, Error> {
    let read = |bytes, kind: PartKind| {
        StoredPart::Bundle(bytes)
            .decode(kind)
            .map_err(|error| Error::InvalidMetadata(kind.name(), error.to_string()))
    };
    let filesystem = read(filesystem, PartKind::Filesystem)?;
    let capture = capture
        .map(|bytes| read(bytes, PartKind::Capture))
        .transpose()?;
    let metadata = validate_capture(record, &filesystem, capture.as_ref())
        .map_err(|error| Error::InvalidMetadata("capture objects", error.to_string()))?;
    Ok(CheckedParts {
        filesystem,
        capture,
        metadata,
    })
}

/// Verifies the record and linked bundles from staged metadata, then restores
/// and verifies the filesystem tree using the manifest as authority.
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
    verify_downloaded_metadata(meta, record, checked)?;
    materialize_payload(data, &checked.metadata.manifest, output, durable)
}

/// Verifies downloaded logical objects without materializing a filesystem.
///
/// # Errors
/// Returns an error if the downloaded record, parts or payload bytes differ.
pub fn verify_download(
    meta: &Path,
    data: &Path,
    record: &CaptureRecord,
    checked: &CheckedParts,
) -> Result<(), Error> {
    verify_downloaded_metadata(meta, record, checked)?;
    verify_payloads(data, &blobs(&checked.metadata.manifest)?)
}

fn verify_downloaded_metadata(
    meta: &Path,
    record: &CaptureRecord,
    checked: &CheckedParts,
) -> Result<(), Error> {
    let stored = fs::read(meta.join("record"))?;
    let sidecar = fs::read(meta.join("record.digest"))?;
    let restored = decode_record_copy(&stored, &sidecar)?;
    if record != &restored {
        return Err(Error::InvalidMetadata("record", "unexpected record".into()));
    }
    let filesystem = fs::read(meta.join("filesystem"))?;
    let capture = record
        .capture()
        .map(|_| fs::read(meta.join("capture")))
        .transpose()?;
    let restored = validate_objects(record, filesystem, capture)?;
    if restored.filesystem != checked.filesystem || restored.capture != checked.capture {
        return Err(Error::InvalidMetadata(
            "metadata",
            "unexpected metadata parts".into(),
        ));
    }
    Ok(())
}

fn materialize_payload(
    data: &Path,
    manifest: &Manifest,
    output: &Path,
    durable: bool,
) -> Result<Report, Error> {
    verify_payloads(data, &blobs(manifest)?)?;
    let payload = |digest: &dirt_core::digest::ContentDigest| {
        let (_, hex) = digest_parts(&digest.0).ok()?;
        blob_path(data, &hex)
    };
    let outcome = if durable {
        materialize::durable_from_manifest(manifest, payload, output)
    } else {
        materialize::from_manifest(manifest, payload, output)
    }?;
    let mut report = verify_tree::verify(output, manifest, &PlatformXattrs)?;
    report.report_denied_devices(manifest, &outcome.denied_devices);
    for application in outcome.metadata_failures {
        match application.field {
            dirt_platform::Field::Xattr(name) => report.difference(
                &application.path,
                Field::XattrApplication {
                    name,
                    operation: application.operation,
                    reason: application.reason,
                },
            ),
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

/// Decodes canonical record bytes and validates the companion digest.
///
/// # Errors
/// Rejects invalid encoding, noncanonical bytes and mismatched digests.
pub fn decode_record_copy(bytes: &[u8], digest: &[u8]) -> Result<CaptureRecord, Error> {
    let utf8 = |error: std::str::Utf8Error| Error::InvalidMetadata("record", error.to_string());
    let token = std::str::from_utf8(digest)
        .map_err(utf8)?
        .strip_suffix('\n')
        .ok_or(Error::Protocol("record digest newline"))?;
    let expected = decode_digest(token)
        .map_err(|error| Error::InvalidMetadata("record digest", format!("{error:?}")))?;
    let record = decode_record(std::str::from_utf8(bytes).map_err(utf8)?)?;
    if expected != record_digest(&record, expected.algorithm)?.0
        || bytes != encode_record(&record)?.as_bytes()
    {
        return Err(Error::InvalidMetadata(
            "record",
            "record digest or canonical bytes mismatch".into(),
        ));
    }
    Ok(record)
}

/// Writes the level-2 complete metadata file set.
///
/// # Errors
/// Returns an encoding or I/O error if any file cannot be written.
pub fn write_complete(
    meta: &Path,
    record: &CaptureRecord,
    bytes: &str,
    filesystem: &Part,
    capture: Option<&Part>,
    readme: &str,
) -> Result<(), Error> {
    write_record(meta, record, bytes)?;
    write_bundle(meta, filesystem)?;
    fs::write(meta.join("README"), readme)?;
    if let Some(capture) = capture {
        write_bundle(meta, capture)?;
    }
    Ok(())
}
