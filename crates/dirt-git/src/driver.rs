use std::{
    env,
    ffi::OsString,
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    os::unix::ffi::OsStringExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use crate::{Error, Oid};

pub(crate) const MINIMUM: (u32, u32) = (2, 43);

pub(crate) const DEFAULT_GIT: &str = "/usr/bin/git";

#[derive(Clone)]
pub(crate) struct Git {
    program: PathBuf,
    path: OsString,
    exec_path: PathBuf,
}

pub(crate) struct Driver {
    pub(crate) repository: PathBuf,
    pub(crate) installation: Git,
}

impl Git {
    pub(crate) fn open(program: &Path) -> Result<Self, Error> {
        if !program.is_absolute() {
            return Err(Error::RelativeGitPath(program.into()));
        }
        let program = program.canonicalize()?;
        let directory = program
            .parent()
            .ok_or(Error::Protocol("Git program directory"))?;
        let path = env::join_paths([directory, Path::new("/usr/bin"), Path::new("/bin")])
            .map_err(|_| Error::Protocol("Git program directory contains a PATH separator"))?;
        let mut git = Self {
            program,
            path,
            exec_path: PathBuf::new(),
        };
        let version = checked("version", git.command(None).arg("version").output()?)?;
        verify_version(&version)?;
        let exec_path = checked(
            "--exec-path",
            git.command(None).arg("--exec-path").output()?,
        )?;
        let exec_path = exec_path
            .strip_suffix(b"\n")
            .ok_or(Error::Protocol("Git exec path terminator"))?;
        let exec_path = PathBuf::from(OsString::from_vec(exec_path.to_vec()));
        if !exec_path.is_absolute() {
            return Err(Error::Protocol("Git exec path must be absolute"));
        }
        git.exec_path = exec_path;
        Ok(git)
    }

    pub(crate) fn program(&self) -> &Path {
        &self.program
    }

    fn command(&self, date: Option<(&str, &str)>) -> Command {
        let mut command = Command::new(&self.program);
        let (email, date) = date.unwrap_or(("dirt@dirt.invalid", "@0 +0000"));
        command
            .env_clear()
            .env("PATH", &self.path)
            .envs([
                ("HOME", "/dev/null"),
                ("XDG_CONFIG_HOME", "/dev/null"),
                ("LC_ALL", "C"),
                ("TZ", "UTC"),
                ("GIT_CONFIG_NOSYSTEM", "1"),
                ("GIT_CONFIG_GLOBAL", "/dev/null"),
                ("GIT_TERMINAL_PROMPT", "0"),
                ("GIT_NO_REPLACE_OBJECTS", "1"),
                ("GIT_GRAFT_FILE", "/dev/null"),
                ("GIT_NO_LAZY_FETCH", "1"),
                ("GIT_AUTHOR_NAME", "dirt"),
                ("GIT_COMMITTER_NAME", "dirt"),
                ("GIT_AUTHOR_EMAIL", email),
                ("GIT_COMMITTER_EMAIL", email),
                ("GIT_AUTHOR_DATE", date),
                ("GIT_COMMITTER_DATE", date),
            ])
            .stdin(Stdio::null());
        if !self.exec_path.as_os_str().is_empty() {
            command.env("GIT_EXEC_PATH", &self.exec_path);
        }
        command
    }
}

impl Driver {
    pub(crate) fn command(&self, date: Option<(&str, &str)>) -> Command {
        let mut command = self.installation.command(date);
        command
            .args([
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "core.logAllRefUpdates=false",
                "-c",
                "core.fsync=all",
                "-c",
                "core.fsyncMethod=fsync",
                "-c",
                "commit.gpgSign=false",
                "-c",
                "i18n.commitEncoding=UTF-8",
                "-c",
                "maintenance.auto=false",
                "-c",
                "gc.auto=0",
                "-c",
                "push.followTags=false",
                "-c",
                "push.gpgSign=false",
                "-c",
                "fetch.writeCommitGraph=false",
                "-c",
                "fetch.fsckObjects=true",
                "-c",
                "protocol.ext.allow=never",
                "--git-dir",
            ])
            .arg(&self.repository)
            .stdin(Stdio::null());
        command
    }

    pub(crate) fn output(&self, operation: &'static str, args: &[&str]) -> Result<Vec<u8>, Error> {
        self.run(operation, args, None, None)
    }

    pub(crate) fn run(
        &self,
        operation: &'static str,
        args: &[&str],
        input: Option<&[u8]>,
        date: Option<(&str, &str)>,
    ) -> Result<Vec<u8>, Error> {
        let mut cmd = self.command(date);
        cmd.arg(operation).args(args);
        if let Some(input) = input {
            let mut child = cmd
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()?;
            let written = child
                .stdin
                .take()
                .ok_or(Error::Protocol("Git stdin"))
                .and_then(|mut pipe| pipe.write_all(input).map_err(Error::Io));
            let output = checked(operation, child.wait_with_output()?)?;
            written?;
            return Ok(output);
        }
        checked(operation, cmd.output()?)
    }

    pub(crate) fn hash_file(&self, path: &Path) -> Result<Oid, Error> {
        let input = File::open(path)?;
        let output = self
            .command(None)
            .args(["hash-object", "-w", "--no-filters", "--stdin"])
            .stdin(input)
            .output()?;
        Oid::line(&checked("hash-object", output)?)
    }

    pub(crate) fn extract(&self, id: &Oid, target: &Path) -> Result<(), Error> {
        let actual = self
            .output("cat-file", &["-t", id.as_str()])
            .map_err(|_| Error::Corruption("missing blob"))?;
        if actual != b"blob\n" {
            return Err(Error::Corruption("unexpected blob object type"));
        }
        let mut file = File::create_new(target)?;
        let mut child = self
            .command(None)
            .args(["cat-file", "blob", id.as_str()])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let copy = child
            .stdout
            .take()
            .ok_or(Error::Protocol("Git object stdout"))
            .and_then(|pipe| sparse_copy(pipe, &mut file).map_err(Error::Io));
        let status = child.wait()?;
        copy?;
        if !status.success() {
            return Err(Error::Corruption("unreadable payload object"));
        }
        Ok(())
    }
}

fn verify_version(raw: &[u8]) -> Result<(), Error> {
    let text = std::str::from_utf8(raw).map_err(|_| Error::Protocol("Git version encoding"))?;
    let mut parts = text
        .trim_end()
        .strip_prefix("git version ")
        .ok_or(Error::Protocol("Git version"))?
        .split('.');
    let major = parts.next().and_then(|part| part.parse().ok());
    let minor = parts.next().and_then(|part| part.parse().ok());
    if matches!((major, minor), (Some(major), Some(minor)) if (major, minor) >= MINIMUM) {
        Ok(())
    } else {
        Err(Error::UnsupportedVersion(text.trim_end().to_owned()))
    }
}

pub(crate) fn checked(
    operation: &'static str,
    output: std::process::Output,
) -> Result<Vec<u8>, Error> {
    if !output.status.success() {
        // Git diagnostics may contain a transport URL or subprocess configuration.
        return Err(Error::Process(operation, output.status.code()));
    }
    Ok(output.stdout)
}

pub(crate) fn absolute(path: &Path) -> io::Result<PathBuf> {
    std::path::absolute(path)
}

pub(crate) fn ascii(bytes: &[u8]) -> Result<&str, Error> {
    if !bytes.is_ascii() {
        return Err(Error::Corruption("non-ASCII native field"));
    }
    std::str::from_utf8(bytes).map_err(|_| Error::Protocol("ASCII decoding"))
}
fn sparse_copy(mut source: impl Read, target: &mut File) -> io::Result<()> {
    let mut buffer = [0; 16 * 1024];
    let mut written = 0;
    loop {
        let count = source.read(&mut buffer)?;
        let bytes = &buffer[..count];
        if bytes.is_empty() {
            break;
        }
        if bytes.iter().all(|byte| *byte == 0) {
            target.seek(SeekFrom::Current(
                i64::try_from(count).map_err(io::Error::other)?,
            ))?;
        } else {
            target.write_all(bytes)?;
        }
        written += count as u64;
    }
    target.set_len(written)
}
