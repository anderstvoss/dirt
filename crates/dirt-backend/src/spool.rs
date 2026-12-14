use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
};

use dirt_core::{digest::ContentDigest, encoding::digest_parts};
use dirt_platform::{durable, source::Stage};

#[derive(Debug)]
pub struct PayloadSpool {
    path: PathBuf,
    _stage: Option<Stage>,
}

impl PayloadSpool {
    /// Takes ownership of an accepted acquisition stage.
    #[must_use]
    pub fn acquired(stage: Stage) -> Self {
        Self {
            path: stage.path().to_path_buf(),
            _stage: Some(stage),
        }
    }

    /// Returns the private spool location for a nonempty payload.
    /// The caller must keep this spool alive and leave its files unmodified.
    #[must_use]
    pub fn blob_path(&self, digest: &ContentDigest) -> Option<PathBuf> {
        let (_, hex) = digest_parts(&digest.0).ok()?;
        Some(self.path.join(hex))
    }

    /// Opens an existing spool kept in a caller-owned directory.
    #[must_use]
    pub fn retained(path: PathBuf) -> Self {
        Self { path, _stage: None }
    }

    /// Flushes acquired payloads and moves them to their independent capture
    /// directory. The destination's parent must already exist. The observer
    /// sees the write, sync and rename boundaries in that order.
    ///
    /// # Errors
    /// Returns any open, sync or no-replace rename error.
    pub fn retain(
        self,
        destination: &Path,
        mut observe: impl FnMut(&'static str),
    ) -> io::Result<()> {
        observe("payload-write");
        for entry in fs::read_dir(&self.path)? {
            let entry = entry?;
            if !entry.file_type()?.is_file() {
                return Err(io::ErrorKind::InvalidData.into());
            }
            durable::sync_data(&File::open(entry.path())?)?;
        }
        durable::sync_dir(&self.path)?;
        observe("payload-sync");
        let source_parent = self.path.parent().ok_or(io::ErrorKind::InvalidInput)?;
        let destination_parent = destination.parent().ok_or(io::ErrorKind::InvalidInput)?;
        durable::rename_new(&self.path, destination)?;
        observe("payload-rename");
        durable::sync_dir(destination_parent)?;
        durable::sync_dir(source_parent)
    }

    /// Verifies a durable payload's length and content hash.
    ///
    /// # Errors
    /// Returns an I/O error or `InvalidData` on a payload mismatch.
    pub fn verify(&self, digest: &ContentDigest, size: u64) -> io::Result<()> {
        let path = self.blob_path(digest).ok_or(io::ErrorKind::InvalidData)?;
        let metadata = fs::symlink_metadata(&path)?;
        if !metadata.is_file()
            || metadata.len() != size
            || crate::level2::file_digest(&path, &digest.0).map_err(io::Error::other)? != digest.0
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(())
    }
}
