use std::{
    fs::{self, File, OpenOptions, ReadDir},
    io::{self, Write},
    path::{Path, PathBuf},
    process,
    sync::atomic::{AtomicU64, Ordering},
};

use crate::StoreError;

pub(crate) const TEMP_PREFIX: &str = ".dirt-tmp-";
static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

pub(crate) fn read_dir(path: &Path) -> Result<ReadDir, StoreError> {
    if !fs::symlink_metadata(path)?.is_dir() {
        return Err(StoreError::UnexpectedFileType(path.into()));
    }
    Ok(fs::read_dir(path)?)
}

pub(crate) fn require_name(dir: &Path, name: &str) -> Result<PathBuf, StoreError> {
    // Use the directory entry's spelling even on case-insensitive filesystems.
    let mut alias = None;
    for entry in read_dir(dir)? {
        let entry = entry?;
        let actual = entry.file_name();
        if actual == name {
            return Ok(entry.path());
        }
        if actual
            .as_encoded_bytes()
            .eq_ignore_ascii_case(name.as_bytes())
        {
            alias = Some(entry.path());
        }
    }
    match alias {
        Some(path) => Err(StoreError::InvalidName(path)),
        None => Err(io::Error::from(io::ErrorKind::NotFound).into()),
    }
}

pub(crate) fn read_file(path: &Path) -> Result<Vec<u8>, StoreError> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(StoreError::UnexpectedFileType(path.into()));
    }
    Ok(fs::read(path)?)
}

pub(crate) fn ensure_dir(path: &Path) -> Result<(), StoreError> {
    let path = if path.as_os_str().is_empty() {
        Path::new(".")
    } else {
        path
    };
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => return Ok(()),
        Ok(_) => return Err(StoreError::UnexpectedFileType(path.into())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    if let Some(parent) = path.parent() {
        ensure_dir(parent)?;
        fs::create_dir(path)?;
        sync_dir(if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        })?;
    }
    Ok(())
}

pub(crate) fn put(dir: &Path, name: &str, bytes: &[u8]) -> Result<(), StoreError> {
    let path = dir.join(name);
    match read_file(&path) {
        Ok(existing) => {
            require_name(dir, name)?;
            return if existing == bytes {
                Ok(())
            } else {
                Err(StoreError::Conflict(path))
            };
        }
        Err(StoreError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }

    let (temp, mut file) = create_temp(dir)?;
    let result = (|| {
        file.write_all(bytes)?;
        file.flush()?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, path)?;
        sync_dir(dir)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    Ok(result?)
}

fn create_temp(dir: &Path) -> io::Result<(PathBuf, File)> {
    loop {
        let sequence = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("{TEMP_PREFIX}{}-{sequence}", process::id()));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
}

#[cfg(unix)]
fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

#[cfg(not(unix))]
fn sync_dir(_dir: &Path) -> io::Result<()> {
    Ok(())
}
