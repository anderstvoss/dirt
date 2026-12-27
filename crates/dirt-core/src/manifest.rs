//! Validated, I/O-free filesystem manifests. The root directory may carry metadata.
//!
//! A manifest is capture data and stays outside the capture record, which
//! refers to the captured state by digest only.

use std::{collections::BTreeMap, fmt};

use crate::{
    attribute::{Attribute, AttributeKey, Value},
    digest::ContentDigest,
    encoding::{write_path, write_path_component},
};

/// Root or a relative path ordered lexicographically by raw bytes within each component.
///
/// A parent sorts before its descendants. For example, `a` sorts before
/// `a/b`, which sorts before `a-b`. Bytewise sorting of slash-joined paths
/// would place `a-b` before `a/b`. The plaintext encoding will use the
/// component-wise order.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct EntryPath(Vec<Vec<u8>>);

impl fmt::Display for EntryPath {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut path = String::new();
        write_path(&mut path, self);
        out.write_str(&path)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PathError {
    EmptyPath,
    InvalidComponent { index: usize, bytes: Vec<u8> },
}

impl fmt::Display for PathError {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyPath => write!(output, "an entry path requires at least one component"),
            Self::InvalidComponent { index, bytes } => {
                let mut component = String::new();
                if bytes.is_empty() {
                    component.push_str("<empty>");
                } else {
                    write_path_component(&mut component, bytes);
                }
                write!(output, "invalid component at index {index}: {component}")
            }
        }
    }
}

impl std::error::Error for PathError {}

impl EntryPath {
    /// The capture root as a metadata path.
    #[must_use]
    pub fn root() -> Self {
        Self(Vec::new())
    }

    #[must_use]
    pub fn is_root(&self) -> bool {
        self.0.is_empty()
    }

    /// Creates an entry path without interpreting component encoding.
    ///
    /// # Errors
    ///
    /// Rejects empty paths and components that are empty, dot, dot-dot, or
    /// contain a slash or NUL.
    pub fn new(components: Vec<Vec<u8>>) -> Result<Self, PathError> {
        if components.is_empty() {
            return Err(PathError::EmptyPath);
        }
        for (index, bytes) in components.iter().enumerate() {
            if matches!(bytes.as_slice(), b"" | b"." | b"..")
                || bytes.iter().any(|&byte| matches!(byte, b'/' | 0))
            {
                return Err(PathError::InvalidComponent {
                    index,
                    bytes: bytes.clone(),
                });
            }
        }
        Ok(Self(components))
    }

    #[must_use]
    pub fn components(&self) -> &[Vec<u8>] {
        &self.0
    }

    pub(crate) fn name_and_parent(&self) -> (&[u8], &[Vec<u8>]) {
        let (name, parent) = self.0.split_last().expect("validated nonempty path");
        (name, parent)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum EntryKind {
    Directory,
    RegularFile {
        size: u64,
        digest: ContentDigest,
    },
    /// Raw target bytes, including absolute or dangling targets.
    Symlink {
        target: Vec<u8>,
    },
    Fifo,
    Device {
        kind: DeviceKind,
        major: u32,
        minor: u32,
    },
    Unsupported(UnsupportedKind),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DeviceKind {
    Character,
    Block,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UnsupportedKind {
    Socket,
    Other,
}

impl fmt::Display for UnsupportedKind {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(match self {
            Self::Socket => "socket",
            Self::Other => "other",
        })
    }
}

/// A Unix timestamp in whole seconds and a nonnegative nanosecond offset.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Timestamp {
    pub seconds: i64,
    pub nanoseconds: u32,
}

/// Modification time expressed in seconds and nanoseconds.
pub type ModificationTime = Timestamp;

/// POSIX-profile ownership, encoded as `owner=UID:GID` in v1.
///
/// Other profiles, such as Windows ownership by SID, will get their own
/// form in the versioned grammar.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Ownership {
    pub uid: u32,
    pub gid: u32,
}

/// Identifies hardlinks within one manifest.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct HardlinkGroup(pub Vec<u8>);

/// Provisional observed metadata (see issue #13).
///
/// ACL representation, birth time and sparse layout are follow-ups.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct EntryMetadata {
    pub mode: Option<u32>,
    pub owner: Option<Ownership>,
    pub mtime: Option<ModificationTime>,
    pub xattrs: Option<BTreeMap<Vec<u8>, Vec<u8>>>,
    pub hardlink_group: Option<HardlinkGroup>,
    pub extended: BTreeMap<AttributeKey, Attribute>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Entry {
    pub path: EntryPath,
    pub kind: EntryKind,
    pub metadata: EntryMetadata,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ManifestError {
    DuplicatePath(EntryPath),
    MissingParent {
        path: EntryPath,
        parent: EntryPath,
    },
    ParentNotDirectory {
        path: EntryPath,
        parent: EntryPath,
    },
    UnsupportedKind {
        path: EntryPath,
        kind: UnsupportedKind,
    },
    InvalidDeviceNumber(EntryPath),
    InvalidRootKind(EntryPath),
    InvalidAttribute {
        path: EntryPath,
        key: AttributeKey,
    },
    HardlinkOnNonRegularFile(EntryPath),
    InconsistentHardlinkGroup {
        first: EntryPath,
        other: EntryPath,
    },
}

impl fmt::Display for ManifestError {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicatePath(path) => write!(output, "duplicate entry path {path}"),
            Self::MissingParent { path, parent } => {
                write!(output, "entry {path} has missing parent {parent}")
            }
            Self::ParentNotDirectory { path, parent } => {
                write!(output, "entry {path} has non-directory parent {parent}")
            }
            Self::UnsupportedKind { path, kind } => {
                write!(output, "entry {path} has unsupported kind {kind}")
            }
            Self::InvalidDeviceNumber(path) => write!(
                output,
                "entry {path} has a device number outside the Linux range"
            ),
            Self::InvalidRootKind(path) => write!(output, "root {path} must be a directory"),
            Self::InvalidAttribute { path, key } => {
                write!(output, "invalid attribute {} on {path}", key.as_str())
            }
            Self::HardlinkOnNonRegularFile(path) => {
                write!(output, "hardlink group on non-regular entry {path}")
            }
            Self::InconsistentHardlinkGroup { first, other } => {
                write!(output, "hardlink entries {first} and {other} disagree")
            }
        }
    }
}

impl std::error::Error for ManifestError {}

/// Validated entries in component-wise raw-byte path order (see [`EntryPath`]).
///
/// The plaintext encoding will use this order.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Manifest {
    root: Option<Entry>,
    entries: Vec<Entry>,
}

impl Manifest {
    #[must_use]
    pub fn root(&self) -> Option<&Entry> {
        self.root.as_ref()
    }

    pub fn all_entries(&self) -> impl Iterator<Item = &Entry> {
        self.root.iter().chain(&self.entries)
    }

    /// Primary file content and referenced extended attribute payloads.
    pub fn payloads(&self) -> impl Iterator<Item = (&ContentDigest, u64)> {
        self.all_entries().flat_map(|entry| {
            let content = match &entry.kind {
                EntryKind::RegularFile { size, digest } => Some((digest, *size)),
                _ => None,
            };
            content
                .into_iter()
                .chain(entry.metadata.extended.values().filter_map(|attribute| {
                    match &attribute.value {
                        Value::Payload { size, digest } => Some((digest, *size)),
                        Value::Inline(_) => None,
                    }
                }))
        })
    }

    #[must_use]
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }
}

#[derive(Debug, Default)]
pub struct ManifestBuilder {
    entries: Vec<Entry>,
}

impl ManifestBuilder {
    pub fn push(&mut self, entry: Entry) {
        self.entries.push(entry);
    }

    /// Validates entries and returns a manifest in component-wise path order.
    /// Observed mode, ownership, modification time and xattrs must agree across hardlinks.
    /// A missing value leaves that field unconstrained for the entry.
    ///
    /// # Errors
    ///
    /// Returns a typed error for duplicate paths, unsupported entry kinds,
    /// missing or non-directory parents, invalid device numbers or invalid hardlink groups.
    pub fn build(mut self) -> Result<Manifest, ManifestError> {
        let entries = &mut self.entries;
        entries.sort_unstable_by(|left, right| left.path.cmp(&right.path));
        for pair in entries.windows(2) {
            if pair[0].path == pair[1].path {
                return Err(ManifestError::DuplicatePath(pair[0].path.clone()));
            }
        }

        let mut hardlinks = BTreeMap::new();
        for entry in entries.iter() {
            let path = &entry.path;
            if path.is_root() && entry.kind != EntryKind::Directory {
                return Err(ManifestError::InvalidRootKind(path.clone()));
            }
            for (key, attribute) in &entry.metadata.extended {
                if let Some(row) = key.registration()
                    && !row.accepts(attribute, &entry.kind)
                {
                    return Err(ManifestError::InvalidAttribute {
                        path: path.clone(),
                        key: key.clone(),
                    });
                }
            }
            if let EntryKind::Unsupported(kind) = entry.kind {
                return Err(ManifestError::UnsupportedKind {
                    path: path.clone(),
                    kind,
                });
            }
            if let EntryKind::Device { major, minor, .. } = entry.kind
                && (major >= (1 << 12) || minor >= (1 << 20))
            {
                return Err(ManifestError::InvalidDeviceNumber(path.clone()));
            }
            let parent = path.0.split_last().map_or(&[][..], |(_, parent)| parent);
            if !parent.is_empty() {
                match entries.binary_search_by(|entry| entry.path.components().cmp(parent)) {
                    Ok(index) if entries[index].kind == EntryKind::Directory => {}
                    Ok(_) => {
                        return Err(ManifestError::ParentNotDirectory {
                            path: path.clone(),
                            parent: EntryPath(parent.to_vec()),
                        });
                    }
                    Err(_) => {
                        return Err(ManifestError::MissingParent {
                            path: path.clone(),
                            parent: EntryPath(parent.to_vec()),
                        });
                    }
                }
            }

            if let Some(group) = &entry.metadata.hardlink_group {
                let EntryKind::RegularFile { size, digest } = &entry.kind else {
                    return Err(ManifestError::HardlinkOnNonRegularFile(path.clone()));
                };
                let sparse = entry
                    .metadata
                    .extended
                    .iter()
                    .find(|(key, _)| key.as_str() == crate::attribute::LINUX_DATA);
                let (first, first_size, first_digest, first_sparse, metadata) = hardlinks
                    .entry(group)
                    .or_insert_with(|| (path, size, digest, sparse, HardlinkMetadata::default()));
                if (size, digest, sparse) != (*first_size, *first_digest, *first_sparse) {
                    return Err(ManifestError::InconsistentHardlinkGroup {
                        first: (*first).clone(),
                        other: path.clone(),
                    });
                }
                metadata.check(path, &entry.metadata)?;
            }
        }
        let root = entries
            .first()
            .is_some_and(|entry| entry.path.is_root())
            .then(|| entries.remove(0));
        Ok(Manifest {
            root,
            entries: self.entries,
        })
    }
}

type Observation<'a, T> = Option<(&'a EntryPath, &'a T)>;

#[derive(Default)]
struct HardlinkMetadata<'a> {
    mode: Observation<'a, u32>,
    owner: Observation<'a, Ownership>,
    mtime: Observation<'a, ModificationTime>,
    xattrs: Observation<'a, BTreeMap<Vec<u8>, Vec<u8>>>,
    extended: BTreeMap<&'a AttributeKey, Observation<'a, Attribute>>,
}

impl<'a> HardlinkMetadata<'a> {
    fn check(
        &mut self,
        path: &'a EntryPath,
        metadata: &'a EntryMetadata,
    ) -> Result<(), ManifestError> {
        check_observation(&mut self.mode, path, metadata.mode.as_ref())?;
        check_observation(&mut self.owner, path, metadata.owner.as_ref())?;
        check_observation(&mut self.mtime, path, metadata.mtime.as_ref())?;
        check_observation(&mut self.xattrs, path, metadata.xattrs.as_ref())?;
        for (key, attribute) in &metadata.extended {
            check_observation(self.extended.entry(key).or_default(), path, Some(attribute))?;
        }
        Ok(())
    }
}

fn check_observation<'a, T: Eq>(
    observed: &mut Observation<'a, T>,
    path: &'a EntryPath,
    value: Option<&'a T>,
) -> Result<(), ManifestError> {
    if let Some(value) = value {
        let (first, previous) = *observed.get_or_insert((path, value));
        if value != previous {
            return Err(ManifestError::InconsistentHardlinkGroup {
                first: first.clone(),
                other: path.clone(),
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
