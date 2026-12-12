use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, BufRead, BufReader, Write},
    path::Path,
    process::Stdio,
};

use dirt_core::identity::{CaptureId, DatasetId};
use dirt_platform::durable;

use crate::{Error, Locators, Oid, Repository, ZERO, driver};

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct Key(pub DatasetId, pub CaptureId);

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum Role {
    Complete,
    Record,
}

impl Role {
    fn name(self) -> &'static str {
        match self {
            Self::Complete => "captures",
            Self::Record => "records",
        }
    }
}

impl Key {
    pub(crate) fn name(self, role: Role) -> String {
        format!("refs/dirt/datasets/{}/{}/{}", self.0, role.name(), self.1)
    }

    fn parse(name: &str) -> Result<(Self, Role), Error> {
        let invalid = || Error::Corruption("unexpected ref in refs/dirt");
        let mut parts = name.split('/');
        let (
            Some("refs"),
            Some("dirt"),
            Some("datasets"),
            Some(dataset),
            Some(role),
            Some(capture),
            None,
        ) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        )
        else {
            return Err(invalid());
        };
        let role = match role {
            "captures" => Role::Complete,
            "records" => Role::Record,
            _ => return Err(invalid()),
        };
        let key = Self(
            dataset.parse().map_err(|_| invalid())?,
            capture.parse().map_err(|_| invalid())?,
        );
        if key.name(role) != name {
            return Err(invalid());
        }
        Ok((key, role))
    }
}

#[derive(Default)]
pub(crate) struct Pair {
    pub complete: Option<Oid>,
    pub record: Option<Oid>,
}

impl Pair {
    pub(crate) fn required(self) -> Result<Locators, Error> {
        match (self.complete, self.record) {
            (Some(complete), Some(record)) => Ok(Locators { complete, record }),
            (None, None) => Err(Error::Missing),
            _ => Err(Error::Corruption("missing Git publication pair")),
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
pub struct MissingPair {
    pub dataset: DatasetId,
    pub capture: CaptureId,
    pub complete: Option<Oid>,
    pub record: Option<Oid>,
}

impl Repository {
    pub(crate) fn inventory(&self) -> Result<BTreeMap<(Key, Role), Oid>, Error> {
        self.ref_inventory("refs/dirt")
    }

    pub(crate) fn record_inventory(&self) -> Result<BTreeMap<(Key, Role), Oid>, Error> {
        self.ref_inventory("refs/dirt/datasets/*/records/*")
    }

    fn ref_inventory(&self, pattern: &str) -> Result<BTreeMap<(Key, Role), Oid>, Error> {
        let output = self
            .git
            .command(None)
            .args([
                "for-each-ref",
                "--format=%(refname) %(objectname) %(symref)",
                pattern,
            ])
            .output()?;
        if !output.stderr.is_empty() {
            return Err(Error::Corruption("unreadable Git ref"));
        }
        let raw = driver::checked("for-each-ref", output)?;
        driver::ascii(&raw)?
            .lines()
            .map(|row| {
                let mut fields = row.split(' ');
                let (Some(name), Some(oid), Some(""), None) =
                    (fields.next(), fields.next(), fields.next(), fields.next())
                else {
                    return Err(Error::Corruption("unexpected or symbolic dirt ref"));
                };
                let oid = Oid::parse(oid).ok_or(Error::Corruption("invalid ref object ID"))?;
                Ok((Key::parse(name)?, oid))
            })
            .collect()
    }

    pub(crate) fn pair(&self, key: Key) -> Result<Pair, Error> {
        let mut refs = self.inventory()?;
        Ok(Pair {
            complete: refs.remove(&(key, Role::Complete)),
            record: refs.remove(&(key, Role::Record)),
        })
    }

    /// Reports the exact native references for a capture, including incomplete pairs.
    ///
    /// # Errors
    /// Reports unexpected refs or Git failures.
    pub fn capture_refs(
        &self,
        dataset: DatasetId,
        capture: CaptureId,
    ) -> Result<MissingPair, Error> {
        let pair = self.pair(Key(dataset, capture))?;
        Ok(MissingPair {
            dataset,
            capture,
            complete: pair.complete,
            record: pair.record,
        })
    }

    /// Reports both kinds of missing publication pair without reading payload data.
    ///
    /// # Errors
    /// Reports unexpected refs or Git failures.
    pub fn missing_pairs(&self) -> Result<Vec<MissingPair>, Error> {
        let refs = self.inventory()?;
        let keys: BTreeSet<_> = refs.keys().map(|(key, _)| *key).collect();
        Ok(keys
            .into_iter()
            .filter_map(|key| {
                let complete = refs.get(&(key, Role::Complete)).cloned();
                let record = refs.get(&(key, Role::Record)).cloned();
                (complete.is_none() || record.is_none()).then_some(MissingPair {
                    dataset: key.0,
                    capture: key.1,
                    complete,
                    record,
                })
            })
            .collect())
    }

    pub(crate) fn lock(&self) -> Result<File, Error> {
        durable::lock_dir(self.path(), true).map_err(Error::Io)
    }

    pub(crate) fn check_ref_directories(&self, path: &str) -> Result<(), Error> {
        let mut directory = self.path().to_owned();
        for component in path.split('/') {
            directory.push(component);
            match fs::symlink_metadata(&directory) {
                Ok(metadata) if metadata.is_dir() => {}
                Ok(_) => return Err(Error::Corruption("non-directory dirt ref ancestor")),
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }

    fn check_ref(&self, name: &str) -> Result<(), Error> {
        let (parent, _) = name
            .rsplit_once('/')
            .ok_or(Error::Protocol("ref directory"))?;
        self.check_ref_directories(parent)?;
        let path = self.path().join(name);
        if path.symlink_metadata().is_ok_and(|meta| !meta.is_file()) {
            return Err(Error::Corruption("invalid loose dirt ref"));
        }
        let reflog = self.path().join("logs").join(name);
        if exists(&reflog)? {
            return Err(Error::Corruption("existing dirt reflog"));
        }
        let lock = self.path().join(format!("{name}.lock"));
        if exists(&lock)? {
            return Err(Error::StaleLock(lock));
        }
        Ok(())
    }

    pub(crate) fn create_ref(
        &self,
        key: Key,
        role: Role,
        oid: &Oid,
        guard: &File,
        prepared: impl FnOnce() -> io::Result<()>,
    ) -> Result<(), Error> {
        let name = key.name(role);
        self.check_ref(&name)?;
        if let Some(existing) = self.inventory()?.get(&(key, role)) {
            return if existing == oid {
                self.sync_ref(&name)
            } else {
                Err(Error::Conflict)
            };
        }
        self.prepare_ref(&name, oid, guard, prepared)?;
        self.sync_ref(&name)?;
        if self.inventory()?.get(&(key, role)) != Some(oid) {
            return Err(Error::Conflict);
        }
        Ok(())
    }

    fn sync_ref(&self, name: &str) -> Result<(), Error> {
        let path = self.path().join(name);
        for dir in path.ancestors().skip(1) {
            if exists(dir)? {
                durable::sync_dir(dir)?;
            }
            if dir == self.path() {
                break;
            }
        }
        Ok(())
    }

    fn prepare_ref(
        &self,
        name: &str,
        oid: &Oid,
        guard: &File,
        prepared: impl FnOnce() -> io::Result<()>,
    ) -> Result<(), Error> {
        let mut child = self
            .git
            .command(None)
            .args(["update-ref", "--stdin"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(guard.try_clone()?))
            .spawn()?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let result = (|| {
            let mut input = stdin.ok_or(Error::Protocol("ref transaction stdin"))?;
            let mut output =
                BufReader::new(stdout.ok_or(Error::Protocol("ref transaction stdout"))?);
            write!(
                input,
                "start\noption no-deref\nupdate {name} {} {ZERO}\nprepare\n",
                oid.as_str()
            )?;
            acknowledge(&mut output, "start: ok\n")?;
            acknowledge(&mut output, "prepare: ok\n")?;
            prepared()?;
            input.write_all(b"commit\n")?;
            acknowledge(&mut output, "commit: ok\n")
        })();
        let status = child.wait()?;
        if !status.success() {
            return Err(Error::Process("update-ref", status.code()));
        }
        result
    }

    fn update_ref(&self, args: &[&str], guard: &File) -> Result<(), Error> {
        // Preserve the same open-file description in Git until its ref transaction exits.
        let output = self
            .git
            .command(None)
            .arg("update-ref")
            .args(args)
            .stdin(Stdio::from(guard.try_clone()?))
            .output()?;
        driver::checked("update-ref", output)?;
        Ok(())
    }

    /// Removes the exact orphan ref the caller has authorized by object ID.
    ///
    /// # Errors
    /// Rejects a published, missing or changed capture.
    pub fn delete_unpublished(
        &self,
        dataset: DatasetId,
        capture: CaptureId,
        authorized: &Oid,
    ) -> Result<(), Error> {
        let guard = self.lock()?;
        let key = Key(dataset, capture);
        let pair = self.pair(key)?;
        if pair.record.is_some() || pair.complete.as_ref() != Some(authorized) {
            return Err(Error::Conflict);
        }
        self.delete_ref(key, Role::Complete, authorized, &guard)
    }

    /// Deletes the exact pair authorized by the caller. The marker is removed first.
    ///
    /// # Errors
    /// Rejects a changed pair. If interrupted after marker deletion, the complete
    /// ref remains eligible for separately authorized orphan deletion.
    pub fn delete_capture(
        &self,
        dataset: DatasetId,
        capture: CaptureId,
        authorized: &Locators,
    ) -> Result<(), Error> {
        let guard = self.lock()?;
        let key = Key(dataset, capture);
        if &self.pair(key)?.required()? != authorized {
            return Err(Error::Conflict);
        }
        self.check_ref(&key.name(Role::Complete))?;
        self.delete_ref(key, Role::Record, &authorized.record, &guard)?;
        self.delete_ref(key, Role::Complete, &authorized.complete, &guard)
    }

    fn delete_ref(&self, key: Key, role: Role, old: &Oid, guard: &File) -> Result<(), Error> {
        let name = key.name(role);
        self.check_ref(&name)?;
        self.update_ref(&["--no-deref", "-d", &name, old.as_str()], guard)?;
        self.sync_ref(&name)?;
        if self.inventory()?.contains_key(&(key, role)) {
            return Err(Error::Conflict);
        }
        Ok(())
    }

    /// Removes lock files for exactly this dirt capture under the repository
    /// lock, after the owner has ruled out external Git writers to these refs.
    ///
    /// # Errors
    /// Rejects non-regular lock entries and reports filesystem errors.
    pub fn clear_stale_locks(&self, dataset: DatasetId, capture: CaptureId) -> Result<(), Error> {
        let _guard = self.lock()?;
        let key = Key(dataset, capture);
        for role in [Role::Complete, Role::Record] {
            let name = key.name(role);
            let (parent, _) = name
                .rsplit_once('/')
                .ok_or(Error::Protocol("ref directory"))?;
            self.check_ref_directories(parent)?;
            let path = self.path().join(format!("{name}.lock"));
            if exists(&path)? {
                if !fs::symlink_metadata(&path)?.is_file() {
                    return Err(Error::Corruption("invalid dirt ref lock"));
                }
                fs::remove_file(&path)?;
                self.sync_ref(&name)?;
            }
        }
        Ok(())
    }
}

fn exists(path: &Path) -> io::Result<bool> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}
fn acknowledge(output: &mut impl BufRead, expected: &str) -> Result<(), Error> {
    let mut line = String::new();
    output.read_line(&mut line)?;
    if line == expected {
        Ok(())
    } else {
        Err(Error::Protocol("ref transaction acknowledgement"))
    }
}
