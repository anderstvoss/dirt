//! Materialize a validated manifest from a backend's verified file payloads.

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs, io,
    os::unix::{
        ffi::OsStrExt as _,
        fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _, symlink},
        io::AsRawFd as _,
    },
    path::{Path, PathBuf},
};

use rustix::{
    fs::{CWD, FileType, Mode, OFlags, makedev, mknodat, open},
    io::Errno,
};

use dirt_core::{
    digest::ContentDigest,
    manifest::{DeviceKind, EntryKind, EntryMetadata, EntryPath, Manifest, Ownership},
};

use crate::{Field, PlatformError, filesystem_error};

/// Decodes the Linux device number returned by stat.
#[must_use]
pub fn device_number(raw: u64) -> (u32, u32) {
    (rustix::fs::major(raw), rustix::fs::minor(raw))
}

/// Maps a validated manifest path to its native byte representation.
#[must_use]
pub fn path_in(root: &Path, path: &EntryPath) -> PathBuf {
    let mut local = root.to_path_buf();
    local.extend(path.components().iter().map(|part| OsStr::from_bytes(part)));
    local
}

/// Directory identity pinned without following the final path component.
pub struct PinnedDirectory(fs::File);

impl PinnedDirectory {
    /// # Errors
    /// Fails when the path cannot be opened as a directory.
    pub fn open(path: &Path) -> io::Result<Self> {
        open(
            path,
            OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map(|fd| Self(fs::File::from(fd)))
        .map_err(Into::into)
    }

    /// # Errors
    /// Fails if descriptor metadata cannot be read.
    pub fn stat(&self) -> io::Result<fs::Metadata> {
        self.0.metadata()
    }

    /// # Errors
    /// Fails if the directory entries cannot be read.
    pub fn is_empty(&self) -> io::Result<bool> {
        let path = format!("/proc/self/fd/{}", self.0.as_raw_fd());
        Ok(fs::read_dir(path)?.next().transpose()?.is_none())
    }

    /// # Errors
    /// Fails if a required attribute cannot be read.
    pub fn xattrs(&self, path: &Path) -> Result<crate::XattrRead, PlatformError> {
        crate::linux::read_pinned_xattrs(&self.0, path)
    }

    /// # Errors
    /// Fails if descriptor metadata cannot be read.
    pub fn matches(&self, path: &Path) -> io::Result<bool> {
        let expected = self.stat()?;
        let actual = fs::symlink_metadata(path)?;
        Ok(actual.is_dir() && expected.dev() == actual.dev() && expected.ino() == actual.ino())
    }
}

/// A metadata application rejected by the filesystem.
pub struct Application {
    pub path: EntryPath,
    pub field: Field,
    pub operation: &'static str,
    pub reason: io::ErrorKind,
}

/// Entries and fields that could not be applied during materialization.
#[derive(Default)]
pub struct Outcome {
    pub metadata_failures: Vec<Application>,
    /// Device paths for which Linux returned EPERM from mknodat.
    pub denied_devices: BTreeSet<EntryPath>,
}

/// Builds a tree under a new directory in the caller's private staging area.
/// The source resolves nonempty files to verified payloads by digest.
///
/// # Errors
///
/// Creation or payload copy failures abort. Permission and platform limitations
/// applying manifest metadata are returned individually for tree verification.
pub fn from_manifest(
    manifest: &Manifest,
    source: impl Fn(&ContentDigest) -> Option<PathBuf>,
    destination: &Path,
) -> Result<Outcome, PlatformError> {
    build_with_payloads(manifest, destination, false, |digest, path| {
        copy_from(&source, digest, path)
    })
}

/// Builds and flushes a privately staged tree before its caller installs it.
///
/// # Errors
/// Returns materialization or file and directory sync failures.
pub fn durable_from_manifest(
    manifest: &Manifest,
    source: impl Fn(&ContentDigest) -> Option<PathBuf>,
    destination: &Path,
) -> Result<Outcome, PlatformError> {
    build_with_payloads(manifest, destination, true, |digest, path| {
        copy_from(&source, digest, path)
    })
}

fn copy_from(
    source: &impl Fn(&ContentDigest) -> Option<PathBuf>,
    digest: &ContentDigest,
    destination: &Path,
) -> Result<(), PlatformError> {
    let payload = source(digest).ok_or_else(|| {
        filesystem_error(
            "resolve payload",
            destination,
            Field::Content,
            io::Error::from(io::ErrorKind::NotFound),
        )
    })?;
    crate::copy_payload(&payload, destination)
}

/// Builds a tree using a caller-supplied writer for each nonempty file inode.
/// The destination is new and inside caller-owned private staging. Hardlink
/// aliases are created by the platform and do not call the writer.
///
/// # Errors
/// Returns creation, payload writer and durability failures.
pub fn build_with_payloads(
    manifest: &Manifest,
    destination: &Path,
    durable: bool,
    write_payload: impl FnMut(&ContentDigest, &Path) -> Result<(), PlatformError>,
) -> Result<Outcome, PlatformError> {
    build_with_root(manifest, destination, durable, None, write_payload)
}

/// Builds a private tree, optionally selecting preserved destination root metadata.
///
/// # Errors
/// Returns creation, payload writer and durability failures.
pub fn build_with_root(
    manifest: &Manifest,
    destination: &Path,
    durable: bool,
    preserved: Option<&EntryMetadata>,
    mut write_payload: impl FnMut(&ContentDigest, &Path) -> Result<(), PlatformError>,
) -> Result<Outcome, PlatformError> {
    build_entries(
        manifest,
        destination,
        durable,
        preserved,
        |_, digest, _, path| write_payload(digest, path),
    )
}

/// Builds a private tree with a writer that can inspect each payload's entry.
///
/// # Errors
/// Returns creation, payload writer and durability failures.
pub fn build_entries(
    manifest: &Manifest,
    destination: &Path,
    durable: bool,
    preserved: Option<&EntryMetadata>,
    mut write_payload: impl FnMut(
        &dirt_core::manifest::Entry,
        &ContentDigest,
        u64,
        &Path,
    ) -> Result<(), PlatformError>,
) -> Result<Outcome, PlatformError> {
    let mkdir = |path: &Path| {
        fs::DirBuilder::new()
            .mode(0o700)
            .create(path)
            .map_err(|error| filesystem_error("create directory", path, Field::Entry, error))
    };
    mkdir(destination)?;
    let mut links = BTreeMap::new();
    let mut outcome = Outcome::default();
    for entry in manifest.entries() {
        let local = path_in(destination, &entry.path);
        let error = |failure| filesystem_error("materialize", &local, Field::Entry, failure);
        match &entry.kind {
            EntryKind::Directory => mkdir(&local)?,
            EntryKind::Symlink { target } => {
                symlink(OsStr::from_bytes(target), &local).map_err(error)?;
            }
            EntryKind::RegularFile { size, digest } => {
                let link = entry
                    .metadata
                    .hardlink_group
                    .as_ref()
                    .map(|key| links.entry(&key.0));
                if let Some(std::collections::btree_map::Entry::Occupied(mut group)) = link {
                    let (first, metadata): &mut (PathBuf, EntryMetadata) = group.get_mut();
                    fs::hard_link(first, &local).map_err(error)?;
                    merge_fields(metadata, &entry.metadata);
                    continue;
                }
                if *size == 0 {
                    fs::OpenOptions::new()
                        .create_new(true)
                        .write(true)
                        .mode(0o600)
                        .open(&local)
                        .map_err(error)?;
                } else {
                    write_payload(entry, digest, *size, &local)?;
                }
                if let Some(std::collections::btree_map::Entry::Vacant(group)) = link {
                    group.insert((local, entry.metadata.clone()));
                }
            }
            EntryKind::Fifo => {
                mknodat(CWD, &local, FileType::Fifo, Mode::RUSR | Mode::WUSR, 0)
                    .map_err(|failure| error(failure.into()))?;
            }
            EntryKind::Device { kind, major, minor } => {
                if !create_device(&local, *kind, *major, *minor)? {
                    outcome.denied_devices.insert(entry.path.clone());
                }
            }
            EntryKind::Unsupported(_) => return Err(PlatformError::SpecialFile { path: local }),
        }
    }

    // Defer directory metadata until after their descendants. Hardlink aliases
    // share one inode and must receive the union of their specified fields.
    let mut group_failures = BTreeMap::new();
    for entry in manifest.entries().iter().rev() {
        if outcome.denied_devices.contains(&entry.path) {
            continue;
        }
        let local = path_in(destination, &entry.path);
        let failures = if let Some(key) = &entry.metadata.hardlink_group {
            if let Some((first, fields)) = links.remove(&key.0) {
                group_failures.insert(&key.0, apply(&first, &fields, false, durable)?);
            }
            group_failures.get(&key.0).cloned().unwrap_or_default()
        } else {
            apply(
                &local,
                &entry.metadata,
                matches!(entry.kind, EntryKind::Symlink { .. }),
                durable
                    && matches!(
                        entry.kind,
                        EntryKind::Directory | EntryKind::RegularFile { .. }
                    ),
            )?
        };
        outcome
            .metadata_failures
            .extend(
                failures
                    .into_iter()
                    .map(|(field, operation, reason)| Application {
                        path: entry.path.clone(),
                        field,
                        operation,
                        reason,
                    }),
            );
    }
    if durable {
        sync_root(destination, manifest, &outcome.denied_devices)?;
    }
    let root_metadata = preserved.or_else(|| manifest.root().map(|root| &root.metadata));
    if let Some(metadata) = root_metadata {
        apply_root(destination, metadata, durable, &mut outcome)?;
    }
    Ok(outcome)
}

fn apply_root(
    path: &Path,
    metadata: &EntryMetadata,
    durable: bool,
    outcome: &mut Outcome,
) -> Result<(), PlatformError> {
    outcome
        .metadata_failures
        .extend(apply(path, metadata, false, durable)?.into_iter().map(
            |(field, operation, reason)| Application {
                path: EntryPath::root(),
                field,
                operation,
                reason,
            },
        ));
    Ok(())
}

fn sync_root(
    root: &Path,
    manifest: &Manifest,
    denied_devices: &BTreeSet<EntryPath>,
) -> Result<(), PlatformError> {
    let has_special_inode = manifest.entries().iter().any(|entry| match entry.kind {
        EntryKind::Fifo => true,
        EntryKind::Device { .. } => !denied_devices.contains(&entry.path),
        _ => false,
    });
    let error = |failure| filesystem_error("sync materialized tree", root, Field::Entry, failure);
    if has_special_inode {
        // fsync requires an I/O descriptor. Flush the staging filesystem
        // through its directory so no FIFO or device has to be opened.
        let directory = fs::File::open(root).map_err(error)?;
        rustix::fs::syncfs(directory).map_err(|failure| error(failure.into()))
    } else {
        crate::durable::sync_dir(root).map_err(error)
    }
}

fn create_device(
    path: &Path,
    kind: DeviceKind,
    major: u32,
    minor: u32,
) -> Result<bool, PlatformError> {
    let file_type = match kind {
        DeviceKind::Character => FileType::CharacterDevice,
        DeviceKind::Block => FileType::BlockDevice,
    };
    match mknodat(
        CWD,
        path,
        file_type,
        Mode::RUSR | Mode::WUSR,
        makedev(major, minor),
    ) {
        Ok(()) => Ok(true),
        Err(Errno::PERM) => Ok(false),
        Err(error) => Err(filesystem_error("create device", path, Field::Entry, error)),
    }
}

fn merge_fields(fields: &mut EntryMetadata, entry: &EntryMetadata) {
    fields.mode = fields.mode.or(entry.mode);
    fields.owner = fields.owner.or(entry.owner);
    fields.mtime = fields.mtime.or(entry.mtime);
    if fields.xattrs.is_none() {
        fields.xattrs.clone_from(&entry.xattrs);
    }
}

type Failure = (Field, &'static str, io::ErrorKind);

fn apply(
    path: &Path,
    metadata: &EntryMetadata,
    is_symlink: bool,
    durable: bool,
) -> Result<Vec<Failure>, PlatformError> {
    // Open before applying ownership and mode, which can revoke access.
    let file = if durable {
        Some(
            fs::File::open(path)
                .map_err(|error| filesystem_error("open for sync", path, Field::Entry, error))?,
        )
    } else {
        None
    };
    let mut failures = Vec::new();
    let mut record = |result: Result<(), PlatformError>| match result {
        Ok(()) => Ok(()),
        Err(PlatformError::Filesystem {
            field,
            operation,
            source,
            ..
        }) if matches!(
            source.kind(),
            io::ErrorKind::PermissionDenied | io::ErrorKind::Unsupported
        ) =>
        {
            failures.push((field, operation, source.kind()));
            Ok(())
        }
        Err(error) => Err(error),
    };
    let actual = fs::symlink_metadata(path)
        .map_err(|error| filesystem_error("read ownership", path, Field::Ownership, error))?;
    if let Some(owner) = metadata.owner.filter(|owner| {
        *owner
            != (Ownership {
                uid: actual.uid(),
                gid: actual.gid(),
            })
    }) {
        record(crate::set_owner(path, owner))?;
    }
    if let Some(xattrs) = &metadata.xattrs {
        for failure in crate::apply_xattrs(path, xattrs)? {
            record(Err(failure))?;
        }
    }
    // User xattrs require write permission, so apply the final mode afterward.
    if let Some(mode) = metadata.mode.filter(|_| !is_symlink) {
        record(crate::set_mode(path, mode))?;
    }
    if let Some(mtime) = metadata.mtime {
        record(crate::set_mtime(path, mtime))?;
    }
    if let Some(file) = file {
        crate::durable::sync(&file).map_err(|error| {
            filesystem_error("sync materialized entry", path, Field::Entry, error)
        })?;
    }
    Ok(failures)
}
