//! Directory verification for the Linux capture profile.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, Metadata},
    io,
    os::unix::{
        ffi::OsStrExt,
        fs::{FileTypeExt, MetadataExt},
    },
    path::{Path, PathBuf},
};

use dirt_core::{
    attribute::Class,
    manifest::{
        DeviceKind, EntryKind, EntryMetadata, EntryPath, HardlinkGroup, Manifest, Ownership,
        Timestamp,
    },
    provenance::Provenance,
};

use dirt_platform::{Attributes, Limit, PlatformError, XattrRead};

use crate::fidelity::{self, CoverageIssue, Fidelity, IntegrityIssue};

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

#[derive(Clone, Debug, Eq, PartialEq)]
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
    RootMetadata,
    /// The target reported a different logical data map from the capture.
    SparseAllocation,
    /// The target cannot report logical data and hole ranges.
    SparseAllocationUnverified,
    ExtendedUnverified {
        key: String,
    },
    ExtendedUnsupported {
        key: String,
    },
    PreservedRoot(RootDifference),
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
    XattrsUnsupported,
    XattrVisibility {
        name: Vec<u8>,
    },
    Xattr {
        name: Vec<u8>,
    },
    XattrApplication {
        name: Vec<u8>,
        operation: &'static str,
        reason: io::ErrorKind,
    },
}

/// Captured root values that differ from an explicitly preserved destination.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RootDifference {
    Mode {
        captured: u32,
        preserved: u32,
    },
    Ownership {
        captured: Ownership,
        preserved: Ownership,
    },
    Mtime {
        captured: Timestamp,
        preserved: Timestamp,
    },
    Xattr {
        name: Vec<u8>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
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

/// A target-tree issue or a reason the tree checks did not run.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TreeIssue {
    Entry(Difference),
    NotChecked,
    Operation {
        path: Option<EntryPath>,
        reason: String,
    },
}

/// Tracks verification of repository objects, file bytes, filesystem state and
/// declared acquisition coverage independently. The legacy verdict methods
/// compare the target tree with the checks required by the Linux manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FidelityReport {
    pub differences: Vec<Difference>,
    pub unverified: Vec<Difference>,
    pub limits: BTreeSet<Limit>,
    pub repository_integrity: Fidelity<IntegrityIssue>,
    pub acquisition_coverage: Fidelity<CoverageIssue>,
    pub tree_checked: bool,
    #[doc(hidden)]
    pub tree_failure: Option<(TreeIssue, bool)>,
}

impl Default for FidelityReport {
    fn default() -> Self {
        Self {
            differences: Vec::new(),
            unverified: Vec::new(),
            limits: BTreeSet::new(),
            repository_integrity: Fidelity::Unverified(vec![IntegrityIssue::NotChecked]),
            acquisition_coverage: Fidelity::Unverified(vec![CoverageIssue::NotChecked]),
            tree_checked: false,
            tree_failure: None,
        }
    }
}

pub type Report = FidelityReport;

impl FidelityReport {
    /// Records a verified native record, parts and payload set and its coverage.
    pub fn record_verified_capture(&mut self, provenance: Option<&Provenance>) {
        self.repository_integrity = Fidelity::Exact;
        self.acquisition_coverage = fidelity::coverage(provenance);
    }

    /// Gives the report for a restore stopped before target verification.
    #[must_use]
    pub fn repository_error(integrity_failure: bool, reason: String) -> Self {
        let issue = if integrity_failure {
            IntegrityIssue::Failed(reason)
        } else {
            IntegrityIssue::Interrupted(reason)
        };
        Self {
            repository_integrity: Fidelity::Unverified(vec![issue]),
            ..Self::default()
        }
    }

    /// Verifies the represented byte streams against the manifest's content
    /// identities. Metadata-only entries are accounted for by filesystem fidelity.
    #[must_use]
    pub fn byte_fidelity(&self) -> Fidelity<TreeIssue> {
        if let Some((issue, _)) = &self.tree_failure {
            return Fidelity::Unverified(vec![issue.clone()]);
        }
        self.tree_fidelity(|field| {
            matches!(
                field,
                Field::Size
                    | Field::Digest
                    | Field::Target
                    | Field::Missing
                    | Field::Extra
                    | Field::Kind
            )
        })
    }

    /// Verifies the target's captured metadata, links and special objects.
    #[must_use]
    pub fn filesystem_fidelity(&self) -> Fidelity<TreeIssue> {
        if let Some((issue, incompatible)) = &self.tree_failure {
            return if *incompatible {
                Fidelity::Incompatible(vec![issue.clone()])
            } else {
                Fidelity::Unverified(vec![issue.clone()])
            };
        }
        self.tree_fidelity(|field| !matches!(field, Field::Size | Field::Digest | Field::Target))
    }

    fn tree_fidelity(&self, applies: impl Fn(&Field) -> bool) -> Fidelity<TreeIssue> {
        if !self.tree_checked {
            return Fidelity::Unverified(vec![TreeIssue::NotChecked]);
        }
        let mut issues = Vec::new();
        let mut incompatible = false;
        let mut unverified = false;
        for difference in self.differences.iter().filter(|diff| applies(&diff.field)) {
            incompatible |= matches!(
                difference.field,
                Field::XattrApplication {
                    reason: io::ErrorKind::Unsupported,
                    ..
                } | Field::MetadataApplication {
                    reason: io::ErrorKind::Unsupported,
                    ..
                }
            );
            issues.push(TreeIssue::Entry(difference.clone()));
        }
        for difference in self.unverified.iter().filter(|diff| applies(&diff.field)) {
            if difference.field == Field::XattrsUnsupported {
                incompatible = true;
            } else {
                unverified = true;
            }
            issues.push(TreeIssue::Entry(difference.clone()));
        }
        if incompatible {
            Fidelity::Incompatible(issues)
        } else if unverified {
            Fidelity::Unverified(issues)
        } else if issues.is_empty() {
            Fidelity::Exact
        } else {
            Fidelity::Degraded(issues)
        }
    }

    #[must_use]
    pub fn is_match(&self) -> bool {
        self.tree_checked && self.differences.is_empty() && self.unverified.is_empty()
    }

    #[must_use]
    pub fn verification(&self) -> Verification {
        if matches!(&self.repository_integrity, Fidelity::Unverified(issues) if issues.iter().any(|issue| matches!(issue, IntegrityIssue::Failed(_))))
        {
            Verification::Mismatch
        } else if self.is_match() {
            Verification::FullStateMatch
        } else if self
            .unverified
            .iter()
            .any(|difference| !reportable_unverified(&difference.field))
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

    /// Accepts a complete match or the reportable differences allowed by the
    /// coordinator, including denied devices and sparse allocation differences.
    #[must_use]
    pub fn matches_except_denied_devices(&self) -> bool {
        self.tree_checked
            && self.tree_failure.is_none()
            && self
                .unverified
                .iter()
                .all(|difference| reportable_unverified(&difference.field))
            && self.differences.iter().all(|diff| {
                matches!(
                    diff.field,
                    Field::DeviceNotRestored
                        | Field::ExtendedUnsupported { .. }
                        | Field::PreservedRoot(_)
                        | Field::SparseAllocation
                ) || (diff.path.is_root() && matches!(diff.field, Field::Ownership { .. }))
            })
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
        self.tree_checked
            && self.tree_failure.is_none()
            && self
                .unverified
                .iter()
                .all(|difference| reportable_unverified(&difference.field))
            && self.differences.iter().all(|diff| match &diff.field {
                Field::Ownership { .. }
                | Field::DeviceNotRestored
                | Field::ExtendedUnsupported { .. }
                | Field::PreservedRoot(_)
                | Field::SparseAllocation => true,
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

fn reportable_unverified(field: &Field) -> bool {
    matches!(
        field,
        Field::RootMetadata | Field::ExtendedUnverified { .. } | Field::SparseAllocationUnverified
    )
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
            } else if let Some(ranges) =
                dirt_core::attribute::linux_data(&expected.metadata.extended, *size)
            {
                match dirt_platform::sparse::data_ranges_at(path, *size)? {
                    Some(observed) if observed == ranges => {}
                    Some(_) => report.difference(&expected.path, Field::SparseAllocation),
                    None => report.unverified.push(Difference {
                        path: expected.path.clone(),
                        field: Field::SparseAllocationUnverified,
                    }),
                }
            }
            if crate::level2::file_digest(path, &digest.0)? != digest.0 {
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
    verify_fields_with_root(root, manifest, xattrs, None)
}

pub(crate) fn verify_fields_with_root(
    root: &Path,
    manifest: &Manifest,
    xattrs: Option<&dyn Xattrs>,
    preserved: Option<&EntryMetadata>,
) -> Result<Report, PlatformError> {
    let mut actual = entries(root)?;
    let mut report = Report {
        tree_checked: true,
        ..Report::default()
    };
    report_extensions(manifest, &mut report);
    let root_path = EntryPath::root();
    if let Some(expected) = preserved.or_else(|| manifest.root().map(|entry| &entry.metadata)) {
        let pinned = dirt_platform::materialize::PinnedDirectory::open(root)
            .map_err(|error| read_error("pin root", root, dirt_platform::Field::Entry, error))?;
        let actual = pinned
            .stat()
            .map_err(|error| read_error("stat root", root, dirt_platform::Field::Entry, error))?;
        let read = || xattrs.map(|_| pinned.xattrs(root)).transpose();
        verify_metadata(&root_path, expected, &actual, read, &mut report)?;
        if let Some(preserved) = preserved {
            if let Some(entry) = manifest.root() {
                report_preserved_root(&entry.metadata, preserved, &mut report);
            } else {
                report.unverified.push(Difference {
                    path: root_path,
                    field: Field::RootMetadata,
                });
            }
        }
        if !pinned.matches(root).map_err(|error| {
            read_error("validate root", root, dirt_platform::Field::Entry, error)
        })? {
            return Err(PlatformError::ChangedEntry {
                path: root.to_owned(),
            });
        }
    } else {
        report.unverified.push(Difference {
            path: root_path,
            field: Field::RootMetadata,
        });
    }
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
        let read = || {
            xattrs
                .map(|reader| reader.read(&path))
                .transpose()
                .map(Option::flatten)
        };
        verify_metadata(&entry.path, &entry.metadata, &meta, read, &mut report)?;
    }
    links.report(&mut report);
    for path in actual.into_keys() {
        report.difference(&path, Field::Extra);
    }
    Ok(report)
}

fn verify_metadata(
    entry_path: &EntryPath,
    metadata: &EntryMetadata,
    meta: &Metadata,
    read_xattrs: impl FnOnce() -> Result<Option<XattrRead>, PlatformError>,
    report: &mut Report,
) -> Result<(), PlatformError> {
    if metadata
        .mode
        .is_some_and(|mode| mode != meta.mode() & 0o7777)
    {
        report.difference(entry_path, Field::Mode);
    }
    let owner = Ownership {
        uid: meta.uid(),
        gid: meta.gid(),
    };
    if let Some(expected) = metadata.owner.filter(|expected| *expected != owner) {
        report.difference(
            entry_path,
            Field::Ownership {
                expected,
                actual: owner,
            },
        );
    }
    if metadata
        .mtime
        .is_some_and(|t| t.seconds != meta.mtime() || i64::from(t.nanoseconds) != meta.mtime_nsec())
    {
        report.difference(entry_path, Field::Mtime);
    }
    if let Some(expected) = &metadata.xattrs {
        let observed = read_xattrs()?;
        let unavailable = if let Some(read) = observed {
            let unsupported = read
                .limits
                .iter()
                .any(|limit| matches!(limit, Limit::XattrsUnsupported { .. }));
            let trusted_hidden = read.limits.contains(&Limit::TrustedXattrsMayBeHidden);
            report.limits.extend(read.limits);
            if unsupported {
                Some(Field::XattrsUnsupported)
            } else {
                compare_xattrs(
                    entry_path,
                    expected,
                    &read.attributes,
                    trusted_hidden,
                    report,
                );
                None
            }
        } else {
            Some(Field::Xattrs)
        };
        if let Some(field) = unavailable {
            report.unverified.push(Difference {
                path: entry_path.clone(),
                field,
            });
        }
    }
    Ok(())
}

fn report_preserved_root(captured: &EntryMetadata, preserved: &EntryMetadata, report: &mut Report) {
    let root = EntryPath::root();
    let mut difference = |field| report.difference(&root, Field::PreservedRoot(field));
    if let (Some(captured), Some(preserved)) = (captured.mode, preserved.mode)
        && captured != preserved
    {
        difference(RootDifference::Mode {
            captured,
            preserved,
        });
    }
    if let (Some(captured), Some(preserved)) = (captured.owner, preserved.owner)
        && captured != preserved
    {
        difference(RootDifference::Ownership {
            captured,
            preserved,
        });
    }
    if let (Some(captured), Some(preserved)) = (captured.mtime, preserved.mtime)
        && captured != preserved
    {
        difference(RootDifference::Mtime {
            captured,
            preserved,
        });
    }
    if let Some(captured) = &captured.xattrs {
        if let Some(preserved) = &preserved.xattrs {
            let names: BTreeSet<_> = captured.keys().chain(preserved.keys()).collect();
            for name in names {
                if captured.get(name) != preserved.get(name) {
                    difference(RootDifference::Xattr { name: name.clone() });
                }
            }
        } else {
            report.unverified.push(Difference {
                path: root,
                field: Field::Xattrs,
            });
        }
    }
}

fn report_extensions(manifest: &Manifest, report: &mut Report) {
    for entry in manifest.all_entries() {
        for (key, attribute) in &entry.metadata.extended {
            if attribute.class == Class::Ancillary
                && key.as_str() != dirt_core::attribute::LINUX_DATA
            {
                if key
                    .registration()
                    .is_some_and(|row| row.validator.is_some())
                {
                    report.difference(
                        &entry.path,
                        Field::ExtendedUnsupported {
                            key: key.as_str().to_owned(),
                        },
                    );
                } else {
                    report.unverified.push(Difference {
                        path: entry.path.clone(),
                        field: Field::ExtendedUnverified {
                            key: key.as_str().to_owned(),
                        },
                    });
                }
            }
        }
    }
}

fn compare_xattrs(
    path: &EntryPath,
    expected: &Attributes,
    actual: &Attributes,
    trusted_hidden: bool,
    report: &mut Report,
) {
    for (name, value) in expected {
        if trusted_hidden && name.starts_with(b"trusted.") && !actual.contains_key(name) {
            report.unverified.push(Difference {
                path: path.clone(),
                field: Field::XattrVisibility { name: name.clone() },
            });
        }
        if actual.get(name) != Some(value) {
            report.difference(path, Field::Xattr { name: name.clone() });
        }
    }
    for name in actual.keys().filter(|name| !expected.contains_key(*name)) {
        report.difference(path, Field::Xattr { name: name.clone() });
    }
}
