//! Isolate Restic's account lookup, lock hostname and backup paths.

use std::{
    ffi::OsStr,
    fmt::Write as _,
    fs, io,
    path::Path,
    path::PathBuf,
    process::{Command, Stdio},
};

use crate::{Error, ShadowedPath};

pub(crate) const ACCOUNT: &str = "dirt";
pub(crate) const READY: &[u8] = b"dirt-restic namespace ready\n";

const SCRIPT: &str = r#"
set -eu
setup=$1
stage=$2
kind=$3
lock_host=$4
workdir=$5
shift 5
hostname "$lock_host"
# Never follow account database links when replacing their mounts.
for name in passwd group; do
    test -f "/etc/$name" && test ! -L "/etc/$name" || exit 1
done
if [ -n "$stage" ]; then
    jail=$setup/root
    mkdir "$jail"
    # Mirror the host's absolute paths for the binary, repository, and helpers.
    # Mount into a private root so /data and /meta need no host mountpoints.
    for entry in /* /.[!.]* /..?*; do
        name=${entry#/}
        case "$name" in data|meta) continue;; esac
        if [ -L "$entry" ]; then
            cp -P -- "$entry" "$jail/$name"
        elif [ -d "$entry" ]; then
            mkdir "$jail/$name"
            mount -i -n --rbind -- "$entry" "$jail/$name"
        elif [ -f "$entry" ]; then
            touch "$jail/$name"
            mount -i -n --bind -- "$entry" "$jail/$name"
        fi
    done
    mkdir "$jail/data" "$jail/meta"
    for name in data meta; do
        mount -i -n --bind -- "$stage/$name" "$jail/$name"
    done
else
    jail=
fi
for name in passwd group; do
    mount -i -n --bind -- "$setup/$name" "$jail/etc/$name"
done

# Emit the marker after setup, chroot and privilege dropping. stdout beyond
# it belongs verbatim to Restic (including binary tree data).
run='cd -- "$1"; shift; printf "dirt-restic namespace ready\n"; exec "$@"'
if [ "$kind" = user ]; then
    set -- setpriv --inh-caps=-all --ambient-caps=-all --bounding-set=-all \
        --no-new-privs -- /bin/sh -eu -c "$run" sh "$workdir" "$@"
else
    set -- /bin/sh -eu -c "$run" sh "$workdir" "$@"
fi
if [ -n "$jail" ]; then
    exec chroot "$jail" "$@"
fi
exec "$@"
"#;

pub(crate) fn host_token() -> Result<String, Error> {
    let mut bytes = [0; 16];
    dirt_platform::random_bytes(&mut bytes)?;
    let mut host = String::from("dirt-");
    for byte in bytes {
        write!(host, "{byte:02x}").map_err(io::Error::other)?;
    }
    Ok(host)
}

pub(crate) fn valid_host(host: &str) -> bool {
    host.strip_prefix("dirt-").is_some_and(|token| {
        token.len() == 32
            && token
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    })
}

pub(crate) fn write_accounts(directory: &Path) -> io::Result<()> {
    fs::write(
        directory.join("passwd"),
        "dirt:x:0:0:dirt:/nonexistent:/bin/false\n",
    )?;
    fs::write(directory.join("group"), "dirt:x:0:\n")
}

pub(crate) fn check_path(target: &Path, path: &Path, resource: ShadowedPath) -> Result<(), Error> {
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

#[derive(Clone)]
pub(crate) struct Mount {
    pub(crate) program: PathBuf,
}

impl Default for Mount {
    fn default() -> Self {
        Self {
            program: "unshare".into(),
        }
    }
}

impl Mount {
    pub(crate) fn command(
        &self,
        stage: Option<&Path>,
        setup: &Path,
        restic: &Command,
        host: &str,
    ) -> Result<Command, Error> {
        use std::os::unix::fs::MetadataExt as _;
        let uid = fs::metadata("/proc/self")?.uid();
        let mut command = Command::new(&self.program);
        let kind = if uid == 0 {
            "root"
        } else {
            command.args(["--user", "--map-root-user"]);
            "user"
        };
        command
            .args([
                "--mount",
                "--uts",
                "--propagation",
                "private",
                "--",
                "/bin/sh",
                "-eu",
                "-c",
                SCRIPT,
                "sh",
            ])
            .arg(setup)
            .arg(stage.map_or(OsStr::new(""), Path::as_os_str))
            .arg(kind)
            .arg(host)
            .arg(restic.get_current_dir().unwrap_or(Path::new("/")))
            .arg(restic.get_program())
            .args(restic.get_args())
            .stdin(Stdio::null());
        for (name, value) in restic.get_envs() {
            if let Some(value) = value {
                command.env(name, value);
            } else {
                command.env_remove(name);
            }
        }
        // Debian omits sbin for unprivileged shells, where chroot can live.
        let path = std::env::var_os("PATH").unwrap_or_default();
        let path = std::env::join_paths(
            [PathBuf::from("/usr/sbin"), PathBuf::from("/sbin")]
                .into_iter()
                .chain(std::env::split_paths(&path)),
        )
        .map_err(io::Error::other)?;
        command
            .env("PATH", path)
            .env("USER", ACCOUNT)
            .env("LOGNAME", ACCOUNT)
            .env("HOME", "/nonexistent")
            .env("TZ", "UTC");
        Ok(command)
    }
}
