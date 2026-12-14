use std::{
    ffi::OsStr,
    os::{fd::BorrowedFd, unix::ffi::OsStrExt},
    path::Path,
};

use rustix::{
    fs::{self, XattrFlags},
    io::Errno,
};

use crate::{Attributes, Field, Limit, PlatformError, XattrRead, filesystem_error};

const READ_ATTEMPTS: usize = 5;
const INITIAL_BUFFER: usize = 256;
const MAX_BUFFER: usize = 65_536;

#[derive(Clone, Copy)]
pub(super) enum Target<'a> {
    Descriptor(BorrowedFd<'a>),
    NoFollow(&'a Path),
    Pinned(&'a Path),
}

fn initialized_read(
    mut read: impl FnMut(&mut [u8]) -> Result<usize, Errno>,
    query: impl FnOnce() -> Result<usize, Errno>,
) -> Result<Vec<u8>, Errno> {
    let mut bytes = vec![0; INITIAL_BUFFER];
    let size = match read(&mut bytes) {
        Err(Errno::RANGE) => {
            let needed = query()?.max(INITIAL_BUFFER * 2);
            if needed > MAX_BUFFER {
                return Err(Errno::TOOBIG);
            }
            bytes.resize(needed, 0);
            read(&mut bytes)?
        }
        result => result?,
    };
    bytes.truncate(size);
    Ok(bytes)
}

impl Target<'_> {
    fn list(self) -> Result<Vec<u8>, Errno> {
        match self {
            Self::Descriptor(fd) => {
                initialized_read(|list| fs::flistxattr(fd, list), || fs::flistxattr_query(fd))
            }
            Self::Pinned(path) => initialized_read(
                |list| fs::listxattr(path, list),
                || fs::listxattr_query(path),
            ),
            Self::NoFollow(path) => initialized_read(
                |list| fs::llistxattr(path, list),
                || fs::llistxattr_query(path),
            ),
        }
    }

    fn get(self, name: &[u8]) -> Result<Vec<u8>, Errno> {
        let name = OsStr::from_bytes(name);
        match self {
            Self::Descriptor(fd) => initialized_read(
                |value| fs::fgetxattr(fd, name, value),
                || fs::fgetxattr_query(fd, name),
            ),
            Self::Pinned(path) => initialized_read(
                |value| fs::getxattr(path, name, value),
                || fs::getxattr_query(path, name),
            ),
            Self::NoFollow(path) => initialized_read(
                |value| fs::lgetxattr(path, name, value),
                || fs::lgetxattr_query(path, name),
            ),
        }
    }

    pub(super) fn set(self, path: &Path, name: &[u8], value: &[u8]) -> Result<(), PlatformError> {
        let arg = OsStr::from_bytes(name);
        match self {
            Self::Descriptor(fd) => fs::fsetxattr(fd, arg, value, XattrFlags::empty()),
            Self::Pinned(path) => fs::setxattr(path, arg, value, XattrFlags::empty()),
            Self::NoFollow(path) => fs::lsetxattr(path, arg, value, XattrFlags::empty()),
        }
        .map_err(|error| filesystem_error("set", path, Field::Xattr(name.to_vec()), error))
    }

    pub(super) fn remove(self, path: &Path, name: &[u8]) -> Result<(), PlatformError> {
        let arg = OsStr::from_bytes(name);
        match self {
            Self::Descriptor(fd) => fs::fremovexattr(fd, arg),
            Self::Pinned(path) => fs::removexattr(path, arg),
            Self::NoFollow(path) => fs::lremovexattr(path, arg),
        }
        .or_else(|error| {
            if error == Errno::NODATA {
                Ok(())
            } else {
                Err(error)
            }
        })
        .map_err(|error| filesystem_error("remove", path, Field::Xattr(name.to_vec()), error))
    }
}

fn names(list: &[u8]) -> Vec<&[u8]> {
    let mut names: Vec<_> = list
        .split(|b| *b == 0)
        .filter(|name| !name.is_empty())
        .collect();
    names.sort_unstable();
    names
}

pub(super) fn read(
    target: Target<'_>,
    path: &Path,
    trusted_visible: bool,
) -> Result<XattrRead, PlatformError> {
    read_all(target, path, trusted_visible).map_err(|mut errors| {
        if errors.is_empty() {
            filesystem_error("read", path, Field::Xattrs, Errno::IO)
        } else {
            errors.remove(0)
        }
    })
}

pub(super) fn read_all(
    target: Target<'_>,
    path: &Path,
    trusted_visible: bool,
) -> Result<XattrRead, Vec<PlatformError>> {
    let mut limits = Vec::new();
    if !trusted_visible {
        limits.push(Limit::TrustedXattrsMayBeHidden);
    }
    let mut attribute = None;
    'snapshot: for _ in 0..READ_ATTEMPTS {
        let first = match target.list() {
            Ok(list) => list,
            Err(Errno::OPNOTSUPP) => {
                limits.push(Limit::XattrsUnsupported {
                    path: path.to_owned(),
                });
                return Ok(XattrRead {
                    attributes: Attributes::new(),
                    limits,
                });
            }
            Err(Errno::RANGE | Errno::INTR) => continue,
            Err(error) => return Err(vec![filesystem_error("list", path, Field::Xattrs, error)]),
        };
        let names_before = names(&first);
        let mut attributes = Attributes::new();
        let mut failures = Vec::new();
        for name in &names_before {
            match target.get(name) {
                Ok(value) => {
                    attributes.insert(name.to_vec(), value);
                }
                Err(Errno::RANGE | Errno::NODATA | Errno::INTR) => {
                    attribute = Some(name.to_vec());
                    continue 'snapshot;
                }
                Err(error) => {
                    failures.push(filesystem_error(
                        "read",
                        path,
                        Field::Xattr(name.to_vec()),
                        error,
                    ));
                }
            }
        }
        match target.list() {
            Ok(second) if names_before == names(&second) => {
                return if failures.is_empty() {
                    Ok(XattrRead { attributes, limits })
                } else {
                    Err(failures)
                };
            }
            Ok(_) | Err(Errno::RANGE | Errno::INTR) => attribute = None,
            Err(error) => return Err(vec![filesystem_error("list", path, Field::Xattrs, error)]),
        }
    }
    Err(vec![PlatformError::UnstableXattrs {
        path: path.to_owned(),
        attribute,
    }])
}

pub(in crate::linux) fn reconcile(
    target: Target<'_>,
    path: &Path,
    actual: &Attributes,
    expected: &Attributes,
    differences: &mut Vec<PlatformError>,
) {
    for name in actual.keys().filter(|name| !expected.contains_key(*name)) {
        if let Err(error) = target.remove(path, name) {
            differences.push(error);
        }
    }
    // An access ACL can remove write permission before user xattrs are set.
    // Apply it after ordinary attributes, keeping capabilities last.
    let last = [
        b"system.posix_acl_access".as_slice(),
        b"security.capability".as_slice(),
    ];
    for (name, value) in expected
        .iter()
        .filter(|(name, _)| !last.contains(&name.as_slice()))
        .chain(
            last.into_iter()
                .filter_map(|name| expected.get_key_value(name)),
        )
    {
        if actual.get(name) != Some(value)
            && let Err(error) = target.set(path, name, value)
        {
            differences.push(error);
        }
    }
}

pub(crate) fn read_xattrs(path: &Path) -> Result<XattrRead, PlatformError> {
    read(
        Target::NoFollow(super::final_entry(path)),
        path,
        super::trusted_xattrs_visible(),
    )
}

pub(crate) fn set_xattr(path: &Path, name: &[u8], value: &[u8]) -> Result<(), PlatformError> {
    Target::NoFollow(super::final_entry(path)).set(path, name, value)
}

pub(crate) fn remove_xattr(path: &Path, name: &[u8]) -> Result<(), PlatformError> {
    Target::NoFollow(super::final_entry(path)).remove(path, name)
}

pub(crate) fn read_pinned_xattrs(
    descriptor: &std::fs::File,
    path: &Path,
) -> Result<XattrRead, PlatformError> {
    read(
        Target::Pinned(&super::proc_path(descriptor)),
        path,
        super::trusted_xattrs_visible(),
    )
}
