//! Repository operations and recovery envelopes shared by coordinators and adapters.
#![forbid(unsafe_code)]
#![cfg(target_os = "linux")]

pub mod fidelity;
pub mod level2;
pub mod materialize;
mod seal;
mod spool;
pub mod verify_tree;
pub use seal::{CaptureSeal, SealDigest, SealedCapture};
pub use spool::PayloadSpool;
pub use verify_tree::FidelityReport;

use crate::{level2::CheckedParts, verify_tree::Report};
use dirt_core::{
    graph::CaptureRecord,
    identity::{CaptureId, DatasetId, RepositoryId},
    manifest::EntryPath,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    ffi::OsStr,
    fmt,
    fs::File,
    io,
    path::Path,
};

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Capability {
    Publish,
    Verify,
    Restore,
    ListRecords,
    Inventory,
    Recover,
    ReportOrphans,
    CleanupOrphans,
    DirectTransfer,
}

impl Capability {
    #[must_use]
    pub fn token(self) -> &'static str {
        match self {
            Self::Publish => "publish",
            Self::Verify => "verify",
            Self::Restore => "restore",
            Self::ListRecords => "list-records",
            Self::Inventory => "inventory",
            Self::Recover => "recover",
            Self::ReportOrphans => "report-orphans",
            Self::CleanupOrphans => "cleanup-orphans",
            Self::DirectTransfer => "direct-transfer",
        }
    }
    #[must_use]
    pub fn parse(token: &str) -> Option<Self> {
        Some(match token {
            "publish" => Self::Publish,
            "verify" => Self::Verify,
            "restore" => Self::Restore,
            "list-records" => Self::ListRecords,
            "inventory" => Self::Inventory,
            "recover" => Self::Recover,
            "report-orphans" => Self::ReportOrphans,
            "cleanup-orphans" => Self::CleanupOrphans,
            "direct-transfer" => Self::DirectTransfer,
            _ => return None,
        })
    }
}

/// Stable category for a backend failure.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ErrorKind {
    NotFound,
    Integrity,
    Unavailable,
    Unauthorized,
    Busy,
    Unsupported,
    NativeFailure,
}

#[derive(Debug)]
pub struct BackendError {
    pub kind: ErrorKind,
    message: String,
    source: Option<Box<dyn Error + Send + Sync>>,
    fidelity: Option<Box<FidelityReport>>,
}

impl BackendError {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            source: None,
            fidelity: None,
        }
    }

    #[must_use]
    pub fn fidelity_report(&self) -> FidelityReport {
        self.fidelity.as_deref().cloned().unwrap_or_else(|| {
            FidelityReport::repository_error(
                self.kind == ErrorKind::Integrity,
                self.message.clone(),
            )
        })
    }

    #[must_use]
    pub fn with_fidelity_report(mut self, report: FidelityReport) -> Self {
        self.fidelity = Some(Box::new(report));
        self
    }

    #[must_use]
    pub fn with_source(mut self, source: impl Error + Send + Sync + 'static) -> Self {
        self.source = Some(Box::new(source));
        self
    }
}

impl fmt::Display for BackendError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(&self.message)
    }
}

impl Error for BackendError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.source.as_deref().map(|source| source as &dyn Error)
    }
}

impl From<io::Error> for BackendError {
    fn from(error: io::Error) -> Self {
        let kind = match error.kind() {
            io::ErrorKind::NotFound => ErrorKind::NotFound,
            io::ErrorKind::PermissionDenied => ErrorKind::Unauthorized,
            io::ErrorKind::WouldBlock => ErrorKind::Busy,
            _ => ErrorKind::NativeFailure,
        };
        Self::new(kind, error.to_string()).with_source(error)
    }
}

/// An opaque native identifier. The envelope admits a single nonempty,
/// printable text token. Adapters validate the native grammar and ownership.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NativeLocator(String);

impl NativeLocator {
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        token(text).then(|| Self(text.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for NativeLocator {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(self.as_str())
    }
}

#[must_use]
pub fn token(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_graphic())
}

#[must_use]
pub fn adapter_kind(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Adapter-specific text framed by a discriminator and payload version.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecoveryPayload {
    adapter: String,
    version: u32,
    text: String,
}

impl RecoveryPayload {
    #[must_use]
    pub fn parse(adapter: &str, version: u32, text: &str) -> Option<Self> {
        (adapter_kind(adapter)
            && version > 0
            && !text.is_empty()
            && !text.chars().any(char::is_control))
        .then(|| Self {
            adapter: adapter.into(),
            version,
            text: text.into(),
        })
    }

    #[must_use]
    pub fn adapter(&self) -> &str {
        &self.adapter
    }
    #[must_use]
    pub fn version(&self) -> u32 {
        self.version
    }
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Checkpoint {
    name: String,
    detail: NativeLocator,
}

impl Checkpoint {
    #[must_use]
    pub fn parse(name: &str, detail: &str) -> Option<Self> {
        if !adapter_kind(name) {
            return None;
        }
        Some(Self {
            name: name.into(),
            detail: NativeLocator::parse(detail)?,
        })
    }
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }
    #[must_use]
    pub fn detail(&self) -> &str {
        self.detail.as_str()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PairPresence {
    pub complete: bool,
    pub record: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PublicationStatus {
    Available,
    Partial,
    Failed,
}

#[derive(Debug)]
pub struct Publication {
    pub complete: NativeLocator,
    pub record: NativeLocator,
}

pub type VerifiedCapture = (CaptureRecord, CheckedParts);
pub type Result<T> = std::result::Result<T, BackendError>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecoveryMode {
    ResumePublication,
    ReportOrphans,
}

#[derive(Debug)]
pub enum PublicationRecovery {
    Completed,
    Pending,
    Rejected,
    Orphan(NativeLocator),
    OrphanRemoved(NativeLocator),
}

#[derive(Clone, Copy)]
pub struct Scope<'a> {
    /// Installation-owned, per-repository persistent adapter state.
    pub state: &'a Path,
    /// Installation-owned scratch for this operation.
    pub work: &'a Path,
    /// Kept open by the coordinator until native work has quiesced.
    pub lock: Option<&'a File>,
}

#[derive(Clone, Copy)]
pub struct CaptureKey {
    pub dataset: DatasetId,
    pub capture: CaptureId,
}

#[derive(Clone, Copy)]
pub struct Pending<'a> {
    pub key: CaptureKey,
    pub payload: &'a RecoveryPayload,
    pub checkpoints: &'a [Checkpoint],
}

/// Native marker and unpublished object inventory for explicit cancellation.
pub struct CancellationState {
    pub presence: PairPresence,
    pub orphan: Option<NativeLocator>,
}

/// Durable native progress supplied by the operation coordinator.
pub trait PublicationJournal {
    fn checkpoints(&self) -> &[Checkpoint];
    /// Appends a native checkpoint before the adapter makes the next change.
    ///
    /// # Errors
    /// Returns a journal or durability failure.
    fn record(&mut self, name: &str, detail: &str) -> Result<()>;
    fn boundary(&self, name: &str);
    /// Atomically writes adapter-specific state in an installation-owned directory.
    ///
    /// # Errors
    /// Returns a filesystem or durability failure.
    fn replace_state(&self, root: &Path, name: &str, boundary: &str, bytes: &[u8]) -> Result<()>;
}

/// A caller-opened repository. Each adapter validates its own recovery text
/// and checkpoints before reading or changing native state. Optional operations
/// advertise their support through capabilities.
pub trait RepositoryBackend {
    fn kind(&self) -> &'static str;
    fn locator(&self) -> &OsStr;
    /// # Errors
    /// Fails when the native identity is inaccessible or has changed.
    fn fingerprint(&self) -> Result<String>;
    fn capabilities(&self) -> BTreeSet<Capability>;
    /// # Errors
    /// Fails when a publication payload cannot be reserved.
    fn prepare_publish(&self) -> Result<RecoveryPayload>;
    /// Reads the identity and explicitly configured legacy transfer targets.
    ///
    /// # Errors
    /// Returns an integrity error for an invalid or unsupported payload.
    fn publication_bindings(
        &self,
        payload: &RecoveryPayload,
    ) -> Result<(String, BTreeMap<RepositoryId, String>)>;
    /// # Errors
    /// Fails on invalid bindings, checkpoints, logical objects or native writes.
    fn publish(
        &self,
        scope: Scope<'_>,
        payload: &RecoveryPayload,
        capture: &SealedCapture,
        journal: &mut dyn PublicationJournal,
    ) -> Result<Publication>;
    /// # Errors
    /// Fails on invalid bindings, checkpoints or unsuccessful recovery.
    fn recover(
        &self,
        scope: Scope<'_>,
        pending: Pending<'_>,
        capture: &mut dyn FnMut() -> Result<SealedCapture>,
        mode: RecoveryMode,
        journal: &mut dyn PublicationJournal,
    ) -> Result<PublicationRecovery>;
    /// Inspects native state without resuming publication or deleting anything.
    ///
    /// # Errors
    /// Fails when native commitment or orphan ownership cannot be determined.
    fn cancellation_state(
        &self,
        _scope: Scope<'_>,
        key: CaptureKey,
        _pending: Option<Pending<'_>>,
    ) -> Result<CancellationState> {
        Ok(CancellationState {
            presence: self.presence(key)?,
            orphan: None,
        })
    }

    /// # Errors
    /// Fails when the exact locator is no longer an owned unpublished object.
    fn cleanup(
        &self,
        scope: Scope<'_>,
        pending: Pending<'_>,
        locator: &NativeLocator,
        journal: &mut dyn PublicationJournal,
    ) -> Result<()>;
    /// # Errors
    /// Fails when inventory or the publication state cannot be read.
    fn status(
        &self,
        scope: Scope<'_>,
        capture: CaptureId,
        pending: Option<Pending<'_>>,
    ) -> Result<PublicationStatus>;
    /// # Errors
    /// Fails when records cannot be read or verified.
    fn records(&self, dataset: Option<DatasetId>) -> Result<Vec<CaptureRecord>>;
    /// # Errors
    /// Fails when native presence cannot be determined.
    fn presence(&self, key: CaptureKey) -> Result<PairPresence>;
    /// # Errors
    /// Fails when the binding cannot be checked or verified objects cannot be retrieved.
    fn retrieve(
        &self,
        scope: Scope<'_>,
        binding: &RecoveryPayload,
        key: CaptureKey,
        native: &Path,
    ) -> Result<VerifiedCapture>;
    /// # Errors
    /// Fails when the binding is invalid or the installed tree fails verification.
    fn verify_installed(
        &self,
        scope: Scope<'_>,
        binding: &RecoveryPayload,
        key: CaptureKey,
        destination: &Path,
        denied: &BTreeSet<EntryPath>,
    ) -> Result<Report>;
    /// # Errors
    /// Fails when the adapter-specific restore binding is invalid.
    fn restore_fingerprint(&self, payload: &RecoveryPayload) -> Result<String>;
    /// # Errors
    /// Fails when the native identity cannot be bound for verification.
    fn prepare_verification(&self) -> Result<RecoveryPayload> {
        let identity = self.fingerprint()?;
        RecoveryPayload::parse(self.kind(), 1, &identity)
            .ok_or_else(|| BackendError::new(ErrorKind::Integrity, "invalid native binding"))
    }

    /// # Errors
    /// Fails when the native identity is unavailable.
    fn prepare_restore(&self, _key: CaptureKey) -> Result<RecoveryPayload> {
        self.prepare_verification()
    }
}
