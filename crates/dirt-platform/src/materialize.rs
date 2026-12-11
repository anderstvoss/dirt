//! Materialize a validated manifest from a backend's verified file payloads.

use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs, io,
    os::unix::{
        ffi::OsStrExt as _,
        fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _, symlink},
    },
    path::{Path, PathBuf},
};

use dirt_core::{
    digest::ContentDigest,
    manifest::{EntryKind, EntryMetadata, EntryPath, Manifest, Ownership},
};

use crate::{Field, PlatformError, filesystem_error};

/// Maps a validated manifest path to its native byte representation.
#[must_use]
pub fn path_in(root: &Path, path: &EntryPath) -> PathBuf {
    let mut local = root.to_path_buf();
    local.extend(path.components().iter().map(|part| OsStr::from_bytes(part)));
    local
}

/// A metadata application rejected by the filesystem.
pub struct Application {
    pub path: EntryPath,
    pub field: Field,
    pub operation: &'static str,
    pub reason: io::ErrorKind,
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
) -> Result<Vec<Application>, PlatformError> {
    let mkdir = |path: &Path| {
        fs::DirBuilder::new()
            .mode(0o700)
            .create(path)
            .map_err(|error| filesystem_error("create directory", path, Field::Entry, error))
    };
    mkdir(destination)?;
    let mut links = BTreeMap::new();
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
                    let payload =
                        source(digest).ok_or_else(|| error(io::ErrorKind::NotFound.into()))?;
                    crate::copy_payload(&payload, &local)?;
                }
                if let Some(std::collections::btree_map::Entry::Vacant(group)) = link {
                    group.insert((local, entry.metadata.clone()));
                }
            }
            EntryKind::Unsupported(_) => return Err(PlatformError::SpecialFile { path: local }),
        }
    }

    // Defer directory metadata until after their descendants. Hardlink aliases
    // share one inode and must receive the union of their specified fields.
    let mut group_failures = BTreeMap::new();
    let mut applications = Vec::new();
    for entry in manifest.entries().iter().rev() {
        let local = path_in(destination, &entry.path);
        let failures = if let Some(key) = &entry.metadata.hardlink_group {
            if let Some((first, fields)) = links.remove(&key.0) {
                group_failures.insert(&key.0, apply(&first, &fields, false)?);
            }
            group_failures.get(&key.0).cloned().unwrap_or_default()
        } else {
            apply(
                &local,
                &entry.metadata,
                matches!(entry.kind, EntryKind::Symlink { .. }),
            )?
        };
        applications.extend(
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
    Ok(applications)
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
) -> Result<Vec<Failure>, PlatformError> {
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
    let mode = metadata.mode.filter(|_| !is_symlink);
    if let Some(mode) = mode {
        record(crate::set_mode(path, mode))?;
    }
    let actual = fs::symlink_metadata(path)
        .map_err(|error| filesystem_error("read ownership", path, Field::Ownership, error))?;
    if let Some(owner) = metadata.owner.filter(|owner| {
        *owner
            != (Ownership {
                uid: actual.uid(),
                gid: actual.gid(),
            })
    }) {
        let result = crate::set_owner(path, owner);
        let changed = result.is_ok();
        record(result)?;
        if let Some(mode) = mode.filter(|_| changed) {
            // chown can clear set-ID bits.
            record(crate::set_mode(path, mode))?;
        }
    }
    if let Some(xattrs) = &metadata.xattrs {
        for failure in crate::apply_xattrs(path, xattrs)? {
            record(Err(failure))?;
        }
    }
    if let Some(mtime) = metadata.mtime {
        record(crate::set_mtime(path, mtime))?;
    }
    Ok(failures)
}
