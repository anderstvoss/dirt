//! Linux-first verified capture storage using the Restic CLI.
#![forbid(unsafe_code)]
#![cfg(target_os = "linux")]

mod allowlist;
mod index;
mod json;
mod keys;
mod layout;
mod namespace;
mod restic;
mod transaction;
pub use transaction::{PublicationEvent, PublicationTokens};
mod scratch;
mod time;
pub mod tree;

use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    ffi::OsString,
    fmt, fs, io,
    path::{Path, PathBuf},
};

use dirt_core::{
    capture::{CaptureError, CaptureMetadata, validate_capture},
    encoding::{
        DecodeError, EncodeError, decode_digest, decode_record, digest_parts, encode_record,
    },
    graph::{CaptureRecord, Catalog, CatalogError},
    hash::HashAlgorithm,
    identity::{CaptureId, DatasetId},
    part::{Part, PartForm, PartKind, StoredPart},
    state::record_digest,
};

use dirt_capture::PayloadSpool;
use dirt_platform::{PlatformError, materialize};

use allowlist::{NativeWrite, Snapshot};
pub use keys::KeyReport;
use namespace::Mount;
use restic::Cli;
use scratch::Scratch;
use tree::{Field, PlatformXattrs, Report};
#[cfg(test)]
use tree::{UnsupportedXattrs, Xattrs};

const README: &str = include_str!("../RECOVERY.txt");
const RECORD: &str = "/meta/record";
const RECORD_DIGEST: &str = "/meta/record.digest";
const FILESYSTEM: &str = "/meta/filesystem";
const CAPTURE: &str = "/meta/capture";

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SnapshotId(String);

impl SnapshotId {
    /// Accepts only a full, lowercase Restic snapshot ID.
    #[must_use]
    pub fn parse(id: &str) -> Option<Self> {
        (id.len() == 64
            && id
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)))
        .then(|| Self(id.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug)]
pub struct Locators {
    pub complete: SnapshotId,
    pub record: SnapshotId,
}

/// Explicit credential source. The adapter does not read or generate passwords.
#[derive(Clone)]
pub enum PasswordSource {
    File(PathBuf),
    /// Trusted command passed to Restic. Use absolute paths within the command.
    Command(OsString),
}

pub enum Location {
    Local(PathBuf),
    /// An explicit Restic backend locator. Use absolute paths for path-based backends.
    Backend(OsString),
}

#[derive(Debug, Eq, PartialEq)]
pub enum Exit {
    Failed,
    Incomplete,
    RepositoryMissing,
    Locked,
    WrongPassword,
    Other(Option<i32>),
}

impl Exit {
    fn from_code(code: Option<i32>) -> Self {
        match code {
            Some(1) => Self::Failed,
            Some(3) => Self::Incomplete,
            Some(10) => Self::RepositoryMissing,
            Some(11) => Self::Locked,
            Some(12) => Self::WrongPassword,
            _ => Self::Other(code),
        }
    }
}

#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    Platform(PlatformError),
    StagingMetadata(Vec<PlatformError>),
    Capture(Box<CaptureError>),
    Encode(EncodeError),
    Decode(DecodeError),
    Catalog(CatalogError),
    UnsupportedVersion(String),
    Protocol(&'static str),
    Restic {
        command: &'static str,
        exit: Exit,
        snapshot: Option<SnapshotId>,
    },
    Tree {
        phase: &'static str,
        snapshot: Option<SnapshotId>,
        report: Box<Report>,
    },
    NamespaceUnavailable,
    Shadowed(ShadowedPath),
    UnsupportedLayout(SnapshotId),
    Corruption {
        snapshot: SnapshotId,
        field: String,
        expected: String,
        actual: String,
    },
    BlobSize {
        digest: String,
        expected: u64,
        actual: u64,
    },
    BlobDigest {
        expected: String,
        actual: String,
    },
    UnrepresentableTime,
    MissingPublished(Vec<MissingPair>),
    RecordIntegrity(SnapshotId),
    ConflictingRecord(CaptureId),
    MissingCapture(CaptureId),
    DestinationOccupied,
    MissingSpoolBlob(String),
    CleanupRefused(SnapshotId),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ShadowedPath {
    Cache,
    Repository,
    Password,
    Scratch,
    Program,
    WorkingDirectory,
}

impl fmt::Display for Error {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{self:?}")
    }
}

impl std::error::Error for Error {}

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

impl From<CaptureError> for Error {
    fn from(error: CaptureError) -> Self {
        Self::Capture(Box::new(error))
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

impl From<CatalogError> for Error {
    fn from(error: CatalogError) -> Self {
        Self::Catalog(error)
    }
}

#[derive(Debug)]
pub struct OperationError {
    pub restic_version: Option<String>,
    pub error: Error,
}

impl fmt::Display for OperationError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(version) = &self.restic_version {
            write!(out, "{version}: ")?;
        }
        self.error.fmt(out)
    }
}

impl std::error::Error for OperationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.error)
    }
}

#[derive(Debug)]
pub struct Operation<T> {
    pub restic_version: String,
    pub value: T,
}

/// A Restic repository handle. Serialize mutations for the same capture until
/// the transaction and locking contract is implemented.
pub struct Repository {
    cli: Cli,
    published_index: PathBuf,
}

/// A locally tracked publication that has lost one or both snapshots.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MissingPair {
    pub capture: CaptureId,
    pub complete_missing: bool,
    pub record_missing: bool,
}

type ResultOf<T> = Result<Operation<T>, OperationError>;

struct RecordCopy {
    record: CaptureRecord,
    bytes: Vec<u8>,
}

impl Repository {
    /// Creates a handle. The binary may be absolute, relative to the caller, or a PATH name.
    ///
    /// # Errors
    ///
    /// Returns an I/O error if paths cannot be resolved or the binary is absent.
    pub fn new(
        program: &Path,
        location: Location,
        password: PasswordSource,
        scratch: &Path,
        published_index: &Path,
    ) -> io::Result<Self> {
        let workdir = env::current_dir()?;
        let program = if program.components().count() == 1 {
            env::var_os("PATH")
                .into_iter()
                .flat_map(|paths| env::split_paths(&paths).collect::<Vec<_>>())
                .map(|path| path.join(program))
                .find(|path| path.is_file())
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::NotFound, "Restic binary not in PATH")
                })?
        } else {
            program.to_path_buf()
        };
        let location = match location {
            Location::Local(path) => workdir.join(path).into_os_string(),
            Location::Backend(location) => location,
        };
        let password = match password {
            PasswordSource::File(path) => PasswordSource::File(workdir.join(path)),
            command @ PasswordSource::Command(_) => command,
        };
        Ok(Self {
            published_index: workdir.join(published_index),
            cli: Cli {
                program: workdir.join(program).canonicalize()?,
                location,
                password,
                scratch: scratch.canonicalize()?,
                workdir,
                cache: restic::resolve_cache_dir(
                    env::var_os("RESTIC_CACHE_DIR").as_deref(),
                    env::var_os("XDG_CACHE_HOME").as_deref(),
                    env::var_os("HOME").as_deref(),
                ),
                mount: Mount::default(),
                operation_lock: None,
            },
        })
    }

    /// Use a persistent Restic cache instead of the environment-derived default.
    /// Relative paths are resolved from the working directory at handle creation.
    #[must_use]
    pub fn with_cache_dir(mut self, path: impl AsRef<Path>) -> Self {
        self.cli.cache = Some(self.cli.workdir.join(path));
        self
    }

    /// Specify a trusted util-linux unshare binary instead of resolving it on PATH.
    #[must_use]
    pub fn with_unshare_program(mut self, program: impl Into<PathBuf>) -> Self {
        self.cli.mount.program = program.into();
        self
    }

    fn operation<T>(&self, run: impl FnOnce() -> Result<T, Error>) -> ResultOf<T> {
        let version = self.cli.version().map_err(|error| OperationError {
            restic_version: None,
            error,
        })?;
        match run() {
            Ok(value) => Ok(Operation {
                restic_version: version,
                value,
            }),
            Err(error) => Err(OperationError {
                restic_version: Some(version),
                error,
            }),
        }
    }

    /// Creates a repository, installs a neutral key and removes the key
    /// created by init. Use the new password source on subsequent handles.
    ///
    /// # Errors
    ///
    /// Returns an error if initialization, key validation, or ID persistence fails.
    pub fn init(&self, installation_password: &Path, key_id: &Path) -> ResultOf<KeyReport> {
        self.install_key(installation_password, key_id, true)
    }

    /// Adds an installation key to an existing store without removing any keys.
    ///
    /// # Errors
    ///
    /// Returns an error if key creation, validation, or ID persistence fails.
    pub fn enroll(&self, installation_password: &Path, key_id: &Path) -> ResultOf<KeyReport> {
        self.install_key(installation_password, key_id, false)
    }

    fn install_key(&self, password: &Path, key_id: &Path, initialize: bool) -> ResultOf<KeyReport> {
        self.operation(|| {
            keys::install(
                &self.cli,
                &self.cli.workdir.join(password),
                &self.cli.workdir.join(key_id),
                initialize,
            )
        })
    }

    /// Returns IDs of keys whose plaintext labels identify another account or host.
    ///
    /// # Errors
    ///
    /// Returns an error if Restic cannot list the keys.
    pub fn key_warnings(&self) -> ResultOf<Vec<SnapshotId>> {
        self.operation(|| keys::warnings(&self.cli))
    }

    /// Validates a stable source tree and publishes its complete snapshot before its record.
    ///
    /// # Errors
    ///
    /// Returns a typed error on known publication loss, invalid capture, read or
    /// fidelity failure, or Restic failure.
    pub fn publish_capture(
        &self,
        spool: &PayloadSpool,
        record: &CaptureRecord,
        filesystem: &Part,
        capture: Option<&Part>,
    ) -> ResultOf<Locators> {
        self.operation(|| self.publish(spool, record, filesystem, capture))
    }

    fn publish(
        &self,
        spool: &PayloadSpool,
        record: &CaptureRecord,
        filesystem: &Part,
        capture: Option<&Part>,
    ) -> Result<Locators, Error> {
        let metadata = validate_capture(record, filesystem, capture)?;
        let _lock = index::lock(&self.published_index)?;
        let mut published = index::read(&self.published_index)?;
        let inventory = self.inventory()?;
        check_published(&published, &inventory)?;
        let bytes = encode_record(record)?;
        let (_, markers) = snapshots_by_role(&inventory, record.id());
        for marker in markers {
            let copy = self.checked_record(marker)?;
            if copy.bytes != bytes.as_bytes() {
                return Err(Error::ConflictingRecord(record.id()));
            }
        }
        let host = namespace::host_token()?;
        let complete = self.write_complete(spool, record, filesystem, capture, &metadata, &host)?;
        let copy = RecordCopy {
            record: record.clone(),
            bytes: bytes.as_bytes().to_vec(),
        };
        self.verify_complete(&complete, &copy, filesystem, capture, &host)?;
        let marker = self.publish_marker(&copy, &bytes, &namespace::host_token()?)?;
        published.insert(record.id());
        index::write_ids(&self.published_index, &published)?;
        Ok(Locators {
            complete,
            record: marker,
        })
    }

    fn write_complete(
        &self,
        spool: &PayloadSpool,
        record: &CaptureRecord,
        filesystem: &Part,
        capture: Option<&Part>,
        metadata: &CaptureMetadata,
        host: &str,
    ) -> Result<SnapshotId, Error> {
        for path in [&self.cli.scratch, &self.cli.workdir, &self.cli.program] {
            for target in ["/data", "/meta"] {
                namespace::check_path(Path::new(target), path, ShadowedPath::WorkingDirectory)?;
            }
        }
        self.cli.check_paths()?;
        let bytes = encode_record(record)?;
        let scratch = Scratch::new(&self.cli.scratch)?;
        let blobs = layout::blobs(&metadata.manifest)?;
        let data = scratch.0.join("data");
        layout::stage(spool, &data, &blobs)?;

        let meta = scratch.0.join("meta");
        write_record(&meta, record, &bytes)?;
        write_bundle(&meta, filesystem)?;
        fs::write(meta.join("README"), README)?;
        if let Some(capture) = capture {
            write_bundle(&meta, capture)?;
        }
        layout::neutralize(&data)?;
        layout::neutralize(&meta)?;

        self.cli.backup_owned(
            &scratch.0,
            &tags(record.id(), record.dataset(), "complete"),
            record.captured(),
            host,
        )
    }

    fn verify_complete(
        &self,
        complete: &SnapshotId,
        copy: &RecordCopy,
        filesystem: &Part,
        capture: Option<&Part>,
        host: &str,
    ) -> Result<(), Error> {
        let expected = NativeWrite {
            host,
            original: None,
        };
        let checked = self.check_complete(complete, copy, Some(&expected))?;
        if &checked.filesystem != filesystem || checked.capture.as_ref() != capture {
            return Err(metadata_mismatch(complete));
        }
        let readback = Scratch::new(&self.cli.scratch)?;
        let report = self.materialize(complete, copy, &checked, &readback.0, false)?;
        require_exact(report, "restored data", Some(complete))?;
        if fs::read(readback.0.join("native/meta/README"))? != README.as_bytes() {
            return Err(Error::Protocol("recovery README readback"));
        }

        Ok(())
    }

    fn publish_marker(
        &self,
        copy: &RecordCopy,
        bytes: &str,
        host: &str,
    ) -> Result<SnapshotId, Error> {
        let pending = self.write_pending_marker(copy, bytes, host)?;
        self.promote_marker(&pending, copy, host)
    }

    fn write_pending_marker(
        &self,
        copy: &RecordCopy,
        bytes: &str,
        host: &str,
    ) -> Result<SnapshotId, Error> {
        let record = &copy.record;
        let pending_root = Scratch::new(&self.cli.scratch)?;
        let pending_meta = pending_root.0.join("meta");
        let pending_data = pending_root.0.join("data");
        fs::create_dir(&pending_data)?;
        write_record(&pending_meta, record, bytes)?;
        layout::neutralize(&pending_data)?;
        layout::neutralize(&pending_meta)?;
        // Exit 3 can leave a snapshot behind. Only an exact pending snapshot
        // can be promoted into the publication marker.
        self.cli.backup_owned(
            &pending_root.0,
            &tags(record.id(), record.dataset(), "pending-record"),
            record.captured(),
            host,
        )
    }

    fn promote_marker(
        &self,
        pending: &SnapshotId,
        copy: &RecordCopy,
        host: &str,
    ) -> Result<SnapshotId, Error> {
        let record = &copy.record;
        let expected = NativeWrite {
            host,
            original: None,
        };
        self.check_marker(pending, copy, "pending-record", Some(&expected))?;
        let marker = self
            .cli
            .promote(pending, &tags(record.id(), record.dataset(), "record"))?;
        let expected = NativeWrite {
            original: Some(pending),
            ..expected
        };
        self.check_marker(&marker, copy, "record", Some(&expected))?;
        Ok(marker)
    }

    fn check_native(
        &self,
        id: &SnapshotId,
        record: &CaptureRecord,
        role: &str,
        native_write: Option<&NativeWrite<'_>>,
        blobs: &layout::Blobs<'_>,
    ) -> Result<(), Error> {
        let native = self.cli.object("snapshot", id)?;
        let tree = allowlist::verify_header(
            id,
            &native,
            record.captured(),
            &tags(record.id(), record.dataset(), role),
            native_write,
        )?;
        let names = layout::expected_meta(record.capture().is_some(), role == "complete");
        layout::verify_tree(&self.cli, id, &tree, blobs, &names)
    }

    fn checked_record(&self, snapshot: &Snapshot) -> Result<RecordCopy, Error> {
        let copy = decode_record_copy(
            &snapshot.id,
            self.cli.dump(&snapshot.id, RECORD)?,
            &self.cli.dump(&snapshot.id, RECORD_DIGEST)?,
        )?;
        self.check_native(
            &snapshot.id,
            &copy.record,
            "record",
            None,
            &layout::Blobs::new(),
        )?;
        Ok(copy)
    }

    fn check_marker(
        &self,
        id: &SnapshotId,
        copy: &RecordCopy,
        role: &str,
        write: Option<&NativeWrite<'_>>,
    ) -> Result<(), Error> {
        self.check_native(id, &copy.record, role, write, &layout::Blobs::new())?;
        let stored = decode_record_copy(
            id,
            self.cli.dump(id, RECORD)?,
            &self.cli.dump(id, RECORD_DIGEST)?,
        )?;
        compare_record(id, copy, &stored)
    }

    fn check_complete(
        &self,
        id: &SnapshotId,
        copy: &RecordCopy,
        write: Option<&NativeWrite<'_>>,
    ) -> Result<CheckedParts, Error> {
        let stored = decode_record_copy(
            id,
            self.cli.dump(id, RECORD)?,
            &self.cli.dump(id, RECORD_DIGEST)?,
        )?;
        compare_record(id, copy, &stored)?;
        let filesystem = self.cli.dump(id, FILESYSTEM)?;
        let capture = copy
            .record
            .capture()
            .map(|_| self.cli.dump(id, CAPTURE))
            .transpose()?;
        let checked = validate_objects(id, &copy.record, filesystem, capture)?;
        self.check_native(
            id,
            &copy.record,
            "complete",
            write,
            &layout::blobs(&checked.metadata.manifest)?,
        )?;
        Ok(checked)
    }

    fn materialize(
        &self,
        id: &SnapshotId,
        expected: &RecordCopy,
        checked: &CheckedParts,
        root: &Path,
        durable: bool,
    ) -> Result<Report, Error> {
        self.cli.restore_data(id, &root.join("native"))?;
        Self::materialize_download(id, expected, checked, root, durable)
    }

    fn materialize_download(
        id: &SnapshotId,
        expected: &RecordCopy,
        checked: &CheckedParts,
        root: &Path,
        durable: bool,
    ) -> Result<Report, Error> {
        let native = root.join("native");
        let meta = native.join("meta");
        let record = decode_record_copy(
            id,
            fs::read(meta.join("record"))?,
            &fs::read(meta.join("record.digest"))?,
        )?;
        compare_record(id, expected, &record)?;
        let filesystem = fs::read(meta.join("filesystem"))?;
        let capture = record
            .record
            .capture()
            .map(|_| fs::read(meta.join("capture")))
            .transpose()?;
        let restored = validate_objects(id, &record.record, filesystem, capture)?;
        if restored.filesystem != checked.filesystem || restored.capture != checked.capture {
            return Err(metadata_mismatch(id));
        }

        let manifest = &checked.metadata.manifest;
        let data = native.join("data");
        layout::verify_payloads(&data, &layout::blobs(manifest)?)?;
        let output = root.join("data");
        let payload = |digest: &dirt_core::digest::ContentDigest| {
            let (_, hex) = digest_parts(&digest.0).ok()?;
            layout::blob_path(&data, &hex)
        };
        let applications = if durable {
            materialize::durable_from_manifest(manifest, payload, &output)
        } else {
            materialize::from_manifest(manifest, payload, &output)
        }?;
        let mut report = tree::verify(&output, manifest, &PlatformXattrs)?;
        for application in applications {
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

    fn inventory(&self) -> Result<Vec<Snapshot>, Error> {
        let snapshots = self.cli.snapshots(&[
            "--tag",
            "dirt-v1",
            "--tag",
            "dirt",
            "--tag",
            "dirt-layout=2",
        ])?;
        for snapshot in &snapshots {
            if !snapshot.tags.iter().any(|tag| tag == "dirt-layout=2") {
                return Err(Error::UnsupportedLayout(snapshot.id.clone()));
            }
            let capture = tag_id::<CaptureId>(snapshot, "dirt-capture=");
            let dataset = tag_id::<DatasetId>(snapshot, "dirt-dataset=");
            let role = ["complete", "record", "pending-record"]
                .into_iter()
                .find(|candidate| role(snapshot, candidate));
            if !matches!((capture, dataset, role), (Some(capture), Some(dataset), Some(role))
                if valid_tags(snapshot, capture, dataset, role))
            {
                return Err(allowlist::bad(
                    &snapshot.id,
                    "tags",
                    "one level-2 capture, dataset and role",
                    &format!("{:?}", snapshot.tags),
                ));
            }
        }
        Ok(snapshots)
    }

    fn records(
        &self,
        inventory: &[Snapshot],
        dataset: Option<DatasetId>,
        paired_only: bool,
    ) -> Result<BTreeMap<CaptureId, RecordCopy>, Error> {
        let mut records = BTreeMap::<CaptureId, RecordCopy>::new();
        for snapshot in inventory.iter().filter(|snapshot| role(snapshot, "record")) {
            let copy = self.checked_record(snapshot)?;
            let id = copy.record.id();
            let (complete, _) = snapshots_by_role(inventory, id);
            if paired_only && complete.is_empty() {
                continue;
            }
            for capture in complete {
                self.check_complete(&capture.id, &copy, None)?;
            }
            if dataset.is_some_and(|dataset| copy.record.dataset() != dataset) {
                continue;
            }
            match records.entry(id) {
                std::collections::btree_map::Entry::Vacant(entry) => {
                    entry.insert(copy);
                }
                std::collections::btree_map::Entry::Occupied(entry)
                    if entry.get().bytes != copy.bytes =>
                {
                    return Err(Error::ConflictingRecord(id));
                }
                std::collections::btree_map::Entry::Occupied(_) => {}
            }
        }
        Ok(records)
    }

    /// Lists verified records and checks every locally tracked publication for loss.
    ///
    /// # Errors
    ///
    /// Returns a typed error on known publication loss or inconsistent store state.
    pub fn list_records(&self, dataset: Option<DatasetId>) -> ResultOf<Vec<CaptureRecord>> {
        self.operation(|| {
            let _lock = index::lock(&self.published_index)?;
            let inventory = self.inventory()?;
            check_published(&index::read(&self.published_index)?, &inventory)?;
            Ok(self
                .records(&inventory, dataset, false)?
                .into_values()
                .map(|copy| copy.record)
                .collect())
        })
    }

    /// Rebuilds the local loss-detection baseline from verified pairs in the store.
    ///
    /// # Errors
    ///
    /// Returns a typed error on invalid snapshots or failure to update the local index.
    pub fn rebuild_published_index(&self) -> ResultOf<BTreeSet<CaptureId>> {
        self.operation(|| {
            let _lock = index::lock(&self.published_index)?;
            let ids = self
                .records(&self.inventory()?, None, true)?
                .into_keys()
                .collect();
            index::write_ids(&self.published_index, &ids)?;
            Ok(ids)
        })
    }

    /// Rebuilds one catalog from verified record snapshots.
    ///
    /// # Errors
    ///
    /// Returns an error on record conflicts, invalid ancestry or Restic failures.
    pub fn rebuild_catalog(&self, dataset: DatasetId) -> ResultOf<Catalog> {
        self.operation(|| {
            Ok(Catalog::rebuild(
                dataset,
                self.records(&self.inventory()?, Some(dataset), false)?
                    .into_values()
                    .map(|copy| copy.record),
            )?)
        })
    }

    /// Restores a published capture into an explicit new or empty directory.
    /// Callers must surface any reported metadata differences.
    ///
    /// # Errors
    ///
    /// Leaves the destination alone on corruption, unverified required metadata,
    /// when the capture is missing or the destination is occupied.
    pub fn restore_capture(&self, id: CaptureId, destination: &Path) -> ResultOf<Report> {
        self.operation(|| self.restore(id, destination))
    }

    fn restore(&self, id: CaptureId, destination: &Path) -> Result<Report, Error> {
        check_destination(destination)?;
        let destination = env::current_dir()?.join(destination);
        let parent = destination.parent().ok_or(Error::DestinationOccupied)?;
        let (snapshot, copy, parts) = self.checked_capture(id)?;
        let scratch = Scratch::new(parent)?;
        let report = self.materialize(&snapshot, &copy, &parts, &scratch.0, false)?;
        install_restore(&scratch.0, &destination, &snapshot, report)
    }

    /// Reads the verified record and exact parts, including unknown ancillary sections.
    ///
    /// # Errors
    /// Returns an error for missing or inconsistent capture objects.
    pub fn read_metadata(&self, id: CaptureId) -> ResultOf<(CaptureRecord, Part, Option<Part>)> {
        self.operation(|| {
            let (_, copy, parts) = self.checked_capture(id)?;
            Ok((copy.record, parts.filesystem, parts.capture))
        })
    }

    fn checked_capture(
        &self,
        id: CaptureId,
    ) -> Result<(SnapshotId, RecordCopy, CheckedParts), Error> {
        let inventory = self.inventory()?;
        let (complete, markers) = snapshots_by_role(&inventory, id);
        let first = markers.first().ok_or(Error::MissingCapture(id))?;
        let copy = self.checked_record(first)?;
        for marker in markers.iter().skip(1) {
            compare_record(&marker.id, &copy, &self.checked_record(marker)?)?;
        }
        let snapshot = complete.first().ok_or(Error::MissingCapture(id))?;
        let parts = self.check_complete(&snapshot.id, &copy, None)?;
        for alternate in complete.iter().skip(1) {
            let other = self.check_complete(&alternate.id, &copy, None)?;
            if other.filesystem != parts.filesystem || other.capture != parts.capture {
                return Err(metadata_mismatch(&alternate.id));
            }
        }
        Ok((snapshot.id.clone(), copy, parts))
    }

    /// Forgets one exact, unpublished complete snapshot. Pruning is separate.
    ///
    /// # Errors
    ///
    /// Returns an error if the snapshot is missing, ineligible or published.
    pub fn forget_unpublished(&self, id: &SnapshotId) -> ResultOf<()> {
        self.operation(|| {
            let _lock = index::lock(&self.published_index)?;
            let inventory = self.inventory()?;
            let target = inventory
                .iter()
                .find(|snapshot| snapshot.id == *id)
                .ok_or_else(|| Error::CleanupRefused(id.clone()))?;
            let capture = tag_id::<CaptureId>(target, "dirt-capture=");
            let dataset = tag_id::<DatasetId>(target, "dirt-dataset=");
            let (Some(capture), Some(dataset)) = (capture, dataset) else {
                return Err(Error::CleanupRefused(id.clone()));
            };
            if !valid_tags(target, capture, dataset, "complete")
                || !snapshots_by_role(&inventory, capture).1.is_empty()
                || index::read(&self.published_index)?.contains(&capture)
            {
                return Err(Error::CleanupRefused(id.clone()));
            }
            self.cli.forget(id)
        })
    }
}

fn write_record(meta: &Path, record: &CaptureRecord, bytes: &str) -> Result<(), Error> {
    fs::create_dir(meta)?;
    fs::write(meta.join("record"), bytes)?;
    fs::write(meta.join("record.digest"), sidecar(record)?)?;
    Ok(())
}

fn decode_record_copy(id: &SnapshotId, bytes: Vec<u8>, digest: &[u8]) -> Result<RecordCopy, Error> {
    let token = text(digest)?
        .strip_suffix('\n')
        .ok_or_else(|| Error::RecordIntegrity(id.clone()))?;
    let expected = decode_digest(token).map_err(|_| Error::RecordIntegrity(id.clone()))?;
    let record = decode_record(text(&bytes)?)?;
    let actual = record_digest(&record, expected.algorithm)?;
    if expected != actual.0 {
        return Err(allowlist::bad(
            id,
            "record digest",
            &expected.to_string(),
            &actual.to_string(),
        ));
    }
    if bytes != encode_record(&record)?.as_bytes() {
        return Err(Error::RecordIntegrity(id.clone()));
    }
    Ok(RecordCopy { record, bytes })
}

fn compare_record(
    id: &SnapshotId,
    wanted: &RecordCopy,
    observed: &RecordCopy,
) -> Result<(), Error> {
    if wanted.bytes != observed.bytes {
        let expected = record_digest(&wanted.record, HashAlgorithm::Sha256)?.to_string();
        let actual = record_digest(&observed.record, HashAlgorithm::Sha256)?.to_string();
        return Err(allowlist::bad(id, "record", &expected, &actual));
    }
    Ok(())
}

struct CheckedParts {
    filesystem: Part,
    capture: Option<Part>,
    metadata: CaptureMetadata,
}

fn write_bundle(meta: &Path, part: &Part) -> Result<(), Error> {
    let StoredPart::Bundle(bytes) = part.store(PartForm::Bundle) else {
        return Err(Error::Protocol("bundle storage form"));
    };
    Ok(fs::write(meta.join(part.kind().name()), bytes)?)
}

fn metadata_mismatch(id: &SnapshotId) -> Error {
    allowlist::bad(
        id,
        "metadata",
        "verified metadata parts",
        "different metadata parts",
    )
}

fn validate_objects(
    id: &SnapshotId,
    record: &CaptureRecord,
    filesystem: Vec<u8>,
    capture: Option<Vec<u8>>,
) -> Result<CheckedParts, Error> {
    let read = |bytes, kind: PartKind| {
        StoredPart::Bundle(bytes).decode(kind).map_err(|error| {
            allowlist::bad(id, kind.name(), "valid metadata bundle", &error.to_string())
        })
    };
    let filesystem = read(filesystem, PartKind::Filesystem)?;
    let capture = capture
        .map(|bytes| read(bytes, PartKind::Capture))
        .transpose()?;
    let metadata = validate_capture(record, &filesystem, capture.as_ref()).map_err(|error| {
        allowlist::bad(
            id,
            "capture objects",
            "metadata matching the record",
            &error.to_string(),
        )
    })?;
    Ok(CheckedParts {
        filesystem,
        capture,
        metadata,
    })
}

fn tags(id: CaptureId, dataset: DatasetId, role: &str) -> String {
    format!("dirt,dirt-layout=2,dirt-v1,dirt-capture={id},dirt-dataset={dataset},dirt-role={role}")
}

fn tag_id<T: std::str::FromStr>(snapshot: &Snapshot, prefix: &str) -> Option<T> {
    let mut values = snapshot
        .tags
        .iter()
        .filter_map(|value| value.strip_prefix(prefix));
    let value = values.next()?.parse().ok()?;
    values.next().is_none().then_some(value)
}

fn valid_tags(snapshot: &Snapshot, id: CaptureId, dataset: DatasetId, role: &str) -> bool {
    snapshot.tags.len() == 6
        && tags(id, dataset, role)
            .split(',')
            .all(|tag| snapshot.tags.iter().any(|value| value == tag))
}

fn role(snapshot: &Snapshot, role: &str) -> bool {
    snapshot
        .tags
        .iter()
        .any(|tag| tag.strip_prefix("dirt-role=") == Some(role))
}

fn snapshots_by_role(inventory: &[Snapshot], id: CaptureId) -> (Vec<&Snapshot>, Vec<&Snapshot>) {
    let mut complete = Vec::new();
    let mut record = Vec::new();
    for snapshot in inventory
        .iter()
        .filter(|snapshot| tag_id(snapshot, "dirt-capture=") == Some(id))
    {
        if role(snapshot, "complete") {
            complete.push(snapshot);
        }
        if role(snapshot, "record") {
            record.push(snapshot);
        }
    }
    (complete, record)
}

fn check_published(ids: &BTreeSet<CaptureId>, inventory: &[Snapshot]) -> Result<(), Error> {
    let missing: Vec<_> = ids
        .iter()
        .filter_map(|capture| {
            let (complete, record) = snapshots_by_role(inventory, *capture);
            (complete.is_empty() || record.is_empty()).then_some(MissingPair {
                capture: *capture,
                complete_missing: complete.is_empty(),
                record_missing: record.is_empty(),
            })
        })
        .collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(Error::MissingPublished(missing))
    }
}

fn text(bytes: &[u8]) -> Result<&str, Error> {
    std::str::from_utf8(bytes).map_err(|_| Error::Protocol("metadata UTF-8"))
}

fn sidecar(record: &CaptureRecord) -> Result<String, Error> {
    let digest = record_digest(record, HashAlgorithm::Sha256)?;
    let (algorithm, hex) = digest_parts(&digest.0)?;
    Ok(format!("{algorithm}:{hex}\n"))
}

fn require_exact(
    report: Report,
    phase: &'static str,
    snapshot: Option<&SnapshotId>,
) -> Result<(), Error> {
    if report.is_match() {
        Ok(())
    } else {
        Err(Error::Tree {
            phase,
            snapshot: snapshot.cloned(),
            report: Box::new(report),
        })
    }
}

fn restore_error(snapshot: &SnapshotId, report: Report) -> Error {
    Error::Tree {
        phase: "restored data",
        snapshot: Some(snapshot.clone()),
        report: Box::new(report),
    }
}

fn install_restore(
    root: &Path,
    destination: &Path,
    snapshot: &SnapshotId,
    report: Report,
) -> Result<Report, Error> {
    if !report.can_install() {
        return Err(restore_error(snapshot, report));
    }
    check_destination(destination)?;
    fs::rename(root.join("data"), destination)?;
    Ok(report)
}

fn check_destination(path: &Path) -> Result<(), Error> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => {
            if fs::read_dir(path)?.next().transpose()?.is_some() {
                return Err(Error::DestinationOccupied);
            }
        }
        Ok(_) => return Err(Error::DestinationOccupied),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

#[cfg(test)]
mod tests;
