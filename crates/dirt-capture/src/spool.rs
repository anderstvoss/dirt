use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::Path,
};

use dirt_core::{digest::ContentDigest, hash::HashAlgorithm};

use crate::PayloadSpool;

const BUFFER: usize = 64 * 1024;
const SHA256_MAX_BYTES: u64 = u64::MAX / 8;

pub(crate) struct SpoolWriter<'a>(pub &'a Path);

impl SpoolWriter<'_> {
    pub(crate) fn temporary(&self) -> io::Result<File> {
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(self.0.join("pending"))
    }

    pub(crate) fn blob_path(&self, digest: &ContentDigest) -> Option<std::path::PathBuf> {
        PayloadSpool::retained(self.0.to_path_buf()).blob_path(digest)
    }

    pub(crate) fn finish(&self, digest: &ContentDigest) -> io::Result<()> {
        let source = self.0.join("pending");
        let destination = self.blob_path(digest).ok_or(io::ErrorKind::InvalidData)?;
        match fs::hard_link(&source, destination) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
        fs::remove_file(source)
    }

    pub(crate) fn discard_pending(&self) -> io::Result<()> {
        match fs::remove_file(self.0.join("pending")) {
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
