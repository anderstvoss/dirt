#![doc = include_str!("../README.md")]
#![forbid(unsafe_code)]

use std::{
    collections::BTreeMap,
    fmt, io,
    path::{Path, PathBuf},
};

use dirt_core::{
    identity::{CaptureId, DatasetId},
    manifest::{EntryPath, Ownership, Timestamp},
    observations::ObservationTable,
};

mod clock;
#[cfg(target_os = "linux")]
pub mod durable;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub mod materialize;
mod names;
pub mod source;
#[cfg(target_os = "linux")]
pub mod sparse;

pub use clock::{CaptureStart, Clock, OsClock};
#[cfg(target_os = "linux")]
pub use names::{LinuxNameResolver, ParseCounts};
pub use names::{Lookup, LookupFailure, NameResolver, OsNameResolver, owner_names};

/// Filesystem fields with distinct fidelity requirements.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Field {
    Entry,
    Content,
    Mode,
    Mtime,
    Ownership,
    Hardlinks,
    Xattrs,
    Xattr(Vec<u8>),
}

#[derive(Debug)]
pub enum PlatformError {
    UnsupportedPlatform {
        operation: &'static str,
    },
    Filesystem {
        operation: &'static str,
        path: PathBuf,
        field: Field,
        source: io::Error,
    },
    UnstableXattrs {
        path: PathBuf,
        attribute: Option<Vec<u8>>,
    },
    SymlinkMode {
        path: PathBuf,
    },
    ChangedEntry {
        path: PathBuf,
    },
    CaptureWatchOverflow,
    SpecialFile {
        path: PathBuf,
    },
    SparseExtentsUnavailable {
        path: PathBuf,
        source: io::Error,
    },
    Random(io::Error),
}

impl fmt::Display for PlatformError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedPlatform { operation } => {
                write!(out, "{operation} is unsupported on this platform")
            }
            Self::Filesystem {
                operation,
                path,
                field,
                source,
            } => write!(
                out,
                "{operation} {field:?} at {}: {source}",
                escaped_path(path)
            ),
            Self::UnstableXattrs { path, attribute } => {
                write!(
                    out,
                    "xattrs changed while reading {} ({attribute:?})",
                    escaped_path(path)
                )
            }
            Self::ChangedEntry { path } => {
                write!(out, "entry changed while copying {}", escaped_path(path))
            }
            Self::CaptureWatchOverflow => write!(
                out,
                "source change event queue overflowed or could not be drained"
            ),
            Self::SpecialFile { path } => {
                write!(out, "cannot stage special file {}", escaped_path(path))
            }
            Self::SparseExtentsUnavailable { path, source } => {
                write!(
                    out,
                    "cannot verify sparse extents at {}: {source}",
                    escaped_path(path)
                )
            }
            Self::Random(source) => write!(out, "OS randomness: {source}"),
            Self::SymlinkMode { path } => {
                write!(out, "cannot set symlink mode at {}", escaped_path(path))
            }
        }
    }
}

fn escaped_path(path: &Path) -> impl fmt::Display + '_ {
    path.as_os_str().as_encoded_bytes().escape_ascii()
}

impl std::error::Error for PlatformError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Filesystem { source, .. }
            | Self::SparseExtentsUnavailable { source, .. }
            | Self::Random(source) => Some(source),
            _ => None,
        }
    }
}

#[cfg(target_os = "linux")]
fn filesystem_error(
    operation: &'static str,
    path: &Path,
    field: Field,
    source: impl Into<io::Error>,
) -> PlatformError {
    PlatformError::Filesystem {
        operation,
        path: path.to_owned(),
        field,
        source: source.into(),
    }
}

/// A declared visibility or filesystem capability limit for provenance.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum Limit {
    XattrsUnsupported { path: PathBuf },
    TrustedXattrsMayBeHidden,
}

pub type Attributes = BTreeMap<Vec<u8>, Vec<u8>>;

#[derive(Debug, Default, Eq, PartialEq)]
pub struct XattrRead {
    pub attributes: Attributes,
    pub limits: Vec<Limit>,
}

#[derive(Debug, Default)]
pub struct CopyReport {
    pub limits: std::collections::BTreeSet<Limit>,
    /// Metadata the destination refused. Callers still verify the staged tree.
    pub differences: Vec<PlatformError>,
}

/// Swappable source for creating IDs. Implementations must fill the entire slice.
pub trait RandomSource {
    /// # Errors
    /// Returns an error when the source cannot fill the slice.
    fn fill(&self, bytes: &mut [u8]) -> Result<(), PlatformError>;
}

pub struct OsRandom;

impl RandomSource for OsRandom {
    fn fill(&self, bytes: &mut [u8]) -> Result<(), PlatformError> {
        random_bytes(bytes)
    }
}

/// Fills the slice from the OS, waiting for entropy initialization.
/// # Errors
/// Returns a typed error if the source fails or the platform is unsupported.
pub fn random_bytes(bytes: &mut [u8]) -> Result<(), PlatformError> {
    dispatch!("OS randomness", random_bytes(bytes))
}

/// Creates a v4 dataset ID with the supplied randomness.
/// # Errors
/// Returns the random source's error.
pub fn new_dataset_id(source: &dyn RandomSource) -> Result<DatasetId, PlatformError> {
    let mut bytes = [0; 16];
    source.fill(&mut bytes)?;
    Ok(DatasetId::from_random_bytes(bytes))
}

/// Creates a random v4 capture ID with the supplied randomness.
/// # Errors
/// Returns the random source's error.
pub fn new_capture_id(source: &dyn RandomSource) -> Result<CaptureId, PlatformError> {
    let mut bytes = [0; 16];
    source.fill(&mut bytes)?;
    Ok(CaptureId::from_random_bytes(bytes))
}

macro_rules! dispatch {
    ($operation:literal, $function:ident($($arg:ident),*)) => {{
        #[cfg(target_os = "linux")]
        { linux::$function($($arg),*) }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = ($($arg,)*);
            Err(PlatformError::UnsupportedPlatform { operation: $operation })
        }
    }};
}
use dispatch;

/// Reads all visible xattrs without following the final component.
/// # Errors
/// Returns an error on an unreadable or unstable field, or an unsupported platform.
pub fn read_xattrs(path: &Path) -> Result<XattrRead, PlatformError> {
    dispatch!("read xattrs", read_xattrs(path))
}

/// Sets one opaque attribute without following the final component.
/// # Errors
/// Returns an error if the attribute cannot be set.
pub fn set_xattr(path: &Path, name: &[u8], value: &[u8]) -> Result<(), PlatformError> {
    dispatch!("set xattr", set_xattr(path, name, value))
}

/// Removes one opaque attribute without following the final component.
/// # Errors
/// Returns an error if the attribute cannot be removed.
pub fn remove_xattr(path: &Path, name: &[u8]) -> Result<(), PlatformError> {
    dispatch!("remove xattr", remove_xattr(path, name))
}

/// Looks up the birth-time observation without following the final component.
/// On Linux, missing or unreadable birth time is represented by `Ok(None)`.
/// # Errors
/// Returns a typed unsupported-platform error on other operating systems.
pub fn birth_time(path: &Path) -> Result<Option<Timestamp>, PlatformError> {
    #[cfg(target_os = "linux")]
    {
        Ok(linux::birth_time(path))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = path;
        Err(PlatformError::UnsupportedPlatform {
            operation: "birth time",
        })
    }
}

/// Collects the available birth times into the unhashed observations section.
#[must_use]
pub fn birth_times<P: AsRef<Path>>(
    entries: impl IntoIterator<Item = (EntryPath, P)>,
) -> ObservationTable<EntryPath, Timestamp> {
    if cfg!(target_os = "linux") {
        ObservationTable::Supported(
            entries
                .into_iter()
                .filter_map(|(entry, path)| {
                    birth_time(path.as_ref())
                        .ok()
                        .flatten()
                        .map(|time| (entry, time))
                })
                .collect(),
        )
    } else {
        ObservationTable::Unsupported
    }
}

/// Sets numeric ownership without following the final component.
/// # Errors
/// Returns an error if ownership cannot be applied.
pub fn set_owner(path: &Path, owner: Ownership) -> Result<(), PlatformError> {
    dispatch!("set ownership", set_owner(path, owner))
}

/// Sets mtime at full precision without touching atime or following the final component.
/// # Errors
/// Returns an error if mtime cannot be applied.
pub fn set_mtime(path: &Path, mtime: Timestamp) -> Result<(), PlatformError> {
    dispatch!("set mtime", set_mtime(path, mtime))
}

/// Copies a directory tree into a fresh entry in a private staging directory.
/// # Errors
/// Returns an error on inaccessible required fields, unsupported kinds or failed
/// creation. The caller owns the private directory and cleans up incomplete copies.
pub fn copy_tree(source: &Path, destination: &Path) -> Result<CopyReport, PlatformError> {
    dispatch!("stage tree", copy_tree(source, destination))
}

/// Clones or copies a regular file's data and sparse extents into a new file.
/// The destination starts with private permissions and receives no source metadata.
///
/// # Errors
/// Returns an error if the source changes, a required operation fails, or the
/// source is a symlink or special file. The caller cleans up incomplete output.
pub fn copy_payload(source: &Path, destination: &Path) -> Result<(), PlatformError> {
    dispatch!("copy payload", copy_payload(source, destination))
}

/// Replaces the visible xattr set, retaining each rejection for the caller's report.
/// # Errors
/// Returns an error when the existing fields cannot be read.
pub fn apply_xattrs(
    path: &Path,
    expected: &Attributes,
) -> Result<Vec<PlatformError>, PlatformError> {
    dispatch!("apply xattrs", apply_xattrs(path, expected))
}

/// Sets permission and special mode bits without following the final component.
/// # Errors
/// Returns an error for a symlink, unavailable procfs, or failed mode update.
pub fn set_mode(path: &Path, mode: u32) -> Result<(), PlatformError> {
    dispatch!("set mode", set_mode(path, mode))
}

#[cfg(all(test, target_os = "linux"))]
mod tests;
