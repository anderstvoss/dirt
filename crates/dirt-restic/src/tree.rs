//! Directory verification for the Linux capture profile.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, Metadata},
    io::{self, Read},
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
};

use dirt_core::{
    digest::DigestValue,
    manifest::{EntryKind, EntryPath, HardlinkGroup, Manifest, Ownership},
};

/// Reads opaque xattrs without following the final path component.
pub trait Xattrs {
    /// Returns all attributes, or `None` when this reader cannot verify them.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when a supported read fails.
    fn read(&self, path: &Path) -> io::Result<Option<Attributes>>;
}

pub type Attributes = BTreeMap<Vec<u8>, Vec<u8>>;

/// Placeholder for the Linux platform crate. Required attributes block a full match.
pub struct UnsupportedXattrs;

impl Xattrs for UnsupportedXattrs {
    fn read(&self, _: &Path) -> io::Result<Option<Attributes>> {
        Ok(None)
    }
}

#[derive(Debug, Eq, PartialEq)]
pub enum Field {
    Missing,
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
    Hardlinks,
    Xattrs,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Difference {
    pub path: EntryPath,
    pub field: Field,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub differences: Vec<Difference>,
    pub unverified: Vec<Difference>,
}

impl Report {
    #[must_use]
    pub fn is_match(&self) -> bool {
        self.differences.is_empty() && self.unverified.is_empty()
    }

    pub(crate) fn can_install(&self) -> bool {
        self.unverified.is_empty()
            && self
                .differences
                .iter()
                .all(|diff| matches!(diff.field, Field::Ownership { .. }))
    }

    pub(crate) fn difference(&mut self, path: &EntryPath, field: Field) {
        self.differences.push(Difference {
            path: path.clone(),
            field,
        });
    }
}

type Entries = BTreeMap<EntryPath, (PathBuf, Metadata)>;
type Inode = (u64, u64);

fn entries(root: &Path) -> io::Result<Entries> {
    if !fs::symlink_metadata(root)?.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "tree root must be a directory",
        ));
    }
    let mut found = BTreeMap::new();
    let mut pending = vec![(root.to_path_buf(), Vec::new())];
    while let Some((parent, prefix)) = pending.pop() {
        for child in fs::read_dir(parent)? {
            let child = child?;
            let mut components = prefix.clone();
            components.push(child.file_name().as_bytes().to_vec());
            let path = EntryPath::new(components.clone()).map_err(io::Error::other)?;
            let metadata = fs::symlink_metadata(child.path())?;
            if metadata.is_dir() {
                pending.push((child.path(), components));
            }
            found.insert(path, (child.path(), metadata));
        }
    }
    Ok(found)
}

fn file_digest(path: &Path, digest: &DigestValue) -> io::Result<DigestValue> {
    let mut hash = digest.algorithm.hasher(digest.schema_version);
    let mut file = File::open(path)?;
    let mut buffer = [0; 16384];
    let mut remaining = u64::MAX / 8;
    loop {
        let size = file.read(&mut buffer)?;
        if size == 0 {
            return Ok(hash.finalize());
        }
        remaining = remaining.checked_sub(size as u64).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "file exceeds SHA-256 message limit",
            )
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
) -> io::Result<()> {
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
            if fs::read_link(path)?.as_os_str().as_bytes() != target {
                report.difference(&expected.path, Field::Target);
            }
        }
        _ => report.difference(&expected.path, Field::Kind),
    }
    Ok(())
}

/// Compares a quiescent tree with the manifest. Paths and link targets are raw bytes.
///
/// # Errors
///
/// Returns an I/O error if any required directory or file cannot be read.
pub fn verify(root: &Path, manifest: &Manifest, xattrs: &dyn Xattrs) -> io::Result<Report> {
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
            match xattrs.read(&path)? {
                Some(value) if value == *expected => {}
                Some(_) => report.difference(&entry.path, Field::Xattrs),
                None => report.unverified.push(Difference {
                    path: entry.path.clone(),
                    field: Field::Xattrs,
                }),
            }
        }
    }
    links.report(&mut report);
    for path in actual.into_keys() {
        report.difference(&path, Field::Extra);
    }
    Ok(report)
}
