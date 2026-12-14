use std::{
    ffi::OsString,
    fs, io,
    os::unix::ffi::OsStringExt,
    path::{Path, PathBuf},
    process::Command,
};

use dirt_backend::level2;
use dirt_core::identity::{CaptureId, DatasetId};

use crate::{
    Error, Locators, Oid, PublicationEvent, Repository, Scratch, driver,
    objects::encoded,
    refs::{Key, Role},
};

/// A direct repository path (optionally a file URL), or an SSH or HTTPS URL.
/// Transport credentials are supplied by the caller.
pub struct Remote {
    pub url: OsString,
    pub ssh_command: Option<OsString>,
    pub credential_helper: Option<OsString>,
}

enum Location<'a> {
    Direct(PathBuf),
    Network(&'a str),
}

impl Remote {
    fn location(&self) -> Result<Location<'_>, Error> {
        let address = self.url.as_encoded_bytes();
        if let Some(path) = address.strip_prefix(b"file://") {
            if !path.starts_with(b"/") {
                return Err(Error::Protocol("file URL requires an absolute local path"));
            }
            return Ok(Location::Direct(decode_file_path(path)?));
        }
        if address.starts_with(b"ssh://") || address.starts_with(b"https://") {
            return self
                .url
                .to_str()
                .map(Location::Network)
                .ok_or(Error::Protocol("non-UTF-8 network URL"));
        }
        if address.is_empty() || address.windows(3).any(|window| window == b"://") {
            return Err(Error::Protocol("unsupported transport URL"));
        }
        Ok(Location::Direct(PathBuf::from(&self.url)))
    }

    /// Whether this destination uses direct repository writes.
    ///
    /// # Errors
    /// Returns a protocol error for an invalid or unsupported locator.
    pub fn is_direct(&self) -> Result<bool, Error> {
        Ok(matches!(self.location()?, Location::Direct(_)))
    }

    /// Returns a locator to fingerprint in the local publication journal.
    ///
    /// # Errors
    /// Rejects invalid locators and inaccessible direct targets.
    pub fn binding(&self) -> Result<OsString, Error> {
        self.binding_with_git(Path::new(driver::DEFAULT_GIT))
    }

    /// Returns the binding using the selected Git executable for direct targets.
    ///
    /// # Errors
    /// Rejects inaccessible direct targets, invalid locators and invalid Git executables.
    pub fn binding_with_git(&self, program: &Path) -> Result<OsString, Error> {
        match self.location()? {
            Location::Direct(path) => {
                let target = Repository::open_with_git(&path, program)?;
                let (device, inode) = target.identity();
                Ok(format!("direct {device} {inode}").into())
            }
            Location::Network(url) => Ok(url.into()),
        }
    }

    fn command(&self, repo: &Repository) -> Command {
        let mut command = repo.git.command(None);
        command.env("GIT_ALLOW_PROTOCOL", "ssh:https").args([
            "-c",
            "credential.helper=",
            "-c",
            "push.pushOption=",
            "-c",
            "fetch.unpackLimit=0",
        ]);
        if let Some(helper) = &self.credential_helper {
            let mut config = OsString::from("credential.helper=");
            config.push(helper);
            command.arg("-c").arg(config);
        }
        if let Some(ssh) = &self.ssh_command {
            command.env("GIT_SSH_COMMAND", ssh);
        }
        command
    }

    fn push_ref(&self, repo: &Repository, url: &str, name: &str, oid: &Oid) -> Result<(), Error> {
        let lease = format!("--force-with-lease={name}:");
        let spec = format!("{}:{name}", oid.as_str());
        let output = self
            .command(repo)
            .args([
                "push",
                "--no-tags",
                "--no-verify",
                "--recurse-submodules=no",
                &lease,
                "--",
                url,
                &spec,
            ])
            .output()?;
        driver::checked("push", output)?;
        Ok(())
    }

    fn fetch_ref(&self, repo: &Repository, url: &str, name: &str) -> Result<(), Error> {
        let spec = format!("{name}:{name}");
        let output = self
            .command(repo)
            .args([
                "fetch",
                "--no-tags",
                "--no-recurse-submodules",
                "--no-write-fetch-head",
                "--no-auto-maintenance",
                "--refmap=",
                "--",
                url,
                &spec,
            ])
            .output()?;
        driver::checked("fetch", output)?;
        Ok(())
    }
}

impl Repository {
    /// Transfers and verifies one capture before publishing the target record.
    ///
    /// # Errors
    /// Rejects conflicts, corrupt readback and failed transport.
    pub fn push(
        &self,
        dataset: DatasetId,
        capture: CaptureId,
        remote: &Remote,
        scratch: &Path,
    ) -> Result<Locators, Error> {
        self.push_transaction(dataset, capture, remote, scratch, |_| Ok(()))
    }

    /// Transfers a capture with caller-observable boundaries for recovery.
    ///
    /// # Errors
    /// Returns any validation, persistence, transport or observer error.
    pub fn push_transaction(
        &self,
        dataset: DatasetId,
        capture: CaptureId,
        remote: &Remote,
        scratch: &Path,
        mut progress: impl FnMut(&'static str) -> io::Result<()>,
    ) -> Result<Locators, Error> {
        let key = Key(dataset, capture);
        match remote.location()? {
            Location::Direct(path) => self.copy_to(
                key,
                &Self::open_using(&path, self.git.installation.clone())?,
                scratch,
                &mut progress,
            ),
            Location::Network(url) => self.push_network(key, remote, url, scratch, &mut progress),
        }
    }

    fn push_network(
        &self,
        key: Key,
        remote: &Remote,
        url: &str,
        scratch: &Path,
        progress: &mut impl FnMut(&'static str) -> io::Result<()>,
    ) -> Result<Locators, Error> {
        let local = self.pair(key)?.required()?;
        let stage = Scratch::new(scratch)?;
        let source = stage.0.join("source");
        let (record, _) = self.verify_complete(key, &local.complete, &source, None)?;
        dirt_platform::durable::remove_stage(&source)?;
        if self.verify_record(key, &local.record)? != record {
            return Err(Error::Corruption("local record pair"));
        }
        let verification =
            Self::init_using(&stage.0.join("verify.git"), self.git.installation.clone())?;
        let complete = key.name(Role::Complete);
        progress("git-before-network-capture")?;
        remote.push_ref(self, url, &complete, &local.complete)?;
        progress("git-after-network-capture")?;
        remote.fetch_ref(&verification, url, &complete)?;
        let readback = verification.pair(key)?.complete.ok_or(Error::Missing)?;
        if readback != local.complete {
            return Err(Error::Conflict);
        }
        let download = stage.0.join("readback");
        let (restored, _) = verification.verify_complete(key, &readback, &download, None)?;
        dirt_platform::durable::remove_stage(&download)?;
        if restored != record {
            return Err(Error::Corruption("remote complete record"));
        }
        let marker = key.name(Role::Record);
        progress("git-before-network-record")?;
        remote.push_ref(self, url, &marker, &local.record)?;
        progress("git-after-network-record")?;
        remote.fetch_ref(&verification, url, &marker)?;
        let remote_pair = verification.pair(key)?.required()?;
        if remote_pair != local || verification.verify_record(key, &remote_pair.record)? != record {
            return Err(Error::Corruption("remote publication pair"));
        }
        Ok(local)
    }

    /// Imports a single verified capture. Network fetches use disposable storage
    /// and one explicit refspec per request.
    ///
    /// # Errors
    /// Rejects conflicts, incomplete pairs and failed verification or transport.
    pub fn fetch(
        &self,
        dataset: DatasetId,
        capture: CaptureId,
        remote: &Remote,
        scratch: &Path,
    ) -> Result<Locators, Error> {
        let key = Key(dataset, capture);
        match remote.location()? {
            Location::Direct(path) => Self::open_using(&path, self.git.installation.clone())?
                .copy_to(key, self, scratch, &mut |_| Ok(())),
            Location::Network(url) => {
                let stage = Scratch::new(scratch)?;
                let verification =
                    Self::init_using(&stage.0.join("fetch.git"), self.git.installation.clone())?;
                for role in [Role::Complete, Role::Record] {
                    remote.fetch_ref(&verification, url, &key.name(role))?;
                }
                verification.copy_to(key, self, &stage.0, &mut |_| Ok(()))
            }
        }
    }

    pub(crate) fn copy_to(
        &self,
        key: Key,
        target: &Self,
        scratch: &Path,
        progress: &mut impl FnMut(&'static str) -> io::Result<()>,
    ) -> Result<Locators, Error> {
        let pair = self.pair(key)?.required()?;
        let stage = Scratch::new(scratch)?;
        let native = stage.0.join("source");
        let (record, parts) = self.verify_complete(key, &pair.complete, &native, None)?;
        if self.verify_record(key, &pair.record)? != record {
            return Err(Error::Corruption("source record pair"));
        }

        let guard = target.lock()?;
        let existing = target.pair(key)?;
        if existing
            .complete
            .as_ref()
            .is_some_and(|id| id != &pair.complete)
            || existing
                .record
                .as_ref()
                .is_some_and(|id| id != &pair.record)
        {
            return Err(Error::Conflict);
        }
        if existing.complete.is_none() && existing.record.is_some() {
            return Err(Error::Corruption("record without complete ref"));
        }
        let message = encoded(&record)?;
        let mut on_blob = |event: PublicationEvent<'_>| match event {
            PublicationEvent::Boundary("git-before-blob") => progress("git-direct-before-blob"),
            PublicationEvent::Boundary("git-after-blob") => progress("git-direct-after-blob"),
            _ => Ok(()),
        };
        let tree = target.write_tree(&native, &mut on_blob)?;
        dirt_platform::durable::remove_stage(&native)?;
        if target.commit(&record, &message, &tree)? != pair.complete {
            return Err(Error::Corruption("transferred complete object ID"));
        }
        progress("git-direct-before-capture-ref")?;
        target.create_ref(key, Role::Complete, &pair.complete, &guard, || {
            progress("git-direct-capture-ref-prepared")
        })?;
        progress("git-direct-after-capture-ref")?;
        let download = stage.0.join("target");
        target.verify_complete(
            key,
            &pair.complete,
            &download,
            Some((&record, &parts.filesystem, parts.capture.as_ref())),
        )?;
        dirt_platform::durable::remove_stage(&download)?;
        progress("git-direct-verified")?;

        let marker = stage.0.join("marker");
        fs::create_dir(&marker)?;
        level2::write_record(&marker.join("meta"), &record, &message)?;
        let tree = target.write_tree(&marker, &mut |_| Ok(()))?;
        if target.commit(&record, &message, &tree)? != pair.record
            || target.verify_record(key, &pair.record)? != record
        {
            return Err(Error::Corruption("transferred record object"));
        }
        progress("git-direct-before-record-ref")?;
        target.create_ref(key, Role::Record, &pair.record, &guard, || {
            progress("git-direct-record-ref-prepared")
        })?;
        progress("git-direct-after-record-ref")?;
        if target.pair(key)?.required()? != pair {
            return Err(Error::Conflict);
        }
        Ok(pair)
    }
}

fn decode_file_path(mut bytes: &[u8]) -> Result<PathBuf, Error> {
    let mut path = Vec::with_capacity(bytes.len());
    while let Some((&first, rest)) = bytes.split_first() {
        bytes = rest;
        let byte = if first == b'%' {
            let digits = bytes
                .get(..2)
                .ok_or(Error::Protocol("invalid file URL escape"))?;
            let digits = driver::ascii(digits)?;
            bytes = &bytes[2..];
            u8::from_str_radix(digits, 16)
                .map_err(|_| Error::Protocol("invalid file URL escape"))?
        } else {
            if matches!(first, b'?' | b'#') {
                return Err(Error::Protocol("file URL has query or fragment"));
            }
            first
        };
        if byte == 0 {
            return Err(Error::Protocol("file URL has NUL"));
        }
        path.push(byte);
    }
    Ok(PathBuf::from(OsString::from_vec(path)))
}
