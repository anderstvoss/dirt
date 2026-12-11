//! Restic subprocess invocations. Repository commands always use private identity.

use std::{
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

use dirt_core::manifest::Timestamp;

use crate::{
    Error, Exit, PasswordSource, SnapshotId,
    allowlist::{self, Snapshot},
    json::{self, Value},
    namespace::{self, Mount},
    scratch::Scratch,
    time,
};

pub(crate) struct Cli {
    pub(crate) program: PathBuf,
    pub(crate) location: OsString,
    pub(crate) password: PasswordSource,
    pub(crate) workdir: PathBuf,
    pub(crate) scratch: PathBuf,
    pub(crate) cache: Option<PathBuf>,
    pub(crate) mount: Mount,
    pub(crate) operation_lock: Option<std::fs::File>,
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

impl Cli {
    pub(crate) fn version(&self) -> Result<String, Error> {
        let stdout = checked(self.command().arg("version").output()?, "version")?;
        let line = std::str::from_utf8(&stdout)
            .map_err(|_| Error::Protocol("version"))?
            .trim();
        let version = line
            .strip_prefix("restic ")
            .and_then(|rest| rest.split_whitespace().next())
            .ok_or(Error::Protocol("version"))?;
        let numbers: Option<Vec<u32>> = version.split('.').map(|part| part.parse().ok()).collect();
        if !matches!(numbers.as_deref(), Some([major, minor, patch]) if (*major, *minor, *patch) >= (0, 20, 0))
        {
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
            .env_remove("RESTIC_KEY_HINT")
            .env_remove("RESTIC_HOST")
            .stdin(Stdio::null())
            .current_dir(&self.workdir);
        command
    }

    fn repo_command(&self, password: &PasswordSource) -> Command {
        let mut command = self.command();
        match &self.cache {
            Some(path) => command.env("RESTIC_CACHE_DIR", path),
            None => command.env_remove("RESTIC_CACHE_DIR").arg("--no-cache"),
        };
        command.arg("--repo").arg(&self.location);
        match password {
            PasswordSource::File(path) => command.arg("--password-file").arg(path),
            PasswordSource::Command(command_line) => {
                command.arg("--password-command").arg(command_line)
            }
        };
        command
    }

    pub(crate) fn invoke(
        &self,
        action: &'static str,
        args: impl IntoIterator<Item = impl AsRef<OsStr>>,
        password: &PasswordSource,
        stage: Option<&Path>,
    ) -> Result<Vec<u8>, Error> {
        self.invoke_at(action, args, password, stage, &namespace::host_token()?)
    }

    pub(crate) fn invoke_at(
        &self,
        action: &'static str,
        args: impl IntoIterator<Item = impl AsRef<OsStr>>,
        password: &PasswordSource,
        stage: Option<&Path>,
        host: &str,
    ) -> Result<Vec<u8>, Error> {
        let setup = Scratch::new(&self.scratch)?;
        namespace::write_accounts(&setup.0)?;
        let mut command = self.repo_command(password);
        command.arg(action).args(args);
        let mut command = self.mount.command(stage, &setup.0, &command, host)?;
        if let Some(lock) = &self.operation_lock {
            // Child processes keep the operation lock if the coordinator dies.
            // Namespace setup and the adapter never read stdin.
            command.stdin(Stdio::from(lock.try_clone()?));
        }
        let mut output = command.output().map_err(|_| Error::NamespaceUnavailable)?;
        if !output.stdout.starts_with(namespace::READY) {
            return Err(Error::NamespaceUnavailable);
        }
        output.stdout.drain(..namespace::READY.len());
        checked(output, action)
    }

    pub(crate) fn run(
        &self,
        action: &'static str,
        args: impl IntoIterator<Item = impl AsRef<OsStr>>,
    ) -> Result<Vec<u8>, Error> {
        self.invoke(action, args, &self.password, None)
    }

    pub(crate) fn check_paths(&self) -> Result<(), Error> {
        use crate::ShadowedPath;
        use std::os::unix::ffi::OsStrExt as _;
        let locator = self.location.as_bytes();
        let local = locator
            .strip_prefix(b"local:")
            .or_else(|| (!locator.contains(&b':') || locator.starts_with(b"/")).then_some(locator));
        for target in ["/data", "/meta", "/etc/passwd", "/etc/group"] {
            let target = Path::new(target);
            if let Some(local) = local {
                let repo = self.workdir.join(OsStr::from_bytes(local));
                namespace::check_path(target, &repo, ShadowedPath::Repository)?;
            }
            if let PasswordSource::File(path) = &self.password {
                namespace::check_path(target, path, ShadowedPath::Password)?;
            }
            if let Some(path) = &self.cache {
                namespace::check_path(target, path, ShadowedPath::Cache)?;
            }
        }
        Ok(())
    }

    pub(crate) fn backup_owned(
        &self,
        root: &Path,
        tags: &str,
        captured: Timestamp,
        host: &str,
    ) -> Result<SnapshotId, Error> {
        let mut timestamp = time::format(captured).ok_or(Error::UnrepresentableTime)?;
        timestamp.pop();
        timestamp.replace_range(10..11, " ");
        let args = [
            "--json", "--host", host, "--tag", tags, "--time", &timestamp, "--force", "--",
            "/data", "/meta",
        ];
        let stdout = self.invoke("backup", args, &self.password, Some(root))?;
        let id = message_id(&stdout, "summary", "snapshot_id")
            .ok_or(Error::Protocol("backup summary"))?;
        Ok(id)
    }

    pub(crate) fn promote(&self, id: &SnapshotId, tags: &str) -> Result<SnapshotId, Error> {
        let stdout = self.run("tag", ["--json", "--set", tags, id.as_str()])?;
        message_id(&stdout, "changed", "new_snapshot_id").ok_or(Error::Protocol("tag result"))
    }

    pub(crate) fn snapshots(&self, filter: &[&str]) -> Result<Vec<Snapshot>, Error> {
        let stdout = self.run(
            "snapshots",
            ["--json"].into_iter().chain(filter.iter().copied()),
        )?;
        let values = json(&stdout, "snapshot list")?;
        let Value::Array(entries) = values else {
            return Err(Error::Protocol("snapshot list"));
        };
        entries
            .into_iter()
            .map(|entry| {
                let id = entry
                    .get("id")
                    .and_then(Value::text)
                    .and_then(SnapshotId::parse)
                    .ok_or(Error::Protocol("snapshot ID"))?;
                let tags = allowlist::strings(entry.get("tags"))
                    .unwrap_or_default()
                    .into_iter()
                    .map(str::to_owned)
                    .collect();
                let host = entry
                    .get("hostname")
                    .and_then(Value::text)
                    .unwrap_or_default()
                    .to_owned();
                Ok(Snapshot { id, tags, host })
            })
            .collect()
    }

    pub(crate) fn object(&self, kind: &str, id: &SnapshotId) -> Result<Value, Error> {
        json(&self.run("cat", [kind, id.as_str()])?, "native object JSON")
    }

    pub(crate) fn dump(&self, id: &SnapshotId, path: &str) -> Result<Vec<u8>, Error> {
        self.run("dump", [id.as_str(), path])
    }

    pub(crate) fn restore_data(&self, id: &SnapshotId, root: &Path) -> Result<(), Error> {
        let args = [id.as_str(), "--exclude-xattr", "**", "--sparse", "--target"];
        self.run(
            "restore",
            args.map(OsStr::new).into_iter().chain([root.as_os_str()]),
        )?;
        Ok(())
    }

    pub(crate) fn forget(&self, id: &SnapshotId) -> Result<(), Error> {
        self.run("forget", [id.as_str()])?;
        Ok(())
    }
}

pub(crate) fn json(bytes: &[u8], label: &'static str) -> Result<Value, Error> {
    json::parse(bytes).map_err(|_| Error::Protocol(label))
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
        .filter(|message| message.get("message_type").and_then(Value::text) == Some(kind))
        .find_map(|message| {
            message
                .get(key)
                .and_then(Value::text)
                .and_then(SnapshotId::parse)
        })
}
