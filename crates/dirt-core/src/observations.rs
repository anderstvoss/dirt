//! Capture observations kept separately from restorable filesystem state.

use std::collections::BTreeMap;

use crate::manifest::{EntryPath, Timestamp};

/// A source capability and the values recorded for it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ObservationTable<K, V> {
    Unsupported,
    /// An absent key means no value was recorded.
    Supported(BTreeMap<K, V>),
}

/// Per-capture observations available for inspection.
///
/// Restore verification and ownership mapping do not use these values.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Observations {
    pub users: ObservationTable<u32, Vec<u8>>,
    pub groups: ObservationTable<u32, Vec<u8>>,
    pub birth_times: ObservationTable<EntryPath, Timestamp>,
}
