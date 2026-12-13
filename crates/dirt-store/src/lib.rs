//! Local storage for canonical v1 capture objects.
//!
//! Each capture has its own directory under `captures/<uuid>`. The record
//! digest sidecar reserves the capture ID, and the record is published last.
//! A matching sidecar permits retry. A conflicting sidecar is left for #15.
//! Catalog rebuild reads only published records and their sidecars.

mod files;

use std::{
    error::Error,
    fmt, fs, io,
    path::{Path, PathBuf},
    str::{self, Utf8Error},
};

use dirt_core::{
    capture::{CaptureError, CaptureMetadata, validate_capture},
    digest::RecordDigest,
    encoding::{DecodeError, EncodeError, decode_digest, decode_record, encode_record},
    graph::{CaptureRecord, Catalog, CatalogError},
    hash::HashAlgorithm,
    identity::{CaptureId, DatasetId},
    part::{Part, PartError, PartForm, PartKind, StoredPart},
    state::record_digest,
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
    Part {
        path: PathBuf,
        source: PartError,
    },
    MissingCaptureRecord(CaptureId),
    MissingPart {
        id: CaptureId,
        kind: PartKind,
    },
    UnexpectedPart {
        id: CaptureId,
        kind: PartKind,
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
            Self::Part { path, source } => write!(out, "{}: {source}", path.display()),
            Self::MissingCaptureRecord(id) => write!(out, "missing record for capture {id}"),
            Self::MissingPart { id, kind } => {
                write!(out, "missing {} part for capture {id}", kind.name())
            }
            Self::UnexpectedPart { id, kind } => {
                write!(out, "unexpected {} part for capture {id}", kind.name())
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
            Self::Part { source, .. } => Some(source),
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

/// A complete, verified capture, including opaque ancillary sections.
#[derive(Debug, Eq, PartialEq)]
pub struct Capture {
    pub record: CaptureRecord,
    pub filesystem: Part,
    pub capture: Option<Part>,
    pub metadata: CaptureMetadata,
}

/// A local store whose directories are created on the first write.
#[derive(Debug)]
pub struct Store {
    root: PathBuf,
    algorithm: HashAlgorithm,
    form: PartForm,
}

impl Store {
    /// Uses the supplied algorithm for the record digest sidecar.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>, algorithm: HashAlgorithm) -> Self {
        Self {
            root: root.into(),
            algorithm,
            form: PartForm::Bundle,
        }
    }

    /// Selects the form used when publishing new parts. Reads accept either form.
    #[must_use]
    pub fn with_part_form(mut self, form: PartForm) -> Self {
        self.form = form;
        self
    }

    /// Publishes a canonical record for record-only history.
    ///
    /// # Errors
    /// Returns an encoding, I/O, file type, verification or conflict error.
    pub fn put_record(&self, record: &CaptureRecord) -> Result<(), StoreError> {
        let text = encode_record(record)?;
        let dir = self.reserve_record(record, text.as_bytes())?;
        files::put(&dir, "record", text.as_bytes())
    }

    /// Validates and writes the metadata parts, then publishes the record.
    ///
    /// # Errors
    /// Returns a consistency, encoding, I/O, file type or publication error.
    pub fn put_capture(
        &self,
        record: &CaptureRecord,
        filesystem: &Part,
        capture: Option<&Part>,
    ) -> Result<(), StoreError> {
        let id = record.id();
        validate_capture(record, filesystem, capture)
            .map_err(|source| StoreError::InconsistentCapture { id, source })?;
        let text = encode_record(record)?;
        let dir = self.reserve_record(record, text.as_bytes())?;
        if let Some(capture) = capture {
            self.put_part(&dir, capture)?;
        } else if files::metadata(&dir.join(PartKind::Capture.name()))?.is_some() {
            return Err(StoreError::UnexpectedPart {
                id,
                kind: PartKind::Capture,
            });
        }
        self.put_part(&dir, filesystem)?;
        files::put(&dir, "record", text.as_bytes())
    }

    /// Atomically commits a whole verified capture prepared in a private store
    /// on the same filesystem. A collision is accepted only if all objects match.
    /// The observer runs after a successful rename and before the directory syncs.
    ///
    /// # Errors
    /// Returns a verification, conflict, no-replace rename, or sync error.
    #[cfg(target_os = "linux")]
    pub fn install_staged_capture(
        &self,
        staged: &Self,
        id: CaptureId,
        installed: impl FnOnce(),
    ) -> Result<(), StoreError> {
        use dirt_platform::durable;

        let capture = staged.get_capture(id)?;
        let name = id.to_string();
        let source = staged.captures();
        let target = self.captures();
        files::ensure_dir(&target)?;
        match durable::rename_new(&source.join(&name), &target.join(&name)) {
            Ok(()) => {
                installed();
                durable::sync_dir(&target)?;
                durable::sync_dir(&source)?;
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                let existing = self.get_capture(id)?;
                if existing.record != capture.record
                    || existing.filesystem != capture.filesystem
                    || existing.capture != capture.capture
                {
                    return Err(StoreError::Conflict(target.join(name)));
                }
                durable::sync_dir(&target)?;
            }
            Err(error) => return Err(error.into()),
        }
        Ok(())
    }

    fn reserve_record(&self, record: &CaptureRecord, bytes: &[u8]) -> Result<PathBuf, StoreError> {
        let id = record.id();
        let dir = self.captures().join(id.to_string());
        let digest = record_digest(record, self.algorithm)?;
        let sidecar = format!("{digest}\n");
        files::ensure_dir(&dir)?;
        if files::metadata(&dir.join("record"))?.is_some() {
            files::check_file(&dir.join("record"))?;
            if !files::matches_existing(&dir.join("record.digest"), sidecar.as_bytes())? {
                return Err(StoreError::MissingRecordDigest(id));
            }
            files::matches_existing(&dir.join("record"), bytes)?;
        }
        files::put(&dir, "record.digest", sidecar.as_bytes())?;
        files::sync_dir(&self.captures())?;
        files::sync_dir(&self.root)?;
        Ok(dir)
    }

    fn put_part(&self, dir: &Path, part: &Part) -> Result<(), StoreError> {
        let name = part.kind().name();
        let path = dir.join(name);
        if let Some(existing) = read_part(&path, part.kind())? {
            if existing == *part {
                return Ok(files::sync_dir(dir)?);
            }
            return Err(StoreError::Conflict(path));
        }
        match part.store(self.form) {
            StoredPart::Bundle(bytes) => files::put(dir, name, &bytes),
            StoredPart::Piecewise(sections) => files::put_directory(dir, name, &sections),
        }
        .or_else(|error| {
            // A writer publishing the same reserved record may have chosen
            // the other form. Accept only the exact same logical part.
            if read_part(&path, part.kind())?.as_ref() == Some(part) {
                Ok(files::sync_dir(dir)?)
            } else {
                Err(error)
            }
        })
    }

    /// Flushes the namespace after verifying an atomically installed capture.
    ///
    /// # Errors
    /// Returns verification and directory sync errors.
    #[cfg(target_os = "linux")]
    pub fn sync_installed_capture(&self, id: CaptureId) -> Result<Capture, StoreError> {
        let capture = self.get_capture(id)?;
        files::sync_dir(&self.captures())?;
        Ok(capture)
    }

    /// Reads and verifies a capture's record and referenced parts.
    ///
    /// # Errors
    /// Returns a typed error for missing objects or an inconsistent capture.
    pub fn get_capture(&self, id: CaptureId) -> Result<Capture, StoreError> {
        let record = match self.get_record(id) {
            Err(StoreError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                return Err(StoreError::MissingCaptureRecord(id));
            }
            result => result?,
        };
        let dir = self.captures().join(id.to_string());
        let filesystem = read_part(&dir.join("filesystem"), PartKind::Filesystem)?.ok_or(
            StoreError::MissingPart {
                id,
                kind: PartKind::Filesystem,
            },
        )?;
        let capture = read_part(&dir.join("capture"), PartKind::Capture)?;
        if record.capture().is_some() && capture.is_none() {
            return Err(StoreError::MissingPart {
                id,
                kind: PartKind::Capture,
            });
        }
        let metadata = validate_capture(&record, &filesystem, capture.as_ref())
            .map_err(|source| StoreError::InconsistentCapture { id, source })?;
        Ok(Capture {
            record,
            filesystem,
            capture,
            metadata,
        })
    }

    /// Reads a canonical record and verifies its capture ID and digest.
    ///
    /// # Errors
    /// Returns an I/O, file type, decoding or record verification error.
    pub fn get_record(&self, id: CaptureId) -> Result<CaptureRecord, StoreError> {
        files::check_dir(&self.captures())?;
        let dir = self.captures().join(id.to_string());
        files::check_dir(&dir)?;
        Self::read_record(&dir, id)
    }

    /// Lists published capture IDs in ascending order.
    ///
    /// # Errors
    /// Returns an I/O, name or file type error.
    pub fn record_ids(&self) -> Result<Vec<CaptureId>, StoreError> {
        let mut ids = Vec::new();
        let entries = match files::read_dir(&self.captures()) {
            Err(StoreError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(ids);
            }
            result => result?,
        };
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            let id: CaptureId = name
                .to_str()
                .and_then(|name| {
                    name.parse()
                        .ok()
                        .filter(|id: &CaptureId| id.to_string() == name)
                })
                .ok_or_else(|| StoreError::InvalidName(entry.path()))?;
            let path = entry.path();
            if !entry.file_type()?.is_dir() {
                return Err(StoreError::UnexpectedFileType(path));
            }
            let record = path.join("record");
            if files::metadata(&record)?.is_some() {
                files::check_file(&record)?;
                ids.push(id);
            }
        }
        ids.sort_unstable();
        Ok(ids)
    }

    /// Rebuilds the catalog from records and their digest sidecars alone.
    ///
    /// # Errors
    /// Returns listing and record verification errors, or catalog errors.
    pub fn rebuild_catalog(&self, dataset: DatasetId) -> Result<Catalog, StoreError> {
        let mut catalog = Catalog::new(dataset);
        for id in self.record_ids()? {
            let record = self.get_record(id)?;
            if record.dataset() == dataset {
                catalog.insert(record).map_err(StoreError::Catalog)?;
            }
        }
        Ok(catalog)
    }

    /// Returns the optional per-capture file-data directory, owned by the
    /// local transaction coordinator.
    #[cfg(target_os = "linux")]
    #[must_use]
    pub fn payload_dir(&self, id: CaptureId) -> PathBuf {
        self.capture_dir(id).join("payload")
    }

    /// Directory containing the atomic local capture object set.
    #[cfg(target_os = "linux")]
    #[must_use]
    pub fn capture_dir(&self, id: CaptureId) -> PathBuf {
        self.captures().join(id.to_string())
    }

    fn captures(&self) -> PathBuf {
        self.root.join("captures")
    }

    fn read_record(dir: &Path, id: CaptureId) -> Result<CaptureRecord, StoreError> {
        let record = read_object(&dir.join("record"), decode_record)?;
        if record.id() != id {
            return Err(StoreError::RecordIdMismatch {
                expected: id,
                actual: record.id(),
            });
        }
        let path = dir.join("record.digest");
        let bytes = match files::read_file(&path) {
            Err(StoreError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                return Err(StoreError::MissingRecordDigest(id));
            }
            result => result?,
        };
        let expected = str::from_utf8(&bytes)
            .ok()
            .and_then(|text| text.strip_suffix('\n'))
            .and_then(|token| decode_digest(token).ok())
            .map(RecordDigest)
            .ok_or(StoreError::InvalidRecordDigest(path))?;
        let actual = record_digest(&record, expected.0.algorithm)?;
        if actual != expected {
            return Err(StoreError::RecordDigestMismatch {
                id,
                expected,
                actual,
            });
        }
        Ok(record)
    }
}

fn read_part(path: &Path, kind: PartKind) -> Result<Option<Part>, StoreError> {
    let Some(metadata) = files::metadata(path)? else {
        return Ok(None);
    };
    let object = if metadata.is_file() {
        StoredPart::Bundle(files::read_file(path)?)
    } else if metadata.is_dir() {
        let mut sections = Vec::new();
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| StoreError::InvalidName(entry.path()))?;
            sections.push((name, files::read_file(&entry.path())?));
        }
        StoredPart::Piecewise(sections)
    } else {
        return Err(StoreError::UnexpectedFileType(path.into()));
    };
    object
        .decode(kind)
        .map(Some)
        .map_err(|source| StoreError::Part {
            path: path.into(),
            source,
        })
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
