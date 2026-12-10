//! Linux-first verified capture storage using the Restic CLI.
#![forbid(unsafe_code)]
#![cfg(target_os = "linux")]

mod acquire;
mod json;
mod namespace;
mod restic;
pub mod tree;

use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    ffi::OsString,
    fmt::{self, Write as _},
    fs, io,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
};

use dirt_core::{
    capture::{CaptureError, validate_capture},
    encoding::{
        DecodeError, EncodeError, decode_digest, decode_manifest, decode_observations,
        decode_record, digest_parts, encode_manifest, encode_observations, encode_record,
    },
    graph::{CaptureRecord, Catalog, CatalogError},
    hash::HashAlgorithm,
    identity::{CaptureId, DatasetId},
    manifest::{EntryPath, Manifest, Ownership},
    observations::Observations,
    state::record_digest,
};

use dirt_platform::{Limit, PlatformError};

use acquire::Scratch;
pub use acquire::{Acquisition, LinuxCopy};
use namespace::{Identity, Mount};
use restic::{Cli, Snapshot};
use tree::{Field, PlatformXattrs, Report};
#[cfg(test)]
use tree::{UnsupportedXattrs, Xattrs};

const README: &str = include_str!("../RECOVERY.txt");
const RECORD: &str = "/meta/record";
const RECORD_DIGEST: &str = "/meta/record.digest";
const MANIFEST: &str = "/meta/manifest";
const OBSERVATIONS: &str = "/meta/observations";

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
    pub limits: BTreeSet<Limit>,
}

/// Explicit credential source. The adapter does not read or generate passwords.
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
    AcquisitionMetadata(Vec<PlatformError>),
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
    SnapshotPaths(SnapshotId),
    SnapshotMetadata(SnapshotId),
    UnmappedOwnership {
        path: EntryPath,
        owner: Ownership,
    },
    RecordIntegrity(SnapshotId),
    ConflictingRecord(CaptureId),
    MissingCapture(CaptureId),
    DestinationOccupied,
    CacheInsideSource,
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
    MountContents,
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
    scratch: PathBuf,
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
            cli: Cli {
                program: workdir.join(program),
                location,
                password,
                workdir,
                cache: restic::resolve_cache_dir(
                    env::var_os("RESTIC_CACHE_DIR").as_deref(),
                    env::var_os("XDG_CACHE_HOME").as_deref(),
                    env::var_os("HOME").as_deref(),
                ),
                mount: Mount::default(),
            },
            scratch: scratch.canonicalize()?,
        })
    }

    /// Use a persistent Restic cache instead of the environment-derived default.
    /// Relative paths are resolved from the working directory at handle creation.
    #[must_use]
    pub fn with_cache_dir(mut self, path: impl AsRef<Path>) -> Self {
        self.cli.cache = Some(self.cli.workdir.join(path));
        self
    }

    /// Opt in to exposing the absolute staging path and native account name
    /// if namespace setup is unavailable.
    #[must_use]
    pub fn allow_visible_backup_identity(mut self, allow: bool) -> Self {
        self.cli.mount.allow_visible_identity = allow;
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

    /// Validates a stable source tree and publishes its complete snapshot before its record.
    ///
    /// # Errors
    ///
    /// Returns a typed error on invalid capture, read or fidelity failure, or Restic failure.
    pub fn publish_capture(
        &self,
        source: &Path,
        record: &CaptureRecord,
        manifest: &Manifest,
        observations: Option<&Observations>,
    ) -> ResultOf<Locators> {
        self.operation(|| self.publish(source, record, manifest, observations, &LinuxCopy))
    }

    fn publish(
        &self,
        source: &Path,
        record: &CaptureRecord,
        manifest: &Manifest,
        observations: Option<&Observations>,
        acquisition: &dyn Acquisition,
    ) -> Result<Locators, Error> {
        validate_capture(record, manifest, observations)?;
        let canonical_source = source.canonicalize()?;
        if self.scratch.starts_with(&canonical_source) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "scratch must be outside source tree",
            )
            .into());
        }
        let identity = Identity::read()?;
        self.cli.check_backup_paths(&self.scratch)?;
        if let Some(cache) = &self.cli.cache {
            namespace::check_path(&canonical_source, cache, ShadowedPath::Cache)
                .map_err(|_| Error::CacheInsideSource)?;
        }
        for entry in manifest.entries() {
            if let Some(owner) = entry.metadata.owner {
                check_mapped(&entry.path, owner, identity)?;
            }
        }
        let bytes = encode_record(record)?;
        if self
            .records(None, Some(record.id()))?
            .get(&record.id())
            .is_some_and(|copy| copy.bytes != bytes.as_bytes())
        {
            return Err(Error::ConflictingRecord(record.id()));
        }

        let scratch = Scratch::new(&self.scratch)?;
        let data = scratch.0.join("data");
        let staged = acquisition.stage(source, &data)?;
        if !staged.differences.is_empty() {
            return Err(Error::AcquisitionMetadata(staged.differences));
        }
        let staged_report = tree::verify(&data, manifest, &PlatformXattrs)?;
        require_exact(staged_report, "acquired view", None)?;
        for entry in manifest.entries() {
            check_mapped(&entry.path, owner(&data, &entry.path)?.0, identity)?;
        }

        let meta = scratch.0.join("meta");
        fs::create_dir(&meta)?;
        fs::write(meta.join("record"), &bytes)?;
        fs::write(meta.join("record.digest"), sidecar(record)?)?;
        fs::write(meta.join("manifest"), encode_manifest(manifest)?)?;
        fs::write(meta.join("README"), README)?;
        if let Some(observations) = observations {
            fs::write(
                meta.join("observations"),
                encode_observations(observations)?,
            )?;
        }

        let complete = self.cli.backup(
            &scratch.0,
            &tags(record.id(), record.dataset(), "complete"),
            identity,
        )?;
        let stored = compare_snapshot_owners(&data, manifest, self.cli.owners(&complete)?)?;
        require_exact(stored, "stored ownership", Some(&complete))?;
        let readback = Scratch::new(&self.scratch)?;
        let report = self.verify_complete(&complete, bytes.as_bytes(), &readback.0)?;
        require_exact(report, "restored data", Some(&complete))?;
        if self.cli.dump(&complete, "/meta/README")? != README.as_bytes() {
            return Err(Error::Protocol("recovery README readback"));
        }
        let pending_root = Scratch::new(&self.scratch)?;
        let pending_meta = pending_root.0.join("meta");
        fs::create_dir(&pending_meta)?;
        fs::write(pending_meta.join("record"), &bytes)?;
        fs::write(pending_meta.join("record.digest"), sidecar(record)?)?;
        // A backup returning 3 may have committed a snapshot. Only promote
        // after successful backup and readback, so an exit-3 record stays hidden.
        let pending = self.cli.backup(
            &pending_root.0,
            &tags(record.id(), record.dataset(), "pending-record"),
            identity,
        )?;
        if self.read_record(&pending)?.bytes != bytes.as_bytes() {
            return Err(Error::RecordIntegrity(pending));
        }
        let record = self
            .cli
            .promote(&pending, &tags(record.id(), record.dataset(), "record"))?;
        Ok(Locators {
            complete,
            record,
            limits: staged.limits,
        })
    }

    fn read_record(&self, id: &SnapshotId) -> Result<RecordCopy, Error> {
        let bytes = self.cli.dump(id, RECORD)?;
        let digest = self.cli.dump(id, RECORD_DIGEST)?;
        let token = text(&digest)?
            .strip_suffix('\n')
            .ok_or_else(|| Error::RecordIntegrity(id.clone()))?;
        let expected = decode_digest(token).map_err(|_| Error::RecordIntegrity(id.clone()))?;
        let record = decode_record(text(&bytes)?)?;
        let actual = record_digest(&record, expected.algorithm)?;
        if expected != actual.0 || bytes != encode_record(&record)?.as_bytes() {
            return Err(Error::RecordIntegrity(id.clone()));
        }
        Ok(RecordCopy { record, bytes })
    }

    fn verify_complete(&self, id: &SnapshotId, bytes: &[u8], root: &Path) -> Result<Report, Error> {
        let copy = self.read_record(id)?;
        if copy.bytes != bytes {
            return Err(Error::ConflictingRecord(copy.record.id()));
        }
        let encoded = self.cli.dump(id, MANIFEST)?;
        let manifest = decode_manifest(text(&encoded)?)?;
        let observations = copy
            .record
            .observations()
            .map(|_| {
                let encoded = self.cli.dump(id, OBSERVATIONS)?;
                decode_observations(text(&encoded)?).map_err(Error::from)
            })
            .transpose()?;
        validate_capture(&copy.record, &manifest, observations.as_ref())?;
        self.cli.restore_data(id, root)?;
        let data = root.join("data");
        let before = tree::verify_fields(&data, &manifest, None)?;
        if !before.can_install() {
            return Ok(before);
        }
        apply_manifest_metadata(&data, &manifest)
    }

    fn tagged(
        &self,
        role: &str,
        dataset: Option<DatasetId>,
        capture: Option<CaptureId>,
    ) -> Result<Vec<Snapshot>, Error> {
        let mut filter = format!("dirt-v1,dirt-role={role}");
        if let Some(dataset) = dataset {
            let _ = write!(filter, ",dirt-dataset={dataset}");
        }
        if let Some(capture) = capture {
            let _ = write!(filter, ",dirt-capture={capture}");
        }
        self.cli.snapshots(&["--tag", &filter])
    }

    fn records(
        &self,
        dataset: Option<DatasetId>,
        capture: Option<CaptureId>,
    ) -> Result<BTreeMap<CaptureId, RecordCopy>, Error> {
        let mut records = BTreeMap::<CaptureId, RecordCopy>::new();
        for snapshot in self.tagged("record", dataset, capture)? {
            let copy = self.read_record(&snapshot.id)?;
            let (id, owner) = (copy.record.id(), copy.record.dataset());
            if capture.is_some_and(|capture| capture != id)
                || dataset.is_some_and(|dataset| dataset != owner)
                || !valid_tags(&snapshot, id, owner, "record")
            {
                return Err(Error::RecordIntegrity(snapshot.id));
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

    /// Lists and verifies record snapshots alone, deduplicated by capture ID.
    ///
    /// # Errors
    ///
    /// Returns an error on invalid records, conflicts or Restic failures.
    pub fn list_records(&self, dataset: Option<DatasetId>) -> ResultOf<Vec<CaptureRecord>> {
        self.operation(|| {
            Ok(self
                .records(dataset, None)?
                .into_values()
                .map(|copy| copy.record)
                .collect())
        })
    }

    /// Rebuilds one catalog from verified record snapshots alone.
    ///
    /// # Errors
    ///
    /// Returns an error on record conflicts, invalid ancestry or Restic failures.
    pub fn rebuild_catalog(&self, dataset: DatasetId) -> ResultOf<Catalog> {
        self.operation(|| {
            Ok(Catalog::rebuild(
                dataset,
                self.records(Some(dataset), None)?
                    .into_values()
                    .map(|copy| copy.record),
            )?)
        })
    }

    /// Restores a published capture into a new or empty directory.
    ///
    /// An empty report means the restored tree verified exactly. Callers must
    /// surface every ownership difference in a successful report to the user.
    ///
    /// # Errors
    ///
    /// Leaves the destination alone on any other difference, on unverified
    /// required metadata, when the capture is missing or the destination is occupied.
    pub fn restore_capture(&self, id: CaptureId, destination: &Path) -> ResultOf<Report> {
        self.operation(|| self.restore(id, destination))
    }

    fn restore(&self, id: CaptureId, destination: &Path) -> Result<Report, Error> {
        check_destination(destination)?;
        let destination = env::current_dir()?.join(destination);
        let parent = destination.parent().ok_or(Error::DestinationOccupied)?;
        let records = self.records(None, Some(id))?;
        let copy = records.get(&id).ok_or(Error::MissingCapture(id))?;
        let dataset = copy.record.dataset();
        let snapshots = self.tagged("complete", Some(dataset), Some(id))?;
        let mut failure = Error::MissingCapture(id);
        for snapshot in snapshots {
            if !valid_tags(&snapshot, id, dataset, "complete") {
                return Err(Error::RecordIntegrity(snapshot.id));
            }
            let scratch = Scratch::new(parent)?;
            let report = match self.verify_complete(&snapshot.id, &copy.bytes, &scratch.0) {
                Ok(report) => report,
                Err(error) => {
                    failure = error;
                    continue;
                }
            };
            match install_restore(&scratch.0, &destination, &snapshot.id, report) {
                Err(error @ Error::Tree { .. }) => failure = error,
                result => return result,
            }
        }
        Err(failure)
    }

    /// Forgets one exact, unpublished complete snapshot. Serialize this with
    /// publication of the same capture. Pruning is a separate maintenance operation.
    ///
    /// # Errors
    ///
    /// Returns an error if the snapshot is missing, ineligible or published, or
    /// if Restic fails. Invalid IDs cannot be passed to this method.
    pub fn forget_unpublished(&self, id: &SnapshotId) -> ResultOf<()> {
        self.operation(|| {
            let snapshots = self.cli.snapshots(&[id.as_str()])?;
            let target = snapshots
                .iter()
                .find(|snapshot| snapshot.id == *id)
                .ok_or_else(|| Error::CleanupRefused(id.clone()))?;
            let capture = tag_id::<CaptureId>(target, "dirt-capture=");
            let dataset = tag_id::<DatasetId>(target, "dirt-dataset=");
            let (Some(capture), Some(dataset)) = (capture, dataset) else {
                return Err(Error::CleanupRefused(id.clone()));
            };
            if !valid_tags(target, capture, dataset, "complete")
                || !self.tagged("record", None, Some(capture))?.is_empty()
            {
                return Err(Error::CleanupRefused(id.clone()));
            }
            self.cli.forget(id)
        })
    }
}

fn tags(id: CaptureId, dataset: DatasetId, role: &str) -> String {
    format!("dirt-v1,dirt-capture={id},dirt-dataset={dataset},dirt-role={role}")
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
    tags(id, dataset, role)
        .split(',')
        .all(|tag| snapshot.tags.iter().any(|value| value == tag))
        && ["dirt-capture=", "dirt-dataset=", "dirt-role="]
            .into_iter()
            .all(|prefix| {
                snapshot
                    .tags
                    .iter()
                    .filter(|tag| tag.starts_with(prefix))
                    .count()
                    == 1
            })
}

fn text(bytes: &[u8]) -> Result<&str, Error> {
    std::str::from_utf8(bytes).map_err(|_| Error::Protocol("metadata UTF-8"))
}

fn sidecar(record: &CaptureRecord) -> Result<String, Error> {
    let digest = record_digest(record, HashAlgorithm::Sha256)?;
    let (algorithm, hex) = digest_parts(&digest.0)?;
    Ok(format!("{algorithm}:{hex}\n"))
}

fn apply_manifest_metadata(root: &Path, manifest: &Manifest) -> Result<Report, Error> {
    let mut applications = Report::default();
    // Canonical manifest order places every directory ahead of its descendants.
    for entry in manifest.entries().iter().rev() {
        let local = local_path(root, &entry.path);
        let current = fs::symlink_metadata(&local)?;
        let actual = Ownership {
            uid: current.uid(),
            gid: current.gid(),
        };
        if let Some(expected) = entry.metadata.owner.filter(|owner| *owner != actual) {
            match dirt_platform::set_owner(&local, expected) {
                Ok(()) => {
                    // A successful chown can clear set-ID bits.
                    if let Some(mode) = entry.metadata.mode.filter(|_| !current.is_symlink()) {
                        dirt_platform::set_mode(&local, mode)?;
                    }
                }
                Err(PlatformError::Filesystem { source, .. })
                    if source.kind() == io::ErrorKind::PermissionDenied => {}
                Err(error) => return Err(error.into()),
            }
        }
        if let Some(expected) = &entry.metadata.xattrs {
            for error in dirt_platform::apply_xattrs(&local, expected)? {
                match error {
                    PlatformError::Filesystem {
                        field: dirt_platform::Field::Xattr(name),
                        operation,
                        source,
                        ..
                    } => {
                        applications.difference(
                            &entry.path,
                            Field::XattrApplication {
                                name,
                                operation,
                                reason: source.kind(),
                            },
                        );
                    }
                    other => return Err(other.into()),
                }
            }
            let mtime = entry
                .metadata
                .mtime
                .unwrap_or(dirt_core::manifest::Timestamp {
                    seconds: current.mtime(),
                    nanoseconds: u32::try_from(current.mtime_nsec()).map_err(io::Error::other)?,
                });
            dirt_platform::set_mtime(&local, mtime)?;
        }
    }
    let mut report = tree::verify(root, manifest, &PlatformXattrs)?;
    report.differences.extend(applications.differences);
    Ok(report)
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

fn local_path(root: &Path, path: &EntryPath) -> PathBuf {
    let mut local = root.to_path_buf();
    for component in path.components() {
        local.push(std::ffi::OsStr::from_bytes(component));
    }
    local
}

fn owner(root: &Path, path: &EntryPath) -> io::Result<(Ownership, u64)> {
    let meta = fs::symlink_metadata(local_path(root, path))?;
    Ok((
        Ownership {
            uid: meta.uid(),
            gid: meta.gid(),
        },
        meta.ino(),
    ))
}

fn check_mapped(path: &EntryPath, owner: Ownership, identity: Identity) -> Result<(), Error> {
    if identity.uid != 0 && (identity.uid != owner.uid || identity.gid != owner.gid) {
        return Err(Error::UnmappedOwnership {
            path: path.clone(),
            owner,
        });
    }
    Ok(())
}

// encoding/json (used by Restic) replaces each invalid UTF-8 byte with U+FFFD.
// Match that spelling together with the Linux inode so colliding spellings or
// hardlinked raw names can be checked individually.
fn snapshot_name(path: &EntryPath) -> String {
    let mut name = String::from("/data");
    for component in path.components() {
        name.push('/');
        let mut remaining = component.as_slice();
        while !remaining.is_empty() {
            match std::str::from_utf8(remaining) {
                Ok(valid) => {
                    name.push_str(valid);
                    break;
                }
                Err(error) => {
                    let (valid, invalid) = remaining.split_at(error.valid_up_to());
                    name.push_str(&String::from_utf8_lossy(valid));
                    name.push(char::REPLACEMENT_CHARACTER);
                    remaining = &invalid[1..];
                }
            }
        }
    }
    name
}

fn compare_snapshot_owners(
    data: &Path,
    manifest: &Manifest,
    stored: Vec<(String, u64, Ownership)>,
) -> Result<Report, Error> {
    let mut by_entry = BTreeMap::<_, Vec<_>>::new();
    for (name, inode, owner) in stored {
        by_entry.entry((name, inode)).or_default().push(owner);
    }
    let mut report = Report::default();
    for entry in manifest.entries() {
        let (staged, inode) = owner(data, &entry.path)?;
        let expected = entry.metadata.owner.unwrap_or(staged);
        let key = (snapshot_name(&entry.path), inode);
        if let Some(actual) = by_entry.get_mut(&key).and_then(Vec::pop) {
            if expected != actual {
                report.difference(&entry.path, Field::Ownership { expected, actual });
            }
        } else {
            report.difference(&entry.path, Field::Missing);
        }
    }
    if by_entry.values().any(|remaining| !remaining.is_empty()) {
        return Err(Error::Protocol(
            "unexpected entry or inode in stored ownership listing",
        ));
    }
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
