//! Owned transaction work and sibling restore staging. Only the operation
//! holding the relevant lock may clean it. Temporary verification work is RAII.
use std::{
    fs, io,
    path::{Path, PathBuf},
};

use dirt_platform::durable;
use dirt_store::Store;

use crate::{Error, HASH, OperationId, checkpoint, ensure_private_dir};

pub(super) struct TransactionStaging(PathBuf);

impl TransactionStaging {
    pub(super) fn open(root: &Path) -> io::Result<Self> {
        let root = root.join("work");
        ensure_private_dir(&root)?;
        Ok(Self(root))
    }

    pub(super) fn root(&self) -> &Path {
        &self.0
    }

    pub(super) fn path(&self, id: OperationId) -> PathBuf {
        self.0.join(id.to_string())
    }

    pub(super) fn staged_store(&self, id: OperationId) -> Store {
        Store::new(self.path(id).join("staged-store"), HASH)
    }

    pub(super) fn prepare(&self, id: OperationId) -> io::Result<PathBuf> {
        self.remove(id)?;
        let work = self.path(id);
        ensure_private_dir(&work)?;
        Ok(work)
    }

    pub(super) fn remove(&self, id: OperationId) -> io::Result<()> {
        durable::remove_stage(&self.path(id))
    }

    pub(super) fn retirement(&self, id: OperationId) -> io::Result<PathBuf> {
        let work = self.path(id);
        ensure_private_dir(&work)?;
        Ok(work.join("cancelled-capture"))
    }

    pub(super) fn temporary(&self, id: OperationId) -> io::Result<TemporaryWork> {
        let path = self.path(id);
        durable::private_dir(&path)?;
        Ok(TemporaryWork(path))
    }
}

pub(super) struct TemporaryWork(PathBuf);

impl TemporaryWork {
    pub(super) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TemporaryWork {
    fn drop(&mut self) {
        let _ = durable::remove_stage(&self.0);
    }
}

pub(super) fn native_download(work: &Path) -> PathBuf {
    work.join("native")
}

pub(super) fn native_metadata(download: &Path) -> PathBuf {
    download.join("meta")
}

pub(super) fn native_data(download: &Path) -> PathBuf {
    download.join("data")
}

pub(super) fn restore_output(work: &Path) -> PathBuf {
    work.join("data")
}

pub(super) fn reserve_restore(stage: &Path, id: OperationId) -> Result<(), Error> {
    durable::private_dir(stage)?;
    checkpoint("restore-mkdir");
    dirt_platform::set_xattr(stage, STAGE_OWNER, id.to_string().as_bytes())?;
    durable::sync_dir(stage)?;
    checkpoint("restore-reserved");
    Ok(())
}

pub(super) fn stage_path(destination: &Path, id: OperationId) -> io::Result<PathBuf> {
    let stage = destination
        .parent()
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?
        .join(format!(".dirt-stage-{id}"));
    if stage == destination {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(stage)
}

pub(super) fn path_exists(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

pub(super) fn stage_owned(path: &Path, id: OperationId) -> Result<bool, Error> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => return Err(Error::StagingOwnership(path.into())),
    }
    let attrs = dirt_platform::read_xattrs(path)?;
    match attrs.attributes.get(STAGE_OWNER) {
        Some(owner) if owner == id.to_string().as_bytes() => Ok(true),
        None if fs::read_dir(path)?.next().transpose()?.is_none() => Ok(false),
        _ => Err(Error::StagingOwnership(path.into())),
    }
}

const STAGE_OWNER: &[u8] = b"user.dirt.stage";

pub(super) fn clean_restore_stage(path: &Path, id: OperationId) -> Result<(), Error> {
    if stage_owned(path, id)? {
        durable::remove_stage(path)?;
    } else if path_exists(path)? {
        // The staging name was reserved at intent only after checking it did
        // not exist. An interruption before marking can leave an empty mkdir.
        // The kernel refuses to remove any entry containing data.
        fs::remove_dir(path)?;
        durable::sync_dir(
            path.parent()
                .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?,
        )?;
    }
    Ok(())
}

pub(super) fn sync_move(stage: &Path, destination: &Path) -> io::Result<()> {
    durable::sync_dir(
        destination
            .parent()
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?,
    )?;
    durable::sync_dir(stage)
}

#[cfg(test)]
mod tests {
    use super::{OperationId, Path, io, stage_path};

    #[test]
    fn staging_name_cannot_alias_the_destination() {
        let id: OperationId = "00000000-0000-4000-8000-000000000001".parse().unwrap();
        let name = format!(".dirt-stage-{id}");
        let target = Path::new("/").join(name);
        assert_eq!(
            stage_path(&target, id).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }
}
