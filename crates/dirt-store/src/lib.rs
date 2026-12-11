//! Local storage for canonical v1 records, manifests, observations and provenance.
//!
//! The provisional layout under a caller-provided root is:
//!
//! ```text
//! ROOT/
//!   records/<capture-uuid>
//!   record-digests/<capture-uuid>
//!   manifests/<algorithm>/<hex>
//!   observations/<algorithm>/<hex>
//!   provenance/<algorithm>/<hex>
//! ```
//!
//! Capture UUIDs and digest hex use the lowercase forms from the encoding.
//! A record refers to a manifest by its full-state digest and may reference
//! observations and provenance by their own digests. Catalog rebuild requires only the records
//! and their digest sidecars.
//! Use [`Store::put_capture`] to validate and publish a complete set of these
//! objects. File payload storage is outside this API. A write interrupted
//! before record publication may leave unreferenced objects.
//!
//! The sidecar contains the tagged canonical v1 record digest and a trailing
//! LF. The record file is the publication point. Readers ignore an orphan
//! sidecar. A put can resume publication with the same digest. A different
//! digest conflicts and leaves the sidecar in place for crash recovery (#15).
//! Digest verification detects corruption and accidental edits. Authenticity
//! requires a separate mechanism because a party that can rewrite a record can
//! also rewrite its sidecar.
//!
//! The store assumes a caller-controlled root and a single writer for
//! multi-step operations. Atomic hard-link publication preserves existing
//! objects. When hard links are unsupported or denied, publication falls
//! back to rename and requires a single writer. Files prefixed `.dirt-tmp-`
//! are reserved for in-progress writes and ignored by readers. Files are synced
//! before publication, and directories are synced on Unix.

mod files;

use std::{
    error::Error,
    fmt, io,
    path::{Path, PathBuf},
    str::{self, Utf8Error},
};

use dirt_core::{
    capture::{CaptureError, validate_capture},
    digest::{DigestValue, FullStateDigest, ObservationsDigest, ProvenanceDigest, RecordDigest},
    encoding::{
        DecodeError, EncodeError, decode_digest, decode_manifest, decode_observations,
        decode_provenance, decode_record, digest_parts, encode_manifest, encode_observations,
        encode_provenance, encode_record,
    },
    graph::{CaptureRecord, Catalog, CatalogError},
    hash::HashAlgorithm,
    identity::{CaptureId, DatasetId},
    manifest::Manifest,
    observations::Observations,
    provenance::Provenance,
    state::{full_state_digest, observations_digest, provenance_digest, record_digest},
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
    MissingRecordDigest(CaptureId),
    InvalidRecordDigest(PathBuf),
    RecordDigestMismatch {
        id: CaptureId,
        expected: RecordDigest,
        actual: RecordDigest,
    },
    ManifestDigestMismatch {
        expected: FullStateDigest,
        actual: FullStateDigest,
    },
    ObservationsDigestMismatch {
        expected: ObservationsDigest,
        actual: ObservationsDigest,
    },
    ProvenanceDigestMismatch {
        expected: ProvenanceDigest,
        actual: ProvenanceDigest,
    },
    MissingCaptureProvenance {
        id: CaptureId,
        digest: ProvenanceDigest,
    },
    MissingCaptureRecord(CaptureId),
    MissingCaptureManifest {
        id: CaptureId,
        digest: FullStateDigest,
    },
    MissingCaptureObservations {
        id: CaptureId,
        digest: ObservationsDigest,
    },
    InconsistentCapture {
        id: CaptureId,
        source: CaptureError,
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
            Self::MissingRecordDigest(id) => write!(out, "missing digest for record {id}"),
            Self::InvalidRecordDigest(path) => {
                write!(out, "invalid record digest at {}", path.display())
            }
            Self::RecordDigestMismatch {
                id,
                expected,
                actual,
            } => {
                write!(
                    out,
                    "record {id} digest mismatch: expected {expected}, got {actual}"
                )
            }
            Self::ManifestDigestMismatch { expected, actual } => {
                write!(
                    out,
                    "manifest digest mismatch: expected {expected}, got {actual}"
                )
            }
            Self::ObservationsDigestMismatch { expected, actual } => {
                write!(
                    out,
                    "observations digest mismatch: expected {expected}, got {actual}"
                )
            }
            Self::ProvenanceDigestMismatch { expected, actual } => write!(
                out,
                "provenance digest mismatch: expected {expected}, got {actual}"
            ),
            Self::MissingCaptureProvenance { id, digest } => {
                write!(out, "missing provenance {digest} for capture {id}")
            }
            Self::MissingCaptureRecord(id) => write!(out, "missing record for capture {id}"),
            Self::MissingCaptureManifest { id, digest } => {
                write!(out, "missing manifest {digest} for capture {id}")
            }
            Self::MissingCaptureObservations { id, digest } => {
                write!(out, "missing observations {digest} for capture {id}")
            }
            Self::InconsistentCapture { id, source } => write!(out, "capture {id}: {source}"),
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
            Self::InconsistentCapture { source, .. } => Some(source),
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

/// The record, manifest and optional objects returned by a complete read.
#[derive(Debug, Eq, PartialEq)]
pub struct Capture {
    pub record: CaptureRecord,
    pub manifest: Manifest,
    pub observations: Option<Observations>,
    pub provenance: Option<Provenance>,
}

/// A local store whose directories are created on the first write.
#[derive(Debug)]
pub struct Store {
    root: PathBuf,
    algorithm: HashAlgorithm,
}

impl Store {
    /// Uses the supplied algorithm for new manifest keys, observations keys and record digests.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>, algorithm: HashAlgorithm) -> Self {
        Self {
            root: root.into(),
            algorithm,
        }
    }

    /// Writes the digest sidecar and publishes the canonical record at its capture ID.
    ///
    /// This operation supports record-only history. Use [`Self::put_capture`]
    /// to guarantee that the referenced objects exist and agree.
    ///
    /// # Errors
    ///
    /// Returns an encoding, I/O, file type, verification or conflict error.
    pub fn put_record(&self, record: &CaptureRecord) -> Result<(), StoreError> {
        let text = encode_record(record)?;
        let id = record.id();
        let name = id.to_string();
        let digest = record_digest(record, self.algorithm)?;
        let (algorithm, hex) = digest_parts(&digest.0)?;
        let sidecar = format!("{algorithm}:{hex}\n");
        let records = self.records();
        let digests = self.record_digests();
        files::ensure_dir(&records)?;
        match files::check_file(&records.join(&name)) {
            Ok(()) => {
                // A published record with no sidecar is damaged, so do not
                // create a sidecar from the caller's proposed bytes.
                match files::check_dir(&digests).and_then(|()| {
                    files::matches_existing(&digests.join(&name), sidecar.as_bytes())
                }) {
                    Ok(true) => {}
                    Ok(false) => return Err(StoreError::MissingRecordDigest(id)),
                    Err(StoreError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                        return Err(StoreError::MissingRecordDigest(id));
                    }
                    Err(error) => return Err(error),
                }
            }
            Err(StoreError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                files::ensure_dir(&digests)?;
                files::put(&digests, &name, sidecar.as_bytes())?;
                // Another writer may have created the sidecar directory.
                files::sync_dir(&self.root)?;
            }
            Err(error) => return Err(error),
        }
        files::put(&records, &name, text.as_bytes())
    }

    /// Validates the capture and writes its objects before publishing the record.
    ///
    /// Object keys use the algorithms named by the record. The record digest
    /// sidecar uses this store's configured algorithm.
    ///
    /// # Errors
    ///
    /// Returns a consistency, encoding, I/O, file type or publication error.
    pub fn put_capture(
        &self,
        record: &CaptureRecord,
        manifest: &Manifest,
        observations: Option<&Observations>,
        provenance: Option<&Provenance>,
    ) -> Result<(), StoreError> {
        validate_capture(record, manifest, observations, provenance).map_err(|source| {
            StoreError::InconsistentCapture {
                id: record.id(),
                source,
            }
        })?;
        self.put_addressed("manifests", &record.state().0, &encode_manifest(manifest)?)?;
        if let (Some(digest), Some(observations)) = (record.observations(), observations) {
            self.put_addressed(
                "observations",
                &digest.0,
                &encode_observations(observations)?,
            )?;
        }
        if let (Some(digest), Some(provenance)) = (record.provenance(), provenance) {
            self.put_addressed("provenance", &digest.0, &encode_provenance(provenance)?)?;
        }
        // Persist the object directories before the record can point to them.
        files::sync_dir(&self.root)?;
        self.put_record(record)
    }

    /// Reads and verifies a capture's record and the objects referenced by it.
    ///
    /// # Errors
    ///
    /// Returns a typed error for missing referenced objects or inconsistency.
    /// Other errors from reading or verifying individual objects are preserved.
    pub fn get_capture(&self, id: CaptureId) -> Result<Capture, StoreError> {
        let record = match self.get_record(id) {
            Err(StoreError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                return Err(StoreError::MissingCaptureRecord(id));
            }
            result => result?,
        };
        let state = record.state();
        let manifest = match self.get_manifest(state) {
            Err(StoreError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                return Err(StoreError::MissingCaptureManifest {
                    id,
                    digest: state.clone(),
                });
            }
            result => result?,
        };
        let observations = match record.observations() {
            Some(digest) => match self.get_observations(digest) {
                Ok(observations) => Some(observations),
                Err(StoreError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                    return Err(StoreError::MissingCaptureObservations {
                        id,
                        digest: digest.clone(),
                    });
                }
                Err(error) => return Err(error),
            },
            None => None,
        };
        let provenance = match record.provenance() {
            Some(digest) => match self.get_provenance(digest) {
                Ok(value) => Some(value),
                Err(StoreError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                    return Err(StoreError::MissingCaptureProvenance {
                        id,
                        digest: digest.clone(),
                    });
                }
                Err(error) => return Err(error),
            },
            None => None,
        };
        validate_capture(
            &record,
            &manifest,
            observations.as_ref(),
            provenance.as_ref(),
        )
        .map_err(|source| StoreError::InconsistentCapture { id, source })?;
        Ok(Capture {
            record,
            manifest,
            observations,
            provenance,
        })
    }

    /// Writes a canonical manifest and returns its full-state digest.
    ///
    /// # Errors
    ///
    /// Returns an encoding, I/O, file type, name or conflict error.
    pub fn put_manifest(&self, manifest: &Manifest) -> Result<FullStateDigest, StoreError> {
        let text = encode_manifest(manifest)?;
        let digest = full_state_digest(manifest, self.algorithm)?;
        self.put_addressed("manifests", &digest.0, &text)?;
        Ok(digest)
    }

    /// Writes canonical observations and returns their digest.
    ///
    /// # Errors
    ///
    /// Returns an encoding, I/O, file type, name or conflict error.
    pub fn put_observations(
        &self,
        observations: &Observations,
    ) -> Result<ObservationsDigest, StoreError> {
        let text = encode_observations(observations)?;
        let digest = observations_digest(observations, self.algorithm)?;
        self.put_addressed("observations", &digest.0, &text)?;
        Ok(digest)
    }

    fn put_addressed(
        &self,
        kind: &str,
        digest: &DigestValue,
        text: &str,
    ) -> Result<(), StoreError> {
        let (algorithm, hex) = digest_parts(digest)?;
        let objects = self.root.join(kind);
        let dir = objects.join(algorithm);
        files::ensure_dir(&objects)?;
        files::ensure_dir(&dir)?;
        files::put(&dir, &hex, text.as_bytes())?;
        // A prior attempt may have created the algorithm directory but
        // stopped before syncing its entry in the parent.
        Ok(files::sync_dir(&objects)?)
    }

    /// Reads a canonical record and verifies its capture ID and digest.
    ///
    /// # Errors
    ///
    /// Returns an I/O, file type, decoding or record verification error.
    pub fn get_record(&self, id: CaptureId) -> Result<CaptureRecord, StoreError> {
        let dir = self.records();
        files::check_dir(&dir)?;
        self.read_record(&dir, id)
    }

    /// Reads a canonical manifest and verifies its full-state digest.
    ///
    /// # Errors
    ///
    /// Returns an error for an invalid v1 key, a read or decoding failure,
    /// or a digest mismatch.
    pub fn get_manifest(&self, digest: &FullStateDigest) -> Result<Manifest, StoreError> {
        let path = self.addressed_path("manifests", &digest.0)?;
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

    /// Reads canonical observations and verifies their digest.
    ///
    /// # Errors
    ///
    /// Returns an error for an invalid v1 key, a read or decoding failure,
    /// or a digest mismatch.
    pub fn get_observations(
        &self,
        digest: &ObservationsDigest,
    ) -> Result<Observations, StoreError> {
        let path = self.addressed_path("observations", &digest.0)?;
        let observations = read_object(&path, decode_observations)?;
        let actual = observations_digest(&observations, digest.0.algorithm)?;
        if &actual != digest {
            return Err(StoreError::ObservationsDigestMismatch {
                expected: digest.clone(),
                actual,
            });
        }
        Ok(observations)
    }

    /// Writes canonical provenance and returns its digest.
    /// # Errors
    /// Returns an encoding, I/O, file type, name or conflict error.
    pub fn put_provenance(&self, provenance: &Provenance) -> Result<ProvenanceDigest, StoreError> {
        let text = encode_provenance(provenance)?;
        let digest = provenance_digest(provenance, self.algorithm)?;
        self.put_addressed("provenance", &digest.0, &text)?;
        Ok(digest)
    }

    /// Reads canonical provenance and verifies its digest.
    /// # Errors
    /// Returns an error for an invalid key, a read or decoding failure, or a digest mismatch.
    pub fn get_provenance(&self, digest: &ProvenanceDigest) -> Result<Provenance, StoreError> {
        let path = self.addressed_path("provenance", &digest.0)?;
        let provenance = read_object(&path, decode_provenance)?;
        let actual = provenance_digest(&provenance, digest.0.algorithm)?;
        if &actual != digest {
            return Err(StoreError::ProvenanceDigestMismatch {
                expected: digest.clone(),
                actual,
            });
        }
        Ok(provenance)
    }

    fn addressed_path(&self, kind: &str, digest: &DigestValue) -> Result<PathBuf, StoreError> {
        let (algorithm, hex) = digest_parts(digest)?;
        let objects = self.root.join(kind);
        files::check_dir(&objects)?;
        let dir = objects.join(algorithm);
        files::check_dir(&dir)?;
        Ok(dir.join(hex))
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

    /// Rebuilds the catalog from records and their digest sidecars alone.
    ///
    /// # Errors
    ///
    /// Returns listing and record verification errors, or catalog errors for
    /// the requested dataset.
    pub fn rebuild_catalog(&self, dataset: DatasetId) -> Result<Catalog, StoreError> {
        let mut catalog = Catalog::new(dataset);
        let dir = self.records();
        for id in self.record_ids()? {
            let record = self.read_record(&dir, id)?;
            if record.dataset() == dataset {
                catalog.insert(record).map_err(StoreError::Catalog)?;
            }
        }
        Ok(catalog)
    }

    fn records(&self) -> PathBuf {
        self.root.join("records")
    }

    fn record_digests(&self) -> PathBuf {
        self.root.join("record-digests")
    }

    fn read_record(&self, records: &Path, id: CaptureId) -> Result<CaptureRecord, StoreError> {
        let name = id.to_string();
        let record = read_object(&records.join(&name), decode_record)?;
        if record.id() != id {
            return Err(StoreError::RecordIdMismatch {
                expected: id,
                actual: record.id(),
            });
        }
        self.verify_record_digest(&record, &name)?;
        Ok(record)
    }

    fn verify_record_digest(&self, record: &CaptureRecord, name: &str) -> Result<(), StoreError> {
        let dir = self.record_digests();
        let path = dir.join(name);
        let bytes = match files::check_dir(&dir).and_then(|()| files::read_file(&path)) {
            Err(StoreError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                return Err(StoreError::MissingRecordDigest(record.id()));
            }
            result => result?,
        };
        let expected = str::from_utf8(&bytes)
            .ok()
            .and_then(|text| text.strip_suffix('\n'))
            .and_then(|token| decode_digest(token).ok())
            .map(RecordDigest)
            .ok_or(StoreError::InvalidRecordDigest(path))?;
        let actual = record_digest(record, expected.0.algorithm)?;
        if actual != expected {
            return Err(StoreError::RecordDigestMismatch {
                id: record.id(),
                expected,
                actual,
            });
        }
        Ok(())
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
