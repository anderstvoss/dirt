//! Verified level-2 capture storage using a bare Git repository.
#![forbid(unsafe_code)]
#![cfg(target_os = "linux")]

mod coordinator;
mod driver;
pub use coordinator::GitDestination;
mod objects;
mod refs;
mod remote;

#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub mod test_support;

use std::{
    collections::BTreeSet,
    fmt, fs, io,
    path::{Path, PathBuf},
};

use dirt_backend::{PayloadSpool, level2, verify_tree::Report};
use dirt_core::{
    graph::{CaptureRecord, Catalog, CatalogError},
    identity::{CaptureId, DatasetId},
    manifest::EntryPath,
    part::Part,
};
use dirt_platform::{PlatformError, durable};

use driver::{DEFAULT_GIT, Driver, Git};
pub use refs::MissingPair;
pub use remote::Remote;

const ZERO: &str = "0000000000000000000000000000000000000000";

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct Oid(String);

impl Oid {
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        (value.len() == 40
            && value
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
        .then(|| Self(value.into()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    fn line(bytes: &[u8]) -> Result<Self, Error> {
        driver::ascii(bytes)?
            .strip_suffix('\n')
            .and_then(Self::parse)
            .ok_or(Error::Protocol("Git object ID output"))
    }
}

/// Native locators for the two independent commits.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Locators {
    pub complete: Oid,
    pub record: Oid,
}

#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    Platform(PlatformError),
    Layout(level2::Error),
    Catalog(CatalogError),
    UnsupportedVersion(String),
    RelativeGitPath(PathBuf),
    UnsupportedRepository,
    UnsupportedTimestamp(i64),
    Protocol(&'static str),
    Process(&'static str, Option<i32>),
    Corruption(&'static str),
    Conflict,
    Missing,
    StaleLock(PathBuf),
    DestinationOccupied,
    RestoreTree(Box<dirt_backend::materialize::TreeFailure>),
    RestoreDifference(Box<Report>),
}

impl Error {
    /// Returns the fidelity evidence available when restore failed.
    #[must_use]
    pub fn fidelity_report(&self) -> Report {
        if let Self::RestoreTree(failure) = self {
            return failure.report.clone();
        }
        if let Self::RestoreDifference(report) = self {
            return (**report).clone();
        }
        let failed = matches!(
            self,
            Self::Layout(_)
                | Self::Protocol(_)
                | Self::Corruption(_)
                | Self::Conflict
                | Self::Process("cat-file", _)
        );
        Report::repository_error(failed, self.to_string())
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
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

impl From<level2::Error> for Error {
    fn from(error: level2::Error) -> Self {
        Self::Layout(error)
    }
}

impl From<CatalogError> for Error {
    fn from(error: CatalogError) -> Self {
        Self::Catalog(error)
    }
}

pub type Capture<'a> = (&'a CaptureRecord, &'a Part, Option<&'a Part>);

#[derive(Clone, Copy, Debug)]
pub enum PublicationEvent<'a> {
    Complete(&'a Oid),
    CaptureRef,
    Verified,
    RecordRef(&'a Oid),
    Boundary(&'static str),
}

pub struct Repository {
    git: Driver,
    identity: (u64, u64),
}

impl Repository {
    /// Creates a bare SHA-1 repository using an empty template.
    ///
    /// # Errors
    /// Rejects existing paths and unsupported Git or repository configurations.
    pub fn init(path: &Path) -> Result<Self, Error> {
        Self::init_with_git(path, Path::new(DEFAULT_GIT))
    }

    /// Creates a bare SHA-1 repository with an explicitly selected Git executable.
    ///
    /// # Errors
    /// Rejects relative executables, unsupported Git versions and existing paths.
    pub fn init_with_git(path: &Path, program: &Path) -> Result<Self, Error> {
        Self::init_using(path, Git::open(program)?)
    }

    fn init_using(path: &Path, installation: Git) -> Result<Self, Error> {
        let git = Driver {
            repository: driver::absolute(path)?,
            installation,
        };
        fs::create_dir(&git.repository)?;
        git.output(
            "init",
            &[
                "--bare",
                "--object-format=sha1",
                "--template=",
                "--initial-branch=main",
            ],
        )?;
        Self::open_using(path, git.installation)
    }

    /// Opens a bare SHA-1 repository.
    ///
    /// # Errors
    /// Rejects unsupported Git versions, repository formats and invalid dirt refs.
    pub fn open(path: &Path) -> Result<Self, Error> {
        Self::open_with_git(path, Path::new(DEFAULT_GIT))
    }

    /// Opens a bare SHA-1 repository with an explicitly selected Git executable.
    ///
    /// # Errors
    /// Rejects relative executables, unsupported Git versions or corrupt repositories.
    pub fn open_with_git(path: &Path, program: &Path) -> Result<Self, Error> {
        Self::open_using(path, Git::open(program)?)
    }

    fn open_using(path: &Path, installation: Git) -> Result<Self, Error> {
        use std::os::unix::fs::MetadataExt;
        let git = Driver {
            repository: path.canonicalize()?,
            installation,
        };
        if git.output(
            "rev-parse",
            &["--is-bare-repository", "--show-object-format"],
        )? != b"true\nsha1\n"
        {
            return Err(Error::UnsupportedRepository);
        }
        let ref_storage = git
            .command(None)
            .args(["config", "--local", "--get", "extensions.refstorage"])
            .output()?;
        match ref_storage.status.code() {
            Some(1) => {}
            Some(0) if ref_storage.stdout == b"files\n" => {}
            _ => return Err(Error::UnsupportedRepository),
        }
        let metadata = fs::metadata(&git.repository)?;
        let result = Self {
            git,
            identity: (metadata.dev(), metadata.ino()),
        };
        result.check_ref_directories("refs/dirt")?;
        result.inventory()?;
        Ok(result)
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.git.repository
    }

    /// Canonical path to the caller-selected Git executable.
    #[must_use]
    pub fn git_program(&self) -> &Path {
        self.git.installation.program()
    }

    /// Local device and inode for identifying this opened directory.
    #[must_use]
    pub fn identity(&self) -> (u64, u64) {
        self.identity
    }

    /// Publishes and verifies an independent capture.
    ///
    /// # Errors
    /// Rejects conflicts, data corruption and failed Git or filesystem operations.
    pub fn publish(
        &self,
        spool: &PayloadSpool,
        input: Capture<'_>,
        scratch: &Path,
    ) -> Result<Locators, Error> {
        self.publish_transaction(spool, input, scratch, None, |_| Ok(()))
    }

    /// Publishes or resumes the deterministic native commits for a stored capture.
    ///
    /// # Errors
    /// Rejects conflicting refs or journal object IDs and propagates failed checkpoints.
    pub fn publish_transaction(
        &self,
        spool: &PayloadSpool,
        input: Capture<'_>,
        scratch: &Path,
        known: Option<&Oid>,
        mut progress: impl FnMut(PublicationEvent<'_>) -> io::Result<()>,
    ) -> Result<Locators, Error> {
        let (record, filesystem, capture) = input;
        let key = refs::Key(record.dataset(), record.id());
        let guard = self.lock()?;
        if self
            .inventory()?
            .keys()
            .any(|(existing, _)| existing.1 == key.1 && existing.0 != key.0)
        {
            return Err(Error::Conflict);
        }
        let pair = self.pair(key)?;
        let stage = Scratch::new(scratch)?;
        let encoded = objects::encoded(record)?;
        let complete = if let Some(existing) = &pair.complete {
            if known.is_some_and(|oid| oid != existing) {
                return Err(Error::Conflict);
            }
            existing.clone()
        } else {
            if pair.record.is_some() {
                return Err(Error::Corruption("record without complete ref"));
            }
            let data = stage.0.join("data");
            let meta = stage.0.join("meta");
            let metadata = dirt_core::capture::validate_capture(record, filesystem, capture)
                .map_err(|_| Error::Corruption("input capture metadata"))?;
            level2::stage(spool, &data, &level2::blobs(&metadata.manifest)?)?;
            level2::write_complete(
                &meta,
                record,
                &encoded,
                filesystem,
                capture,
                &objects::git_readme(&metadata.manifest),
            )?;
            let tree = self.write_tree(&stage.0, &mut progress)?;
            let complete = self.commit(record, &encoded, &tree)?;
            durable::remove_stage(&data)?;
            if known.is_some_and(|oid| oid != &complete) {
                return Err(Error::Conflict);
            }
            let readback = stage.0.join("before-ref");
            self.verify_complete(key, &complete, &readback, Some(input))?;
            durable::remove_stage(&readback)?;
            complete
        };
        progress(PublicationEvent::Complete(&complete))?;
        progress(PublicationEvent::Boundary("git-before-capture-ref"))?;
        self.create_ref(key, refs::Role::Complete, &complete, &guard, || {
            progress(PublicationEvent::Boundary("git-capture-ref-prepared"))
        })?;
        progress(PublicationEvent::Boundary("git-after-capture-ref"))?;
        progress(PublicationEvent::CaptureRef)?;
        let observed = self.pair(key)?;
        if observed.complete.as_ref() != Some(&complete) {
            return Err(Error::Conflict);
        }
        let readback = stage.0.join("readback");
        self.verify_complete(key, &complete, &readback, Some(input))?;
        durable::remove_stage(&readback)?;
        progress(PublicationEvent::Verified)?;
        let marker = if let Some(marker) = observed.record {
            if self.verify_record(key, &marker)? != *record {
                return Err(Error::Corruption("record pair"));
            }
            marker
        } else {
            let root = stage.0.join("marker");
            fs::create_dir(&root)?;
            level2::write_record(&root.join("meta"), record, &encoded)?;
            let tree = self.write_tree(&root, &mut progress)?;
            let marker = self.commit(record, &encoded, &tree)?;
            if self.verify_record(key, &marker)? != *record {
                return Err(Error::Corruption("record marker"));
            }
            progress(PublicationEvent::Boundary("git-before-record-ref"))?;
            self.create_ref(key, refs::Role::Record, &marker, &guard, || {
                progress(PublicationEvent::Boundary("git-record-ref-prepared"))
            })?;
            progress(PublicationEvent::Boundary("git-after-record-ref"))?;
            marker
        };
        let check = self.pair(key)?;
        if check.complete.as_ref() != Some(&complete) || check.record.as_ref() != Some(&marker) {
            return Err(Error::Conflict);
        }
        progress(PublicationEvent::RecordRef(&marker))?;
        Ok(Locators {
            complete,
            record: marker,
        })
    }

    /// Lists the verified record-only commits, including markers with missing data.
    ///
    /// # Errors
    /// Reports invalid refs, corrupt markers and Git failures.
    pub fn list_records(&self, dataset: Option<DatasetId>) -> Result<Vec<CaptureRecord>, Error> {
        self.record_inventory()?
            .into_iter()
            .filter(|((key, role), _)| {
                *role == refs::Role::Record && dataset.is_none_or(|id| key.0 == id)
            })
            .map(|((key, _), oid)| self.verify_record(key, &oid))
            .collect()
    }

    /// Rebuilds a dataset's logical catalog using record commits only.
    ///
    /// # Errors
    /// Reports invalid records, conflicts or catalog ancestry errors.
    pub fn rebuild_catalog(&self, dataset: DatasetId) -> Result<Catalog, Error> {
        Ok(Catalog::rebuild(
            dataset,
            self.list_records(Some(dataset))?,
        )?)
    }

    /// Verifies the two native commits and restores into a new destination.
    ///
    /// # Errors
    /// Rejects existing destinations, corrupt captures and refused metadata.
    pub fn restore_capture(
        &self,
        dataset: DatasetId,
        capture: CaptureId,
        destination: &Path,
    ) -> Result<Report, Error> {
        self.restore_capture_with_allocation(
            dataset,
            capture,
            destination,
            dirt_backend::materialize::SparsePolicy::Preserve,
        )
    }

    /// Restores with an explicit allocation policy for recorded sparse files.
    ///
    /// # Errors
    /// Returns an error for an occupied destination or failed restore.
    pub fn restore_capture_with_allocation(
        &self,
        dataset: DatasetId,
        capture: CaptureId,
        destination: &Path,
        sparse: dirt_backend::materialize::SparsePolicy,
    ) -> Result<Report, Error> {
        let destination = driver::absolute(destination)?;
        let parent = destination.parent().ok_or(Error::DestinationOccupied)?;
        if destination.symlink_metadata().is_ok() {
            return Err(Error::DestinationOccupied);
        }
        let stage = Scratch::new(parent)?;
        let report =
            self.stage_restore_with_allocation(dataset, capture, &stage.0, sparse, || Ok(()))?;
        durable::rename_new(&stage.0.join("data"), &destination)?;
        durable::sync_dir(parent)?;
        Ok(report)
    }

    /// Retrieves a verified pair into an empty private stage, then materializes
    /// the tree at `stage/data`. The caller owns staging and installation.
    ///
    /// # Errors
    /// Returns an error for missing or corrupt objects, a failed checkpoint,
    /// or a materialization difference that disallows installation.
    pub fn stage_restore(
        &self,
        dataset: DatasetId,
        capture: CaptureId,
        stage: &Path,
        retrieved: impl FnOnce() -> io::Result<()>,
    ) -> Result<Report, Error> {
        self.stage_restore_with_allocation(
            dataset,
            capture,
            stage,
            dirt_backend::materialize::SparsePolicy::Preserve,
            retrieved,
        )
    }

    fn stage_restore_with_allocation(
        &self,
        dataset: DatasetId,
        capture: CaptureId,
        stage: &Path,
        sparse: dirt_backend::materialize::SparsePolicy,
        retrieved: impl FnOnce() -> io::Result<()>,
    ) -> Result<Report, Error> {
        self.check_restore_compatibility(refs::Key(dataset, capture))?;
        let (record, checked) = self.retrieve_restore(dataset, capture, &stage.join("native"))?;
        retrieved()?;
        let report = dirt_backend::materialize::materialize_with_options(
            &stage.join("native/meta"),
            &stage.join("native/data"),
            &record,
            &checked,
            &stage.join("data"),
            true,
            dirt_backend::materialize::Options {
                sparse,
                ..Default::default()
            },
        )
        .map_err(|error| match error {
            dirt_backend::materialize::Error::Objects(error) => error.into(),
            dirt_backend::materialize::Error::Tree(failure) => Error::RestoreTree(failure),
        })?;
        Self::installable(report)
    }

    /// Verifies a previously installed tree using the repository pair and the
    /// device creation denials recorded during materialization. The caller
    /// provides a private scratch location that does not yet exist.
    ///
    /// # Errors
    /// Returns an error for missing or corrupt objects or disallowed differences.
    pub fn verify_restore_with_denied_devices(
        &self,
        dataset: DatasetId,
        capture: CaptureId,
        destination: &Path,
        scratch: &Path,
        denied: &BTreeSet<EntryPath>,
    ) -> Result<Report, Error> {
        let (_, checked) = self.retrieve_restore(dataset, capture, scratch)?;
        let report = dirt_backend::materialize::verify_installed(destination, &checked, denied)
            .map_err(Error::RestoreTree)?;
        Self::installable(report)
    }

    /// Downloads a verified complete pair into an absent private directory.
    ///
    /// # Errors
    /// Returns an error for a missing pair, invalid metadata or payload damage.
    pub fn retrieve_restore(
        &self,
        dataset: DatasetId,
        capture: CaptureId,
        root: &Path,
    ) -> Result<(CaptureRecord, level2::CheckedParts), Error> {
        let key = refs::Key(dataset, capture);
        let pair = self.pair(key)?.required()?;
        let (record, checked) = self.verify_complete(key, &pair.complete, root, None)?;
        if self.verify_record(key, &pair.record)? != record {
            return Err(Error::Corruption("record pair"));
        }
        Ok((record, checked))
    }

    fn installable(report: Report) -> Result<Report, Error> {
        if !report.can_install() {
            return Err(Error::RestoreDifference(Box::new(report)));
        }
        Ok(report)
    }
}

struct Scratch(PathBuf);

impl Scratch {
    fn new(parent: &Path) -> Result<Self, Error> {
        let name = dirt_platform::new_capture_id(&dirt_platform::OsRandom)?;
        let path = parent.join(format!(".dirt-git-{name}"));
        durable::private_dir(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = durable::remove_stage(&self.0);
    }
}

#[cfg(test)]
mod tests;
