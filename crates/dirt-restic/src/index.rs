use std::{
    collections::BTreeSet,
    fs::{self, File, OpenOptions},
    io::{self, Write as _},
    os::unix::fs::OpenOptionsExt as _,
    path::Path,
};

use dirt_core::identity::CaptureId;

use crate::{Error, scratch::Scratch};

pub(crate) fn lock(path: &Path) -> Result<File, Error> {
    let name = path
        .file_name()
        .ok_or(Error::Protocol("published index path"))?;
    let mut lock = name.to_os_string();
    lock.push(".lock");
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path.with_file_name(lock))?;
    file.lock()?;
    Ok(file)
}

pub(crate) fn read(path: &Path) -> Result<BTreeSet<CaptureId>, Error> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(error) => return Err(error.into()),
    };
    let ids: BTreeSet<CaptureId> = text
        .lines()
        .map(str::parse)
        .collect::<Result<_, _>>()
        .map_err(|_| Error::Protocol("published index capture ID"))?;
    if text.bytes().filter(|byte| *byte == b'\n').count() != ids.len()
        || (!text.is_empty() && !text.ends_with('\n'))
    {
        return Err(Error::Protocol("published index newline or duplicate ID"));
    }
    Ok(ids)
}

pub(crate) fn write_ids(path: &Path, ids: &BTreeSet<CaptureId>) -> Result<(), Error> {
    replace(path, |file| {
        for id in ids {
            writeln!(file, "{id}")?;
        }
        Ok(())
    })
}

pub(crate) fn replace(
    path: &Path,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> Result<(), Error> {
    let parent = path
        .parent()
        .ok_or(Error::Protocol("local state path has no parent"))?;
    let scratch = Scratch::new(parent)?;
    let temporary = scratch.0.join("replace");
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)?;
    write(&mut file)?;
    file.sync_all()?;
    fs::rename(&temporary, path)?;
    File::open(parent)?.sync_all()?;
    Ok(())
}
