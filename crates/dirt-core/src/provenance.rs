//! Capture event metadata, limited to portable, declared facts.

use std::{collections::BTreeSet, num::NonZeroU16};

use crate::manifest::{EntryPath, Timestamp};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Provider {
    LinuxLive,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Consistency {
    LiveMutationDetected,
    FilesystemSnapshot,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum NotificationLimit {
    NoSpace,
    FileLimit,
    NoMemory,
}

/// Declaration order is the canonical encoding order.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum DeclaredLimit {
    BirthTimesUnavailable,
    ChangeNotificationUnavailable(NotificationLimit),
    LiveDetectionGaps,
    OwnerNamesUnavailable,
    SparseExtentLayout,
    TrustedXattrsMayBeHidden,
    UnsavedApplicationState,
    XattrsUnsupported(EntryPath),
    SocketSkipped(EntryPath),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Provenance {
    pub provider: Provider,
    pub consistency: Consistency,
    pub attempts: NonZeroU16,
    pub started: Timestamp,
    pub finished: Timestamp,
    pub exclusions: BTreeSet<EntryPath>,
    pub limits: BTreeSet<DeclaredLimit>,
}
