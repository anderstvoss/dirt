//! Linux durability and advisory locking operations.
//!
//! Lock descriptors must stay open for the whole critical section. The kernel
//! releases their locks on close or process death.

use std::{
    fs::{self, DirBuilder, File, OpenOptions},
    io,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::Path,
};

use rustix::fs::{CWD, FlockOperation, OFlags, RenameFlags};

/// Flush file contents and required metadata.
///
/// # Errors
/// Returns a filesystem flush error.
pub fn sync_data(file: &File) -> io::Result<()> {
    rustix::fs::fdatasync(file).map_err(Into::into)
}

/// Flush file data and metadata, or directory entries.
///
/// # Errors
/// Returns a filesystem flush error.
pub fn sync(file: &File) -> io::Result<()> {
    rustix::fs::fsync(file).map_err(Into::into)
}

/// Flush a directory's entries.
///
/// # Errors
/// Returns an open or flush error.
pub fn sync_dir(path: &Path) -> io::Result<()> {
    let dir = rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )?;
    rustix::fs::fsync(&dir).map_err(Into::into)
}

/// Open an exclusive advisory lock. Keep the named lock file in place.
///
/// # Errors
/// Returns an open or locking error. A busy nonblocking lock returns `WouldBlock`.
pub fn lock(path: &Path, blocking: bool) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(OFlags::NOFOLLOW.bits().cast_signed())
        .open(path)?;
    lock_file(file, blocking)
}

/// Locks an existing directory without creating a lock file inside it.
///
/// # Errors
/// Returns an open or locking error. A busy nonblocking lock returns `WouldBlock`.
pub fn lock_dir(path: &Path, blocking: bool) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags((OFlags::NOFOLLOW | OFlags::DIRECTORY).bits().cast_signed())
        .open(path)?;
    lock_file(file, blocking)
}

fn lock_file(file: File, blocking: bool) -> io::Result<File> {
    let operation = if blocking {
        FlockOperation::LockExclusive
    } else {
        FlockOperation::NonBlockingLockExclusive
    };
    loop {
        match rustix::fs::flock(&file, operation) {
            Ok(()) => return Ok(file),
            Err(rustix::io::Errno::INTR) => {}
            Err(err) => return Err(err.into()),
        }
    }
}

/// Atomically move a name only if the target is absent.
///
/// # Errors
/// Returns an error on a collision, cross-device move or unsupported filesystem.
pub fn rename_new(source: &Path, target: &Path) -> io::Result<()> {
    rustix::fs::renameat_with(CWD, source, CWD, target, RenameFlags::NOREPLACE).map_err(Into::into)
}

/// Atomically exchange two names on the same filesystem.
///
/// # Errors
/// Returns a rename or unsupported filesystem error.
pub fn exchange(first: &Path, second: &Path) -> io::Result<()> {
    rustix::fs::renameat_with(CWD, first, CWD, second, RenameFlags::EXCHANGE).map_err(Into::into)
}

/// Create a private directory and sync its parent.
///
/// # Errors
/// Returns an error on collision, permission denial or sync failure.
pub fn private_dir(path: &Path) -> io::Result<()> {
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    DirBuilder::new().mode(0o700).create(path)?;
    sync_dir(parent)
}

/// Open a new private file without replacing an existing name.
///
/// # Errors
/// Returns an open error.
pub fn private_file(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

/// Remove a caller-owned staging tree, including private directories with
/// restrictive modes applied during a restore.
///
/// # Errors
/// Returns an error if the staging entry cannot be traversed or removed.
pub fn remove_stage(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => return Err(io::ErrorKind::InvalidData.into()),
        Err(error) => return Err(error),
    }
    let mut paths = vec![path.to_path_buf()];
    while let Some(dir) = paths.pop() {
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                paths.push(entry.path());
            }
        }
    }
    fs::remove_dir_all(path)?;
    sync_dir(path.parent().ok_or(io::ErrorKind::InvalidInput)?)
}
