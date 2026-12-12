//! Directory verification for the Linux capture profile.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, Metadata},
    io::{self, Read},
    os::unix::{
        ffi::OsStrExt,
        fs::{FileTypeExt, MetadataExt},
    },
    path::{Path, PathBuf},
};

use dirt_core::{
    digest::DigestValue,
    manifest::{DeviceKind, EntryKind, EntryPath, HardlinkGroup, Manifest, Ownership},
};

use dirt_platform::{Attributes, Limit, PlatformError, XattrRead};

/// Reads opaque xattrs and their visibility limits.
pub trait Xattrs {
    /// Returns all visible attributes and limits, or `None` if the reader is unavailable.
    /// # Errors
    /// Returns a typed error when a supported read fails.
    fn read(&self, path: &Path) -> Result<Option<XattrRead>, PlatformError>;
}

pub struct PlatformXattrs;

impl Xattrs for PlatformXattrs {
    fn read(&self, path: &Path) -> Result<Option<XattrRead>, PlatformError> {
        dirt_platform::read_xattrs(path).map(Some)
    }
}

#[derive(Debug, Eq, PartialEq)]
pub enum Field {
    Missing,
    /// Linux denied creation of this device with EPERM.
    DeviceNotRestored,
    DeviceNumber,
    Extra,
    Kind,
    Size,
    Digest,
    Target,
    Mode,
    Ownership {
        expected: Ownership,
        actual: Ownership,
    },
    Mtime,
    MetadataApplication {
        field: dirt_platform::Field,
        operation: &'static str,
        reason: io::ErrorKind,
    },
    Hardlinks,
    Xattrs,
    Xattr {
        name: Vec<u8>,
    },
    XattrApplication {
        name: Vec<u8>,
        operation: &'static str,
        reason: io::ErrorKind,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub struct Difference {
    pub path: EntryPath,
    pub field: Field,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Verification {
    FullStateMatch,
    Partial,
    Mismatch,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub differences: Vec<Difference>,
    pub unverified: Vec<Difference>,
    pub limits: BTreeSet<Limit>,
}

impl Report {
    #[must_use]
    pub fn is_match(&self) -> bool {
        self.differences.is_empty() && self.unverified.is_empty()
    }

    #[must_use]
    pub fn verification(&self) -> Verification {
        if self.is_match() {
            Verification::FullStateMatch
        } else if !self.unverified.is_empty()
            || self.can_install()
            || self.differences.iter().any(|difference| {
                matches!(
                    difference.field,
                    Field::DeviceNotRestored
                        | Field::MetadataApplication { .. }
                        | Field::XattrApplication { .. }
                )
            })
        {
            Verification::Partial
        } else {
            Verification::Mismatch
        }
    }

    /// Records device creation denials observed during materialization.
    pub fn report_denied_devices(&mut self, manifest: &Manifest, paths: &BTreeSet<EntryPath>) {
        for path in paths {
            let Some(entry) = manifest
                .entries()
                .binary_search_by(|entry| entry.path.cmp(path))
                .ok()
                .and_then(|index| manifest.entries().get(index))
            else {
                continue;
            };
            if !matches!(entry.kind, EntryKind::Device { .. }) {
                continue;
            }
            if let Some(difference) = self
                .differences
                .iter_mut()
                .find(|difference| difference.path == *path && difference.field == Field::Missing)
            {
                difference.field = Field::DeviceNotRestored;
            } else {
                self.difference(path, Field::DeviceNotRestored);
            }
        }
    }

    /// A complete match or an outcome with only denied device nodes.
    #[must_use]
    pub fn matches_except_denied_devices(&self) -> bool {
        self.unverified.is_empty()
            && self
                .differences
                .iter()
                .all(|diff| diff.field == Field::DeviceNotRestored)
    }

    #[must_use]
    pub fn can_install(&self) -> bool {
        let reportable: BTreeSet<_> = self
            .differences
            .iter()
            .filter_map(|diff| match &diff.field {
                Field::XattrApplication {
                    name,
                    reason: io::ErrorKind::PermissionDenied | io::ErrorKind::Unsupported,
                    ..
                } => Some((&diff.path, name)),
                _ => None,
            })
            .collect();
        self.unverified.is_empty()
            && self.differences.iter().all(|diff| match &diff.field {
                Field::Ownership { .. } | Field::DeviceNotRestored => true,
                Field::Xattr { name } | Field::XattrApplication { name, .. } => {
                    reportable.contains(&(&diff.path, name))
                }
                _ => false,
            })
    }

    /// Records a filesystem difference found during verification.
    pub fn difference(&mut self, path: &EntryPath, field: Field) {
        self.differences.push(Difference {
            path: path.clone(),
            field,
        });
    }
}

type Entries = BTreeMap<EntryPath, (PathBuf, Metadata)>;
type Inode = (u64, u64);

fn read_error(
    operation: &'static str,
    path: &Path,
    field: dirt_platform::Field,
    source: io::Error,
) -> PlatformError {
    PlatformError::Filesystem {
        operation,
        path: path.to_owned(),
        field,
        source,
    }
}

fn entries(root: &Path) -> Result<Entries, PlatformError> {
    let entry_error =
        |path: &Path, source| read_error("inspect", path, dirt_platform::Field::Entry, source);
    if !fs::symlink_metadata(root)
        .map_err(|error| entry_error(root, error))?
        .is_dir()
    {
        return Err(entry_error(
            root,
            io::Error::new(io::ErrorKind::InvalidInput, "tree root must be a directory"),
        ));
    }
    let mut found = BTreeMap::new();
    let mut pending = vec![(root.to_path_buf(), Vec::new())];
    while let Some((parent, prefix)) = pending.pop() {
        for child in fs::read_dir(&parent).map_err(|error| entry_error(&parent, error))? {
            let child = child.map_err(|error| entry_error(&parent, error))?;
            let mut components = prefix.clone();
            components.push(child.file_name().as_bytes().to_vec());
            let local = child.path();
            let path = EntryPath::new(components.clone())
                .map_err(|error| entry_error(&local, io::Error::other(error)))?;
            let metadata =
                fs::symlink_metadata(&local).map_err(|error| entry_error(&local, error))?;
            if metadata.is_dir() {
                pending.push((local.clone(), components));
            }
            found.insert(path, (local, metadata));
        }
    }
    Ok(found)
}

pub(crate) fn file_digest(path: &Path, digest: &DigestValue) -> Result<DigestValue, PlatformError> {
    let content_error = |error| read_error("read", path, dirt_platform::Field::Content, error);
    let mut hash = digest.algorithm.hasher(digest.schema_version);
    let mut file = File::open(path).map_err(content_error)?;
    let mut buffer = [0; 16384];
    let mut remaining = u64::MAX / 8;
    loop {
        let size = file.read(&mut buffer).map_err(content_error)?;
        if size == 0 {
            return Ok(hash.finalize());
        }
        remaining = remaining.checked_sub(size as u64).ok_or_else(|| {
            content_error(io::Error::new(
                io::ErrorKind::InvalidData,
                "file exceeds SHA-256 message limit",
            ))
        })?;
        hash.update(&buffer[..size]);
    }
}

#[derive(Default)]
struct Links<'a> {
    by_group: BTreeMap<&'a HardlinkGroup, BTreeSet<Inode>>,
    by_inode: BTreeMap<Inode, (BTreeSet<&'a HardlinkGroup>, usize)>,
    entries: Vec<(&'a EntryPath, Option<&'a HardlinkGroup>, Inode)>,
}

impl<'a> Links<'a> {
    fn add(&mut self, path: &'a EntryPath, group: Option<&'a HardlinkGroup>, meta: &Metadata) {
        let inode = (meta.dev(), meta.ino());
        let (groups, singletons) = self.by_inode.entry(inode).or_default();
        if let Some(group) = group {
            groups.insert(group);
            self.by_group.entry(group).or_default().insert(inode);
        } else {
            *singletons += 1;
        }
        self.entries.push((path, group, inode));
    }

    fn report(self, report: &mut Report) {
        for (path, group, inode) in self.entries {
            let Some((groups, singletons)) = self.by_inode.get(&inode) else {
                continue;
            };
            let split =
                group.is_some_and(|g| self.by_group.get(g).is_some_and(|inodes| inodes.len() > 1));
            if split || groups.len() + singletons > 1 {
                report.difference(path, Field::Hardlinks);
            }
        }
    }
}

fn verify_kind(
    path: &Path,
    actual: &Metadata,
    expected: &dirt_core::manifest::Entry,
    report: &mut Report,
) -> Result<(), PlatformError> {
    match &expected.kind {
        EntryKind::Directory if actual.is_dir() => {}
        EntryKind::RegularFile { size, digest } if actual.is_file() => {
            if actual.len() != *size {
                report.difference(&expected.path, Field::Size);
            }
            if file_digest(path, &digest.0)? != digest.0 {
                report.difference(&expected.path, Field::Digest);
            }
        }
        EntryKind::Symlink { target } if actual.is_symlink() => {
            let observed = fs::read_link(path).map_err(|error| {
                read_error("read link", path, dirt_platform::Field::Content, error)
            })?;
            if observed.as_os_str().as_bytes() != target {
                report.difference(&expected.path, Field::Target);
            }
        }
        EntryKind::Fifo if actual.file_type().is_fifo() => {}
        EntryKind::Device { kind, major, minor }
            if match kind {
                DeviceKind::Block => actual.file_type().is_block_device(),
                DeviceKind::Character => actual.file_type().is_char_device(),
            } =>
        {
            if dirt_platform::materialize::device_number(actual.rdev()) != (*major, *minor) {
                report.difference(&expected.path, Field::DeviceNumber);
            }
        }
        _ => report.difference(&expected.path, Field::Kind),
    }
    if matches!(expected.kind, EntryKind::Fifo | EntryKind::Device { .. }) && actual.nlink() > 1 {
        report.difference(&expected.path, Field::Hardlinks);
    }
    Ok(())
}

/// Compares a quiescent tree with the manifest. Paths and link targets are raw bytes.
/// # Errors
/// Returns an error if any required field cannot be read.
pub fn verify(
    root: &Path,
    manifest: &Manifest,
    xattrs: &dyn Xattrs,
) -> Result<Report, PlatformError> {
    verify_fields(root, manifest, Some(xattrs))
}

/// Verifies selected manifest fields against a reconstructed tree.
///
/// # Errors
/// Returns a typed platform error if the tree cannot be read.
pub fn verify_fields(
    root: &Path,
    manifest: &Manifest,
    xattrs: Option<&dyn Xattrs>,
) -> Result<Report, PlatformError> {
    let mut actual = entries(root)?;
    let mut report = Report::default();
    let mut links = Links::default();
    for entry in manifest.entries() {
        let Some((path, meta)) = actual.remove(&entry.path) else {
            report.difference(&entry.path, Field::Missing);
            continue;
        };
        verify_kind(&path, &meta, entry, &mut report)?;
        if matches!(entry.kind, EntryKind::RegularFile { .. }) && meta.is_file() {
            links.add(&entry.path, entry.metadata.hardlink_group.as_ref(), &meta);
        }
        let metadata = &entry.metadata;
        if metadata
            .mode
            .is_some_and(|mode| mode != meta.mode() & 0o7777)
        {
            report.difference(&entry.path, Field::Mode);
        }
        let owner = Ownership {
            uid: meta.uid(),
            gid: meta.gid(),
        };
        if let Some(expected) = metadata.owner.filter(|expected| *expected != owner) {
            report.difference(
                &entry.path,
                Field::Ownership {
                    expected,
                    actual: owner,
                },
            );
        }
        if metadata.mtime.is_some_and(|t| {
            t.seconds != meta.mtime() || i64::from(t.nanoseconds) != meta.mtime_nsec()
        }) {
            report.difference(&entry.path, Field::Mtime);
        }
        if let Some(expected) = &metadata.xattrs {
            let observed = xattrs
                .map(|reader| reader.read(&path))
                .transpose()?
                .flatten();
            let supported = if let Some(read) = observed {
                let supported = !read
                    .limits
                    .iter()
                    .any(|limit| matches!(limit, Limit::XattrsUnsupported { .. }));
                report.limits.extend(read.limits);
                if supported {
                    compare_xattrs(&entry.path, expected, &read.attributes, &mut report);
                }
                supported
            } else {
                false
            };
            if !supported {
                report.unverified.push(Difference {
                    path: entry.path.clone(),
                    field: Field::Xattrs,
                });
            }
        }
    }
    links.report(&mut report);
    for path in actual.into_keys() {
        report.difference(&path, Field::Extra);
    }
    Ok(report)
}

fn compare_xattrs(
    path: &EntryPath,
    expected: &Attributes,
    actual: &Attributes,
    report: &mut Report,
) {
    for (name, value) in expected {
        if actual.get(name) != Some(value) {
            report.difference(path, Field::Xattr { name: name.clone() });
        }
    }
    for name in actual.keys().filter(|name| !expected.contains_key(*name)) {
        report.difference(path, Field::Xattr { name: name.clone() });
    }
}
