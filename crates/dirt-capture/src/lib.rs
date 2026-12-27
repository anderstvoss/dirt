//! Candidate source acquisition contracts for dirt.
#![doc = include_str!("../README.md")]
#![forbid(unsafe_code)]

use std::{
    collections::BTreeSet,
    io::{self, Read},
    path::Path,
};

use dirt_core::manifest::Timestamp;
pub use dirt_platform::source::RelativePath;
use dirt_platform::{PlatformError, XattrRead, source::Stamp};

#[cfg(target_os = "linux")]
mod live;
#[cfg(target_os = "linux")]
mod scanner;
#[cfg(target_os = "linux")]
mod spool;
#[cfg(target_os = "linux")]
pub use dirt_backend::PayloadSpool;

#[cfg(target_os = "linux")]
pub use live::LinuxLive;
#[cfg(target_os = "linux")]
pub use scanner::*;

use dirt_platform::source::NotificationLimit;

/// A provider's guarantee for the tree it acquires.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Consistency {
    LiveMutationDetected,
    FilesystemSnapshot,
}

impl Consistency {
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::LiveMutationDetected => "live, mutation-detected, not atomic",
            Self::FilesystemSnapshot => "filesystem snapshot",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Capabilities {
    pub provider: dirt_core::provenance::Provider,
    pub consistency: Consistency,
    pub birth_time: bool,
}

/// Candidate provider contract under #15. Each acquisition owns its view
/// and any lease needed to keep entry handles and byte streams valid.
pub trait Provider {
    type View: AcquiredView;

    fn capabilities(&self) -> Capabilities;

    /// # Errors
    /// Returns a typed error if a fresh view cannot be acquired.
    fn acquire(&self, source: &Path) -> Result<Self::View, PlatformError>;
}

/// Candidate handle-based read contract. Implementors report changed bindings
/// as `ChangedEntry` and ensure content streams belong to the given stamp.
pub trait AcquiredView {
    type Node: SourceEntry;

    /// # Errors
    /// Fails if the root has become unavailable or was replaced.
    fn root(&self) -> Result<Self::Node, PlatformError>;

    /// # Errors
    /// Fails if staging could contaminate the acquired tree.
    fn check_staging(&self, parent: &Path) -> Result<(), PlatformError>;

    /// Registers a pinned entry for provider-specific mutation detection.
    /// # Errors
    /// Fails if mandatory change detection cannot be established.
    fn watch(&self, _: &Self::Node, _: &Stamp) -> Result<(), PlatformError> {
        Ok(())
    }

    /// Drains additional detected changes after the metadata checks.
    /// # Errors
    /// Fails if change notifications were lost or could not be read.
    fn changes(&self) -> Result<BTreeSet<RelativePath>, PlatformError> {
        Ok(BTreeSet::new())
    }

    fn notification_limit(&self) -> Option<NotificationLimit> {
        None
    }

    /// Reports space available for a new payload in the private staging directory.
    /// # Errors
    /// Returns an error when available space cannot be queried.
    #[cfg(target_os = "linux")]
    fn available(&self, stage: &dirt_platform::source::Stage) -> io::Result<u64> {
        stage.available()
    }

    fn trusted_xattrs_visible(&self) -> bool;
}

pub trait SourceEntry {
    /// # Errors
    /// Fails when required metadata cannot be read.
    fn stamp(&self) -> Result<Stamp, PlatformError>;

    /// # Errors
    /// Fails when a directory cannot be enumerated.
    fn names(&self) -> Result<Vec<Vec<u8>>, PlatformError>;

    /// # Errors
    /// Fails when the named binding cannot be acquired.
    fn child(&self, name: &[u8]) -> Result<Self, PlatformError>
    where
        Self: Sized;

    /// # Errors
    /// Fails if a symlink target cannot be read.
    fn target(&self) -> Result<Vec<u8>, PlatformError>;

    /// # Errors
    /// Fails when required xattrs cannot be read.
    fn xattrs(&self, trusted_visible: bool) -> Result<XattrRead, Vec<PlatformError>>;

    fn birth_time(&self) -> Option<Timestamp>;

    /// # Errors
    /// Fails when the stream cannot be read, when its stamp changes, or
    /// when the consumer fails.
    fn stream(
        &self,
        before: &Stamp,
        consume: &mut dyn FnMut(&mut dyn Read) -> io::Result<()>,
    ) -> Result<(), PlatformError>;

    /// Streams the payload and returns the observed logical data ranges, or
    /// `None` when this provider cannot observe them.
    ///
    /// # Errors
    /// Fails when required content cannot be read or the inode changes.
    fn stream_with_data_ranges(
        &self,
        before: &Stamp,
        consume: &mut dyn FnMut(&mut dyn Read) -> io::Result<()>,
    ) -> Result<Option<Vec<std::ops::Range<u64>>>, PlatformError> {
        self.stream(before, consume).map(|()| None)
    }
}
