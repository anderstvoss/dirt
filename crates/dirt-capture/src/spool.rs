use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

use dirt_core::{digest::ContentDigest, encoding::digest_parts, hash::HashAlgorithm};
use dirt_platform::{durable, source::Stage};

const BUFFER: usize = 64 * 1024;
const SHA256_MAX_BYTES: u64 = u64::MAX / 8;

#[derive(Debug)]
pub struct PayloadSpool {
    path: PathBuf,
    _stage: Option<Stage>,
}

impl PayloadSpool {
    pub(crate) fn new(stage: Stage) -> Self {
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
        if !fs::symlink_metadata(&path)?.is_file() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let actual =
            hash_and_spool(&mut File::open(path)?, None, size).map_err(|error| match error {
                PayloadIo::Read(error) | PayloadIo::Stage(error) => error,
            })?;
        if &actual != digest {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(())
    }

    pub(crate) fn temporary(&self, size: u64) -> io::Result<Option<File>> {
        if size == 0 {
            return Ok(None);
        }
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(self.path.join("pending"))
            .map(Some)
    }

    pub(crate) fn finish(&self, digest: &ContentDigest) -> io::Result<()> {
        let source = self.path.join("pending");
        let destination = self.blob_path(digest).ok_or(io::ErrorKind::InvalidData)?;
        match fs::hard_link(&source, destination) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
        fs::remove_file(source)
    }

    pub(crate) fn discard_pending(&self) -> io::Result<()> {
        match fs::remove_file(self.path.join("pending")) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        }
    }
}

pub(crate) enum PayloadIo {
    Read(io::Error),
    Stage(io::Error),
}

pub(crate) fn hash_and_spool(
    reader: &mut dyn Read,
    mut output: Option<&mut File>,
    size: u64,
) -> Result<ContentDigest, PayloadIo> {
    if size > SHA256_MAX_BYTES {
        return Err(PayloadIo::Read(io::Error::new(
            io::ErrorKind::InvalidData,
            "file exceeds SHA-256 input limit",
        )));
    }

    let mut hash = HashAlgorithm::Sha256.hasher(1);
    let mut buffer = vec![0; BUFFER];
    let mut left = size;
    while left != 0 {
        let next = usize::try_from(left.min(BUFFER as u64))
            .map_err(|_| PayloadIo::Read(io::ErrorKind::InvalidData.into()))?;
        let bytes = &mut buffer[..next];
        reader.read_exact(bytes).map_err(PayloadIo::Read)?;
        hash.update(bytes);
        if let Some(file) = output.as_deref_mut() {
            if bytes.iter().all(|byte| *byte == 0) {
                file.seek(SeekFrom::Current(i64::try_from(next).map_err(|_| {
                    PayloadIo::Stage(io::ErrorKind::InvalidData.into())
                })?))
                .map_err(PayloadIo::Stage)?;
            } else {
                file.write_all(bytes).map_err(PayloadIo::Stage)?;
            }
        }
        left -= next as u64;
    }
    if reader
        .take(1)
        .read(&mut buffer[..1])
        .map_err(PayloadIo::Read)?
        != 0
    {
        return Err(PayloadIo::Read(io::Error::new(
            io::ErrorKind::InvalidData,
            "file exceeds reported size",
        )));
    }
    if let Some(file) = output {
        file.set_len(size).map_err(PayloadIo::Stage)?;
    }
    Ok(ContentDigest(hash.finalize()))
}
