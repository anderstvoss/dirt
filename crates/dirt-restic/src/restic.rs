use std::{
    ffi::{OsStr, OsString},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

use dirt_core::manifest::Ownership;

use crate::{
    Error, Exit, PasswordSource, ShadowedPath, SnapshotId,
    acquire::Scratch,
    json,
    namespace::{self, Identity, Mount},
};

pub(crate) struct Cli {
    pub(crate) program: PathBuf,
    pub(crate) location: OsString,
    pub(crate) password: PasswordSource,
    pub(crate) workdir: PathBuf,
    pub(crate) cache: Option<PathBuf>,
    pub(crate) mount: Mount,
}

pub(crate) fn resolve_cache_dir(
    restic: Option<&OsStr>,
    xdg: Option<&OsStr>,
    home: Option<&OsStr>,
) -> Option<PathBuf> {
    let absolute =
        |value: Option<&OsStr>| value.map(PathBuf::from).filter(|path| path.is_absolute());
    absolute(restic)
        .or_else(|| absolute(xdg).map(|path| path.join("restic")))
        .or_else(|| absolute(home).map(|path| path.join(".cache/restic")))
}

pub(crate) struct Snapshot {
    pub(crate) id: SnapshotId,
    pub(crate) tags: Vec<String>,
    metadata: json::Value,
}

impl Snapshot {
    pub(crate) fn from_metadata(metadata: json::Value) -> Result<Self, Error> {
        let id = metadata
            .get("id")
            .and_then(json::Value::text)
            .and_then(SnapshotId::parse)
            .ok_or(Error::Protocol("snapshot ID"))?;
        let tags = metadata
            .get("tags")
            .and_then(json::Value::array)
            .map_or_else(Vec::new, |tags| {
                tags.iter()
                    .filter_map(json::Value::text)
                    .map(str::to_owned)
                    .collect()
            });
        Ok(Self { id, tags, metadata })
    }

    pub(crate) fn verify_backup_metadata(
        &self,
        expected_path: &Path,
        identity: Identity,
        private: bool,
    ) -> Result<(), Error> {
        let path_matches = self
            .metadata
            .get("paths")
            .and_then(json::Value::array)
            .is_some_and(|paths| match paths {
                [path] => path
                    .text()
                    .is_some_and(|path| Path::new(path).as_os_str() == expected_path.as_os_str()),
                _ => false,
            });
        if !path_matches {
            return Err(Error::SnapshotPaths(self.id.clone()));
        }
        let field = |key| self.metadata.get(key).and_then(json::Value::text);
        let id_matches = |key, expected| {
            // Restic omits numeric zero fields.
            self.metadata
                .get(key)
                .map_or(expected == 0, |value| value.unsigned() == Some(expected))
        };
        let excludes_empty = self
            .metadata
            .get("excludes")
            .is_none_or(|value| value.array().is_some_and(<[json::Value]>::is_empty));
        let summary = self.metadata.get("summary");
        let summary_time = |key| {
            summary
                .and_then(|value| value.get(key))
                .and_then(json::Value::text)
        };
        let utc = |value: Option<&str>| value.is_some_and(|value| value.ends_with('Z'));
        let utc_times = utc(field("time"))
            && utc(summary_time("backup_start"))
            && utc(summary_time("backup_end"));
        if field("hostname") != Some(namespace::ACCOUNT)
            || !excludes_empty
            || !id_matches("uid", identity.uid)
            || !id_matches("gid", identity.gid)
            || !utc_times
            || (private && field("username") != Some(namespace::ACCOUNT))
        {
            return Err(Error::SnapshotMetadata(self.id.clone()));
        }
        Ok(())
    }
}

impl Cli {
    pub(crate) fn version(&self) -> Result<String, Error> {
        let output = self.command().arg("version").output()?;
        let stdout = checked(output, "version")?;
        let line = std::str::from_utf8(&stdout)
            .map_err(|_| Error::Protocol("version"))?
            .trim();
        let version = line
            .strip_prefix("restic ")
            .and_then(|rest| rest.split_whitespace().next())
            .ok_or(Error::Protocol("version"))?;
        let mut parts = version.split('.');
        let numbers = (|| {
            Some((
                parts.next()?.parse::<u32>().ok()?,
                parts.next()?.parse::<u32>().ok()?,
                parts.next()?.parse::<u32>().ok()?,
            ))
        })();
        if numbers.is_none_or(|numbers| numbers < (0, 20, 0)) || parts.next().is_some() {
            return Err(Error::UnsupportedVersion(version.to_owned()));
        }
        Ok(line.to_owned())
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.program);
        command
            .env_remove("RESTIC_PASSWORD")
            .env_remove("RESTIC_PASSWORD_FILE")
            .env_remove("RESTIC_PASSWORD_COMMAND")
            .env_remove("RESTIC_REPOSITORY_FILE")
            .env_remove("RESTIC_HOST")
            .stdin(Stdio::null())
            .current_dir(&self.workdir);
        command
    }

    fn repo_command(&self) -> Command {
        self.repo_command_with_cache(self.cache.as_deref())
    }

    fn repo_command_with_cache(&self, cache: Option<&Path>) -> Command {
        let mut command = self.command();
        match cache {
            Some(path) => command.env("RESTIC_CACHE_DIR", path),
            None => command.env_remove("RESTIC_CACHE_DIR").arg("--no-cache"),
        };
        command.arg("--repo").arg(&self.location);
        match &self.password {
            PasswordSource::File(path) => command.arg("--password-file").arg(path),
            PasswordSource::Command(command_line) => {
                command.arg("--password-command").arg(command_line)
            }
        };
        command
    }

    pub(crate) fn check_shadowed(&self, stage: &Path, target: &Path) -> Result<(), Error> {
        use ShadowedPath::{Password, Program, Repository, Scratch, WorkingDirectory};
        let location = self.location.as_bytes();
        if let Some(local) = location.strip_prefix(b"local:").or_else(|| {
            (!location.contains(&b':') || location.starts_with(b"/")).then_some(location)
        }) {
            namespace::check_path(
                target,
                &self.workdir.join(OsStr::from_bytes(local)),
                Repository,
            )?;
        }
        match &self.password {
            PasswordSource::File(path) => namespace::check_path(target, path, Password)?,
            PasswordSource::Command(command) => {
                namespace::check_words(target, command, &self.workdir, Password)?;
            }
        }
        if let Some(cache) = &self.cache {
            namespace::check_path(target, cache, ShadowedPath::Cache)?;
        }
        namespace::check_path(target, stage, Scratch)?;
        namespace::check_path(target, &self.program, Program)?;
        namespace::check_path(target, &self.workdir, WorkingDirectory)
    }

    pub(crate) fn check_backup_paths(&self, stage: &Path) -> Result<(), Error> {
        for target in [namespace::TARGET, "/etc/passwd", "/etc/group"] {
            self.check_shadowed(stage, Path::new(target))?;
        }
        Ok(())
    }

    pub(crate) fn backup(
        &self,
        root: &Path,
        tag: &str,
        identity: Identity,
    ) -> Result<SnapshotId, Error> {
        let target = Path::new(namespace::TARGET);
        self.check_backup_paths(root)?;
        if let Some(cache) = &self.cache {
            namespace::check_path(root, cache, ShadowedPath::Cache)?;
        }
        let parent = root
            .parent()
            .ok_or(Error::Protocol("backup staging parent"))?;
        let scratch = Scratch::new(parent)?;
        let scratch_cache = scratch.0.join("cache");
        let cache = self.cache.as_deref().unwrap_or(&scratch_cache);
        let mut command = self.repo_command_with_cache(Some(cache));
        command.current_dir(root).args([
            "backup",
            "--json",
            "--force",
            "--host",
            namespace::ACCOUNT,
            "--tag",
            tag,
            "--",
            ".",
        ]);
        let private = namespace::check_mount(target).and_then(|()| {
            identity.write_accounts(&scratch.0)?;
            let mut output = self
                .mount
                .command(root, &scratch.0, &command, identity)
                .output()
                .map_err(|_| Error::NamespaceUnavailable)?;
            if !output.stdout.starts_with(namespace::READY) {
                return Err(Error::NamespaceUnavailable);
            }
            output.stdout.drain(..namespace::READY.len());
            Ok(output)
        });
        let (output, expected_path, private) = match private {
            Ok(output) => (output, target, true),
            Err(error) if self.mount.allows_fallback(&error) => {
                (command.env("TZ", "UTC").output()?, root, false)
            }
            Err(error) => return Err(error),
        };
        let stdout = checked(output, "backup")?;
        let id = message_id(&stdout, "summary", "snapshot_id")
            .ok_or(Error::Protocol("backup summary"))?;
        let snapshot = self
            .snapshots(&[id.as_str()])?
            .into_iter()
            .find(|snapshot| snapshot.id == id)
            .ok_or_else(|| Error::SnapshotMetadata(id.clone()))?;
        snapshot.verify_backup_metadata(expected_path, identity, private)?;
        Ok(id)
    }

    pub(crate) fn owners(&self, id: &SnapshotId) -> Result<Vec<(String, u64, Ownership)>, Error> {
        let stdout = checked(
            self.repo_command()
                .args(["ls", "--json", "--recursive", id.as_str(), "/data"])
                .output()?,
            "ls",
        )?;
        let mut entries = Vec::new();
        for line in stdout
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
        {
            let node = json::parse(line).map_err(|_| Error::Protocol("listing JSON"))?;
            if node.get("message_type").and_then(json::Value::text) != Some("node") {
                continue;
            }
            let field = |key| node.get(key).ok_or(Error::Protocol("listing field"));
            let numeric_error = || Error::Protocol("listing ownership or inode");
            let path = field("path")?
                .text()
                .ok_or(Error::Protocol("listing path"))?;
            if path == "/data" {
                continue;
            }
            let inode = field("inode")?.unsigned().ok_or_else(numeric_error)?;
            let uid = field("uid")?.unsigned().ok_or_else(numeric_error)?;
            let gid = field("gid")?.unsigned().ok_or_else(numeric_error)?;
            entries.push((path.to_owned(), inode, Ownership { uid, gid }));
        }
        Ok(entries)
    }

    pub(crate) fn promote(&self, id: &SnapshotId, tags: &str) -> Result<SnapshotId, Error> {
        let stdout = checked(
            self.repo_command()
                .args(["tag", "--json", "--set", tags, id.as_str()])
                .output()?,
            "tag",
        )?;
        message_id(&stdout, "changed", "new_snapshot_id").ok_or(Error::Protocol("tag result"))
    }

    pub(crate) fn snapshots(&self, filter: &[&str]) -> Result<Vec<Snapshot>, Error> {
        let stdout = checked(
            self.repo_command()
                .args(["snapshots", "--json"])
                .args(filter)
                .output()?,
            "snapshots",
        )?;
        let value = json::parse(&stdout).map_err(|_| Error::Protocol("snapshots JSON"))?;
        let json::Value::Array(entries) = value else {
            return Err(Error::Protocol("snapshot list"));
        };
        entries.into_iter().map(Snapshot::from_metadata).collect()
    }

    pub(crate) fn dump(&self, id: &SnapshotId, path: &str) -> Result<Vec<u8>, Error> {
        checked(
            self.repo_command()
                .args(["dump", id.as_str(), path])
                .output()?,
            "dump",
        )
    }

    pub(crate) fn restore_data(&self, id: &SnapshotId, root: &Path) -> Result<(), Error> {
        checked(
            self.repo_command()
                .args([
                    "restore",
                    id.as_str(),
                    "--include",
                    "/data",
                    "--exclude-xattr",
                    "**",
                    "--sparse",
                    "--target",
                ])
                .arg(root)
                .output()?,
            "restore",
        )?;
        Ok(())
    }

    pub(crate) fn forget(&self, id: &SnapshotId) -> Result<(), Error> {
        checked(
            self.repo_command().args(["forget", id.as_str()]).output()?,
            "forget",
        )?;
        Ok(())
    }
}

fn checked(output: Output, command: &'static str) -> Result<Vec<u8>, Error> {
    if output.status.success() {
        return Ok(output.stdout);
    }
    let snapshot = if command == "backup" {
        message_id(&output.stdout, "summary", "snapshot_id")
    } else {
        None
    };
    Err(Error::Restic {
        command,
        exit: Exit::from_code(output.status.code()),
        snapshot,
    })
}

pub(crate) fn message_id(stdout: &[u8], kind: &str, key: &str) -> Option<SnapshotId> {
    stdout
        .split(|byte| *byte == b'\n')
        .filter_map(|line| json::parse(line).ok())
        .filter(|message| message.get("message_type").and_then(json::Value::text) == Some(kind))
        .find_map(|message| {
            message
                .get(key)
                .and_then(json::Value::text)
                .and_then(SnapshotId::parse)
        })
}
