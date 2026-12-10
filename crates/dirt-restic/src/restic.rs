use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

use crate::{Error, Exit, PasswordSource, SnapshotId, json};

pub(crate) struct Cli {
    pub(crate) program: PathBuf,
    pub(crate) location: OsString,
    pub(crate) password: PasswordSource,
    pub(crate) workdir: PathBuf,
}

pub(crate) struct Snapshot {
    pub(crate) id: SnapshotId,
    pub(crate) tags: Vec<String>,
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
        let mut command = self.command();
        command.arg("--repo").arg(&self.location);
        match &self.password {
            PasswordSource::File(path) => command.arg("--password-file").arg(path),
            PasswordSource::Command(command_line) => {
                command.arg("--password-command").arg(command_line)
            }
        };
        command
    }

    pub(crate) fn backup(
        &self,
        root: &Path,
        tag: &str,
        has_data: bool,
    ) -> Result<SnapshotId, Error> {
        let mut command = self.repo_command();
        command.current_dir(root).args([
            "backup", "--json", "--force", "--host", "dirt", "--tag", tag, "--",
        ]);
        if has_data {
            command.arg("data");
        }
        let stdout = checked(command.arg("meta").output()?, "backup")?;
        message_id(&stdout, "summary", "snapshot_id").ok_or(Error::Protocol("backup summary"))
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
        value
            .array()
            .ok_or(Error::Protocol("snapshot list"))?
            .iter()
            .map(|entry| {
                let id = entry
                    .get("id")
                    .and_then(json::Value::text)
                    .and_then(SnapshotId::parse)
                    .ok_or(Error::Protocol("snapshot ID"))?;
                let tags = match entry.get("tags") {
                    Some(field) => field.array().map_or_else(Vec::new, |tags| {
                        tags.iter()
                            .filter_map(json::Value::text)
                            .map(str::to_owned)
                            .collect()
                    }),
                    None => Vec::new(),
                };
                Ok(Snapshot { id, tags })
            })
            .collect()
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
                .args(["restore", id.as_str(), "--include", "/data", "--target"])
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
