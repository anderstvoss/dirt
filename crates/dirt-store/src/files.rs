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

pub(crate) fn metadata(path: &Path) -> io::Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        result => result.map(Some),
    }
}

pub(crate) fn put_directory(
    parent: &Path,
    name: &str,
    sections: &[(String, Vec<u8>)],
) -> Result<(), StoreError> {
    let stage = loop {
        let sequence = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let path = parent.join(format!("{TEMP_PREFIX}{}-{sequence}", process::id()));
        match fs::create_dir(&path) {
            Ok(()) => break path,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
    };
    let publish = || -> Result<(), StoreError> {
        for (name, bytes) in sections {
            put(&stage, name, bytes)?;
        }
        // Published parts always contain sections, so rename cannot replace
        // one. Existing bundle files cannot be replaced by a directory.
        let destination = parent.join(name);
        if metadata(&destination)?.is_some() {
            return Err(StoreError::Conflict(destination));
        }
        fs::rename(&stage, destination)?;
        Ok(sync_dir(parent)?)
    };
    let result = publish();
    if stage.exists() {
        fs::remove_dir_all(&stage)?;
    }
    result
}

pub(crate) fn check_dir(path: &Path) -> Result<(), StoreError> {
    if !fs::symlink_metadata(path)?.is_dir() {
        return Err(StoreError::UnexpectedFileType(path.into()));
    }
    Ok(())
}

pub(crate) fn read_dir(path: &Path) -> Result<ReadDir, StoreError> {
    check_dir(path)?;
    Ok(fs::read_dir(path)?)
}

pub(crate) fn check_file(path: &Path) -> Result<(), StoreError> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(StoreError::UnexpectedFileType(path.into()));
    }
    Ok(())
}

pub(crate) fn read_file(path: &Path) -> Result<Vec<u8>, StoreError> {
    check_file(path)?;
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
        match fs::create_dir(path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => check_dir(path)?,
            Err(error) => return Err(error.into()),
        }
        sync_dir(if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        })?;
    }
    Ok(())
}

pub(crate) fn matches_existing(path: &Path, bytes: &[u8]) -> Result<bool, StoreError> {
    match read_file(path) {
        Ok(existing) if existing == bytes => Ok(true),
        Ok(_) => Err(StoreError::Conflict(path.into())),
        Err(StoreError::Io(error)) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

pub(crate) fn put(dir: &Path, name: &str, bytes: &[u8]) -> Result<(), StoreError> {
    let path = dir.join(name);
    if matches_existing(&path, bytes)? {
        // The publisher of this entry may still be syncing the directory.
        return Ok(sync_dir(dir)?);
    }
    write(dir, bytes, |temp| publish(temp, &path, bytes))
}

fn publish(temp: &Path, path: &Path, bytes: &[u8]) -> Result<(), StoreError> {
    match fs::hard_link(temp, path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            if matches_existing(path, bytes)? {
                Ok(())
            } else {
                Err(error.into())
            }
        }
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::Unsupported | io::ErrorKind::PermissionDenied
            ) =>
        {
            if matches_existing(path, bytes)? {
                return Ok(());
            }
            Ok(fs::rename(temp, path)?)
        }
        Err(error) => Err(error.into()),
    }
}

fn write(
    dir: &Path,
    bytes: &[u8],
    publish: impl FnOnce(&Path) -> Result<(), StoreError>,
) -> Result<(), StoreError> {
    let (temp, mut file) = create_temp(dir)?;
    let written = file
        .write_all(bytes)
        .and_then(|()| file.flush())
        .and_then(|()| file.sync_all());
    drop(file);
    let published = written
        .map_err(StoreError::Io)
        .and_then(|()| publish(&temp));
    let removed = match fs::remove_file(temp) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    };
    published?;
    removed?;
    Ok(sync_dir(dir)?)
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
pub(crate) fn sync_dir(dir: &Path) -> io::Result<()> {
    let dir = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    File::open(dir)?.sync_all()
}

#[cfg(not(unix))]
pub(crate) fn sync_dir(_dir: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{env, sync::Barrier, thread};

    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            loop {
                let sequence = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
                let path =
                    env::temp_dir().join(format!("dirt-publish-test-{}-{sequence}", process::id()));
                match fs::create_dir(&path) {
                    Ok(()) => return Self(path),
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(error) => panic!("cannot create test directory: {error}"),
                }
            }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn race(inputs: &[u8]) -> (Vec<Result<(), StoreError>>, u8) {
        let dir = TempDir::new();
        let key = dir.0.join("key");
        let staged: Vec<_> = inputs
            .iter()
            .map(|value| {
                let (temp, mut file) = create_temp(&dir.0).unwrap();
                file.write_all(&[*value]).unwrap();
                file.sync_all().unwrap();
                (temp, *value)
            })
            .collect();
        let barrier = Barrier::new(inputs.len());
        let results = thread::scope(|scope| {
            let mut writers = Vec::new();
            for (temp, value) in staged {
                let barrier = &barrier;
                let key = &key;
                writers.push(scope.spawn(move || {
                    barrier.wait();
                    let result = publish(&temp, key, &[value]);
                    if temp.exists() {
                        fs::remove_file(temp).unwrap();
                    }
                    result
                }));
            }
            writers
                .into_iter()
                .map(|writer| writer.join().unwrap())
                .collect()
        });
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
        (results, fs::read(key).unwrap()[0])
    }

    #[test]
    fn hard_link_publication_preserves_the_winner() {
        let inputs = [1, 2, 3, 4, 5, 6, 7, 8];
        let (results, published) = race(&inputs);
        for (input, result) in inputs.into_iter().zip(results) {
            if input == published {
                assert!(result.is_ok());
            } else {
                assert!(matches!(result, Err(StoreError::Conflict(_))));
            }
        }
    }

    #[test]
    fn hard_link_publication_is_idempotent_under_contention() {
        let (results, published) = race(&[42; 8]);
        assert!(results.iter().all(Result::is_ok));
        assert_eq!(published, 42);
    }
}
