use std::{
    fs as std_fs, io,
    os::{fd::AsRawFd, unix::ffi::OsStrExt},
    path::{Path, PathBuf},
};

use dirt_core::manifest::{Ownership, Timestamp};
use rustix::{
    fs::{self, AtFlags, CWD, Gid, StatxFlags, Timespec, Timestamps, UTIME_OMIT, Uid},
    io::Errno,
    rand::{GetRandomFlags, getrandom},
};

use crate::{Field, PlatformError, filesystem_error};

mod copy;
pub(crate) mod source;
mod xattrs;

// A trailing slash makes Linux resolve a symlink as a directory before a
// no-follow syscall sees the final component. Name the entry directly.
fn final_entry(path: &Path) -> &Path {
    let bytes = path.as_os_str().as_bytes();
    let end = bytes
        .iter()
        .rposition(|byte| *byte != b'/')
        .map_or(bytes.len(), |index| index + 1);
    Path::new(std::ffi::OsStr::from_bytes(&bytes[..end]))
}
pub(crate) use copy::{copy_payload, copy_tree};
pub(crate) use xattrs::{read_pinned_xattrs, read_xattrs, remove_xattr, set_xattr};

pub(super) fn random_bytes(mut bytes: &mut [u8]) -> Result<(), PlatformError> {
    while !bytes.is_empty() {
        match getrandom(&mut *bytes, GetRandomFlags::empty()) {
            Ok(0) => return Err(PlatformError::Random(io::ErrorKind::UnexpectedEof.into())),
            Ok(read) => {
                bytes = bytes
                    .get_mut(read..)
                    .ok_or_else(|| PlatformError::Random(io::ErrorKind::InvalidData.into()))?;
            }
            Err(Errno::INTR) => {}
            Err(error) => return Err(PlatformError::Random(error.into())),
        }
    }
    Ok(())
}

pub(super) fn birth_time(path: &Path) -> Option<Timestamp> {
    fs::statx(
        CWD,
        final_entry(path),
        AtFlags::SYMLINK_NOFOLLOW,
        StatxFlags::BTIME,
    )
    .ok()
    .filter(|stat| stat.stx_mask & StatxFlags::BTIME.bits() != 0)
    .map(|stat| Timestamp {
        seconds: stat.stx_btime.tv_sec,
        nanoseconds: stat.stx_btime.tv_nsec,
    })
}

fn times(seconds: i64, nanoseconds: i64) -> Timestamps {
    Timestamps {
        last_access: Timespec {
            tv_sec: 0,
            tv_nsec: UTIME_OMIT,
        },
        last_modification: Timespec {
            tv_sec: seconds,
            tv_nsec: nanoseconds,
        },
    }
}

pub(super) fn set_mtime(path: &Path, mtime: Timestamp) -> Result<(), PlatformError> {
    fs::utimensat(
        CWD,
        final_entry(path),
        &times(mtime.seconds, i64::from(mtime.nanoseconds)),
        AtFlags::SYMLINK_NOFOLLOW,
    )
    .map_err(|error| filesystem_error("set", path, Field::Mtime, error))
}

fn owner_ids(path: &Path, owner: Ownership) -> Result<(Uid, Gid), PlatformError> {
    if owner.uid == u32::MAX || owner.gid == u32::MAX {
        return Err(filesystem_error(
            "set",
            path,
            Field::Ownership,
            io::Error::from(io::ErrorKind::InvalidInput),
        ));
    }
    Ok((Uid::from_raw(owner.uid), Gid::from_raw(owner.gid)))
}

pub(super) fn set_owner(path: &Path, owner: Ownership) -> Result<(), PlatformError> {
    let (uid, gid) = owner_ids(path, owner)?;
    fs::chownat(
        CWD,
        final_entry(path),
        Some(uid),
        Some(gid),
        AtFlags::SYMLINK_NOFOLLOW,
    )
    .map_err(|error| filesystem_error("set", path, Field::Ownership, error))
}

fn process_status() -> Option<String> {
    std_fs::read_to_string("/proc/self/status").ok()
}

fn effective_uid() -> Option<u32> {
    let status = process_status()?;
    status
        .lines()
        .find_map(|line| line.strip_prefix("Uid:"))?
        .split_ascii_whitespace()
        .nth(1)?
        .parse()
        .ok()
}

fn trusted_xattrs_visible() -> bool {
    const CAP_SYS_ADMIN: u64 = 1 << 21;
    let caps = process_status().and_then(|status| {
        status
            .lines()
            .find_map(|line| u64::from_str_radix(line.strip_prefix("CapEff:")?.trim(), 16).ok())
    });
    let initial_user_namespace = std_fs::read_to_string("/proc/self/uid_map")
        .is_ok_and(|map| map.split_ascii_whitespace().eq(["0", "0", "4294967295"]));
    initial_user_namespace && caps.is_some_and(|caps| caps & CAP_SYS_ADMIN != 0)
}

pub(super) fn apply_xattrs(
    path: &Path,
    expected: &crate::Attributes,
) -> Result<Vec<PlatformError>, PlatformError> {
    let actual = read_xattrs(path)?;
    let mut differences = Vec::new();
    xattrs::reconcile(
        xattrs::Target::NoFollow(final_entry(path)),
        path,
        &actual.attributes,
        expected,
        &mut differences,
    );
    Ok(differences)
}

const PIN: fs::OFlags = fs::OFlags::PATH
    .union(fs::OFlags::NOFOLLOW)
    .union(fs::OFlags::CLOEXEC);

fn proc_path(file: &impl AsRawFd) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
}

pub(super) fn set_mode(path: &Path, mode: u32) -> Result<(), PlatformError> {
    let mode_error =
        |operation, error: Errno| filesystem_error(operation, path, Field::Mode, error);
    let entry = fs::openat(CWD, final_entry(path), PIN, fs::Mode::empty())
        .map_err(|error| mode_error("pin entry", error))?;
    let stat = fs::fstat(&entry).map_err(|error| mode_error("stat pinned entry", error))?;
    if fs::FileType::from_raw_mode(stat.st_mode) == fs::FileType::Symlink {
        return Err(PlatformError::SymlinkMode {
            path: path.to_owned(),
        });
    }
    // Linux chmodat in rustix 1.1.6 rejects nonempty flags. The procfs
    // magic link resolves to the inode held by our live descriptor, even
    // if another entry has replaced the original name.
    fs::chmodat(
        CWD,
        proc_path(&entry),
        fs::Mode::from_bits_truncate(mode),
        AtFlags::empty(),
    )
    .map_err(|error| mode_error("set mode through procfs", error))
}
