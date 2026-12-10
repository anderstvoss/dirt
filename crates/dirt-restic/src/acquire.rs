use std::{
    fs::{self, DirBuilder, Permissions},
    io,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
};

/// Materializes a source view in a private staging directory owned by the caller.
pub trait Acquisition {
    /// Copies the source into a new directory at `destination`.
    ///
    /// # Errors
    ///
    /// Returns an I/O error if acquisition fails.
    fn stage(&self, source: &Path, destination: &Path) -> io::Result<()>;
}

/// GNU coreutils copy with a reflink when available and a byte copy fallback.
pub struct LinuxCopy;

impl Acquisition for LinuxCopy {
    fn stage(&self, source: &Path, destination: &Path) -> io::Result<()> {
        let status = Command::new("cp")
            .args(["--archive", "--reflink=auto", "--"])
            .arg(source)
            .arg(destination)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?;
        if !status.success() {
            return Err(io::Error::other("GNU cp could not stage source"));
        }
        Ok(())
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
                Ok(()) => return Ok(Self(path)),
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
