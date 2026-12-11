use std::{
    fs::{self, DirBuilder, Permissions},
    io,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

/// Materializes a source view in a private staging directory owned by the caller.
pub trait Acquisition {
    /// Copies the source into a new directory at `destination`.
    ///
    /// # Errors
    ///
    /// Returns a typed platform error if acquisition fails.
    fn stage(
        &self,
        source: &Path,
        destination: &Path,
    ) -> Result<dirt_platform::CopyReport, dirt_platform::PlatformError>;
}

/// Descriptor-relative Linux copy with reflink and sparse extent preservation.
pub struct LinuxCopy;

impl Acquisition for LinuxCopy {
    fn stage(
        &self,
        source: &Path,
        destination: &Path,
    ) -> Result<dirt_platform::CopyReport, dirt_platform::PlatformError> {
        dirt_platform::copy_tree(source, destination)
    }
}

pub(crate) struct Scratch(pub PathBuf);

impl Scratch {
    pub(crate) fn new(parent: &Path) -> io::Result<Self> {
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        for _ in 0..128 {
            let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let path = parent.join(format!(".dirt-restic-{}-{sequence}", std::process::id()));
            match DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => {
                    // Do not propagate the scratch parent's setgid bit to
                    // files that must be owned by the mapped primary group.
                    let scratch = Self(path);
                    fs::set_permissions(&scratch.0, Permissions::from_mode(0o700))?;
                    return Ok(scratch);
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "could not reserve private staging directory",
        ))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // Restored or copied directory modes can prohibit removing their children.
        // Only descend into real directories in the private scratch tree.
        let mut pending = vec![self.0.clone()];
        while let Some(path) = pending.pop() {
            if fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_dir()) {
                let _ = fs::set_permissions(&path, Permissions::from_mode(0o700));
                if let Ok(children) = fs::read_dir(path) {
                    pending.extend(children.flatten().map(|entry| entry.path()));
                }
            }
        }
        let _ = fs::remove_dir_all(&self.0);
    }
}
