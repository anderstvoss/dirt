//! Run backups with a stable input path without changing the host mount table.

use std::{
    env,
    ffi::OsStr,
    fs, io,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use crate::{Error, ShadowedPath};

pub(crate) const TARGET: &str = "/srv";
pub(crate) const ACCOUNT: &str = "dirt";
const HOME: &str = "/nonexistent";
pub(crate) const READY: &[u8] = b"dirt-restic namespace ready\n";

const SCRIPT: &str = r#"
set -eu
stage=$1
target=$2
kind=$3
accounts=$4
shift 4
mount -i -n --bind -- "$stage" "$target"
mount -i -n --bind -- "$accounts/passwd" /etc/passwd
mount -i -n --bind -- "$accounts/group" /etc/group
cd "$target"
# Emit the marker only after namespace setup and privilege dropping succeeded.
run='printf "dirt-restic namespace ready\n"; exec "$@"'
if [ "$kind" = user ]; then
    exec setpriv --inh-caps=-all --ambient-caps=-all --bounding-set=-all \
        --no-new-privs -- /bin/sh -eu -c "$run" sh "$@"
fi
exec /bin/sh -eu -c "$run" sh "$@"
"#;

#[derive(Clone, Copy)]
pub(crate) struct Identity {
    pub(crate) uid: u32,
    pub(crate) gid: u32,
}

impl Identity {
    fn passwd(self) -> String {
        format!(
            "{ACCOUNT}:x:{}:{}:{ACCOUNT}:{HOME}:/bin/false\n",
            self.uid, self.gid
        )
    }

    fn group(self) -> String {
        format!("{ACCOUNT}:x:{}:\n", self.gid)
    }

    pub(crate) fn write_accounts(self, directory: &Path) -> io::Result<()> {
        fs::write(directory.join("passwd"), self.passwd())?;
        fs::write(directory.join("group"), self.group())
    }

    pub(crate) fn read() -> io::Result<Self> {
        let status = fs::read_to_string("/proc/self/status")?;
        let id = |label| {
            let mut fields = status
                .lines()
                .find_map(|line| line.strip_prefix(label))?
                .split_whitespace();
            let real = fields.next()?.parse().ok()?;
            let effective = fields.next()?.parse().ok()?;
            // util-linux maps the real user and group. The copied files and
            // Restic must be accessed with that same identity.
            (real == effective).then_some(real)
        };
        if let (Some(uid), Some(gid)) = (id("Uid:"), id("Gid:")) {
            Ok(Self { uid, gid })
        } else {
            Err(io::Error::other(
                "could not determine matching real and effective IDs",
            ))
        }
    }
}

// An opaque command or backend can use files indirectly. An empty mount point
// means there are no descendants to shadow even if their names are computed.
pub(crate) fn check_mount(target: &Path) -> Result<(), Error> {
    let info = fs::symlink_metadata(target).map_err(|_| Error::NamespaceUnavailable)?;
    if !info.is_dir() || target.canonicalize().as_deref().ok() != Some(target) {
        return Err(Error::NamespaceUnavailable);
    }
    if fs::read_dir(target)
        .map_err(|_| Error::NamespaceUnavailable)?
        .next()
        .transpose()
        .map_err(|_| Error::NamespaceUnavailable)?
        .is_some()
    {
        return Err(Error::Shadowed(ShadowedPath::MountContents));
    }
    Ok(())
}

pub(crate) fn check_path(target: &Path, path: &Path, resource: ShadowedPath) -> Result<(), Error> {
    // Check the supplied spelling and every existing ancestor. This includes
    // symlink aliases into the mount and paths whose leaf does not yet exist.
    if path.starts_with(target)
        || path.ancestors().any(|part| {
            part.canonicalize()
                .is_ok_and(|resolved| resolved.starts_with(target))
        })
    {
        return Err(Error::Shadowed(resource));
    }
    Ok(())
}

pub(crate) fn check_words(
    target: &Path,
    input: &OsStr,
    workdir: &Path,
    resource: ShadowedPath,
) -> Result<(), Error> {
    for word in input.as_bytes().split(|byte| {
        byte.is_ascii_whitespace()
            || matches!(
                *byte,
                b'"' | b'\'' | b';' | b':' | b'=' | b'|' | b'&' | b'(' | b')' | b'<' | b'>'
            )
    }) {
        if word.contains(&b'/') {
            let path = workdir.join(OsStr::from_bytes(word));
            check_path(target, &path, resource)?;
        }
    }
    Ok(())
}

pub(crate) struct Mount {
    pub(crate) program: PathBuf,
    pub(crate) allow_visible_identity: bool,
}

impl Default for Mount {
    fn default() -> Self {
        Self {
            program: "unshare".into(),
            allow_visible_identity: false,
        }
    }
}

impl Mount {
    pub(crate) fn allows_fallback(&self, error: &Error) -> bool {
        self.allow_visible_identity && matches!(error, Error::NamespaceUnavailable)
    }

    pub(crate) fn command(
        &self,
        stage: &Path,
        accounts: &Path,
        backup: &Command,
        identity: Identity,
    ) -> Command {
        let mut command = Command::new(&self.program);
        let kind = if identity.uid == 0 {
            "root"
        } else {
            command.args(["--user", "--map-current-user", "--keep-caps"]);
            "user"
        };
        command
            .args([
                "--mount",
                "--propagation",
                "private",
                "--",
                "/bin/sh",
                "-eu",
                "-c",
                SCRIPT,
                "sh",
            ])
            .arg(stage)
            .args([TARGET, kind])
            .arg(accounts)
            .arg(backup.get_program())
            .args(backup.get_args())
            .stdin(Stdio::null());
        for (name, value) in backup.get_envs() {
            if let Some(value) = value {
                command.env(name, value);
            } else {
                command.env_remove(name);
            }
        }
        command
            .env("USER", ACCOUNT)
            .env("LOGNAME", ACCOUNT)
            .env("HOME", HOME)
            .env("TZ", "UTC");
        // A neutral HOME may not exist. Keep a default cache outside the
        // archived staging tree, while honoring an explicit Restic cache.
        if env::var_os("RESTIC_CACHE_DIR").is_none_or(|value| !Path::new(&value).is_absolute()) {
            command.env("RESTIC_CACHE_DIR", accounts.join("cache"));
        }
        command
    }
}
