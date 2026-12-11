//! Acquisition evidence for one capture.

use std::{collections::BTreeSet, num::NonZeroU16};

use crate::manifest::{EntryPath, Timestamp};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProviderKind {
    LinuxLive,
}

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

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum NotificationLimit {
    NoSpace,
    FileLimit,
    NoMemory,
}

/// Variants and their payloads determine canonical limit row order.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum ProvenanceLimit {
    BirthTimesUnavailable,
    ChangeNotificationUnavailable(NotificationLimit),
    LiveDetectionGaps,
    OwnerNamesUnavailable,
    SparseExtentLayout,
    TrustedXattrsMayBeHidden,
    UnsavedApplicationState,
    XattrsUnsupported(EntryPath),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Provenance {
    pub provider: ProviderKind,
    pub consistency: Consistency,
    pub attempts: NonZeroU16,
    pub started: Timestamp,
    pub finished: Timestamp,
    pub exclusions: BTreeSet<EntryPath>,
    pub limits: BTreeSet<ProvenanceLimit>,
}
