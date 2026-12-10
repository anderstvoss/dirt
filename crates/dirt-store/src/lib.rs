//! Local storage for canonical v1 records and manifests.
//!
//! The provisional layout under a caller-provided root is:
//!
//! ```text
//! ROOT/
//!   records/<capture-uuid>
//!   manifests/<algorithm>/<hex>
//! ```
//!
//! Capture UUIDs and digest hex use the lowercase forms from the encoding.
//! Records refer to manifests by full-state digest. Catalog rebuild reads only
//! records, even when a record's manifest is absent.
//!
//! A store assumes one writer and a caller-controlled root. Files prefixed
//! `.dirt-tmp-` are reserved for in-progress writes and ignored by readers.
//! Writes sync the file before rename and sync directories on Unix. Other
//! platforms have no portable directory sync through `std::fs`.
//!
//! A record's filename verifies its capture ID. Detecting a change that leaves
//! both canonical syntax and the capture ID intact would require an independent
//! record digest. A manifest's filename verifies its full-state digest.

mod files;

use std::{
    error::Error,
    fmt, io,
    path::{Path, PathBuf},
    str::{self, Utf8Error},
};

use dirt_core::{
    digest::FullStateDigest,
    encoding::{
        DecodeError, EncodeError, decode_manifest, decode_record, digest_parts, encode_manifest,
        encode_record,
    },
    graph::{CaptureRecord, Catalog, CatalogError},
    hash::HashAlgorithm,
    identity::{CaptureId, DatasetId},
    manifest::Manifest,
    state::full_state_digest,
};

/// An error reading or writing the local store.
#[derive(Debug)]
pub enum StoreError {
    Io(io::Error),
    Encode(EncodeError),
    InvalidUtf8 {
        path: PathBuf,
        source: Utf8Error,
    },
    Decode {
        path: PathBuf,
        source: DecodeError,
    },
    InvalidName(PathBuf),
    UnexpectedFileType(PathBuf),
    RecordIdMismatch {
        expected: CaptureId,
        actual: CaptureId,
    },
    ManifestDigestMismatch {
        expected: FullStateDigest,
        actual: FullStateDigest,
    },
    Conflict(PathBuf),
    Catalog(CatalogError),
}

impl fmt::Display for StoreError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(out, "{error}"),
            Self::Encode(error) => write!(out, "{error}"),
            Self::InvalidUtf8 { path, source } => write!(out, "{}: {source}", path.display()),
            Self::Decode { path, source } => write!(out, "{}: {source}", path.display()),
            Self::InvalidName(path) => write!(out, "noncanonical store name {}", path.display()),
            Self::UnexpectedFileType(path) => {
                write!(out, "unexpected file type at {}", path.display())
            }
            Self::RecordIdMismatch { expected, actual } => {
                write!(out, "record {expected} contains capture ID {actual}")
            }
            Self::ManifestDigestMismatch { expected, actual } => {
                write!(
                    out,
                    "manifest digest mismatch: expected {expected:?}, got {actual:?}"
                )
            }
            Self::Conflict(path) => {
                write!(out, "different bytes already stored at {}", path.display())
            }
            Self::Catalog(error) => write!(out, "{error}"),
        }
    }
}

impl Error for StoreError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Encode(error) => Some(error),
            Self::InvalidUtf8 { source, .. } => Some(source),
            Self::Decode { source, .. } => Some(source),
            Self::Catalog(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for StoreError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<EncodeError> for StoreError {
    fn from(error: EncodeError) -> Self {
        Self::Encode(error)
    }
}

/// A local store whose directories are created on the first write.
#[derive(Debug)]
pub struct Store {
    root: PathBuf,
    manifest_algorithm: HashAlgorithm,
}

impl Store {
    /// Uses the supplied algorithm for new manifests. Reads use the key's algorithm.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>, manifest_algorithm: HashAlgorithm) -> Self {
        Self {
            root: root.into(),
            manifest_algorithm,
        }
    }

    /// Writes a canonical record at its capture ID.
    ///
    /// # Errors
    ///
    /// Returns an encoding, I/O, file type, name or conflict error.
    pub fn put_record(&self, record: &CaptureRecord) -> Result<(), StoreError> {
        let text = encode_record(record)?;
        let dir = self.records();
        files::ensure_dir(&dir)?;
        files::put(&dir, &record.id().to_string(), text.as_bytes())
    }

    /// Writes a canonical manifest and returns its full-state digest.
    ///
    /// # Errors
    ///
    /// Returns an encoding, I/O, file type, name or conflict error.
    pub fn put_manifest(&self, manifest: &Manifest) -> Result<FullStateDigest, StoreError> {
        let text = encode_manifest(manifest)?;
        let digest = full_state_digest(manifest, self.manifest_algorithm)?;
        let (algorithm, hex) = digest_parts(&digest.0)?;
        let manifests = self.root.join("manifests");
        let dir = manifests.join(algorithm);
        files::ensure_dir(&manifests)?;
        files::ensure_dir(&dir)?;
        files::require_name(&manifests, algorithm)?;
        files::put(&dir, &hex, text.as_bytes())?;
        Ok(digest)
    }

    /// Reads a canonical record and verifies its capture ID.
    ///
    /// # Errors
    ///
    /// Returns an I/O, name, file type, decoding or record ID mismatch error.
    pub fn get_record(&self, id: CaptureId) -> Result<CaptureRecord, StoreError> {
        let dir = self.records();
        let path = files::require_name(&dir, &id.to_string())?;
        Self::read_record(&path, id)
    }

    /// Reads a canonical manifest and verifies its full-state digest.
    ///
    /// # Errors
    ///
    /// Returns an error for an invalid v1 key, a read or decoding failure,
    /// a noncanonical filename or a digest mismatch.
    pub fn get_manifest(&self, digest: &FullStateDigest) -> Result<Manifest, StoreError> {
        let (algorithm, hex) = digest_parts(&digest.0)?;
        let dir = files::require_name(&self.root.join("manifests"), algorithm)?;
        let path = files::require_name(&dir, &hex)?;
        let manifest = read_object(&path, decode_manifest)?;
        let actual = full_state_digest(&manifest, digest.0.algorithm)?;
        if &actual != digest {
            return Err(StoreError::ManifestDigestMismatch {
                expected: digest.clone(),
                actual,
            });
        }
        Ok(manifest)
    }

    /// Lists capture IDs by filename in ascending order. An absent records
    /// directory is empty. Use a record read to verify its contents.
    ///
    /// # Errors
    ///
    /// Returns an I/O, name or file type error.
    pub fn record_ids(&self) -> Result<Vec<CaptureId>, StoreError> {
        let mut ids = Vec::new();
        let dir = self.records();
        let entries = match files::read_dir(&dir) {
            Ok(entries) => entries,
            Err(StoreError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(ids);
            }
            Err(error) => return Err(error),
        };
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            if name
                .as_encoded_bytes()
                .starts_with(files::TEMP_PREFIX.as_bytes())
            {
                continue;
            }
            let id: CaptureId = name
                .to_str()
                .and_then(|name| {
                    name.parse()
                        .ok()
                        .filter(|id: &CaptureId| id.to_string() == name)
                })
                .ok_or_else(|| StoreError::InvalidName(entry.path()))?;
            if !entry.file_type()?.is_file() {
                return Err(StoreError::UnexpectedFileType(entry.path()));
            }
            ids.push(id);
        }
        ids.sort_unstable();
        Ok(ids)
    }

    /// Verifies records and rebuilds the catalog for the requested dataset.
    ///
    /// # Errors
    ///
    /// Returns listing and record verification errors, or catalog errors for
    /// the requested dataset.
    pub fn rebuild_catalog(&self, dataset: DatasetId) -> Result<Catalog, StoreError> {
        let mut catalog = Catalog::new(dataset);
        let dir = self.records();
        for id in self.record_ids()? {
            let record = Self::read_record(&dir.join(id.to_string()), id)?;
            if record.dataset() == dataset {
                catalog.insert(record).map_err(StoreError::Catalog)?;
            }
        }
        Ok(catalog)
    }

    fn records(&self) -> PathBuf {
        self.root.join("records")
    }

    fn read_record(path: &Path, id: CaptureId) -> Result<CaptureRecord, StoreError> {
        let record = read_object(path, decode_record)?;
        if record.id() != id {
            return Err(StoreError::RecordIdMismatch {
                expected: id,
                actual: record.id(),
            });
        }
        Ok(record)
    }
}

fn read_object<T>(
    path: &Path,
    decode: impl FnOnce(&str) -> Result<T, DecodeError>,
) -> Result<T, StoreError> {
    let bytes = files::read_file(path)?;
    let text = str::from_utf8(&bytes).map_err(|source| StoreError::InvalidUtf8 {
        path: path.into(),
        source,
    })?;
    decode(text).map_err(|source| StoreError::Decode {
        path: path.into(),
        source,
    })
}
