use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs::{self as std_fs, File},
    io::{self, Read},
    mem::MaybeUninit,
    os::unix::ffi::OsStrExt,
    path::{Component, Path, PathBuf},
};

use dirt_core::manifest::{DeviceKind, Ownership, Timestamp, UnsupportedKind};
use rustix::{
    fs::{self, AtFlags, Dir, FileType, Mode, OFlags, StatxFlags, inotify},
    io::Errno,
};

use super::{PIN, copy, proc_path, trusted_xattrs_visible, xattrs};
use crate::{
    Field, PlatformError, XattrRead, filesystem_error,
    source::{Kind, NotificationLimit, RelativePath, Stamp},
};

const DIRECTORY: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

/// The root's parent and name are retained to check its binding throughout an attempt.
pub struct LinuxRoot {
    parent: File,
    name: std::ffi::OsString,
    initial: Stamp,
    root: Node,
    trusted_visible: bool,
    watch: RefCell<Option<File>>,
    watch_limit: std::cell::Cell<Option<NotificationLimit>>,
    pending_changes: RefCell<Option<Result<BTreeSet<RelativePath>, PlatformError>>>,
    watched: RefCell<BTreeMap<i32, BTreeSet<RelativePath>>>,
}

impl LinuxRoot {
    /// # Errors
    /// Fails if any component cannot be pinned without following symlinks.
    pub fn open(path: &Path) -> Result<Self, PlatformError> {
        Self::open_with(path, || {
            inotify::init(inotify::CreateFlags::CLOEXEC | inotify::CreateFlags::NONBLOCK)
                .map(File::from)
        })
    }

    fn open_with(
        path: &Path,
        init: impl FnOnce() -> Result<File, Errno>,
    ) -> Result<Self, PlatformError> {
        let (parent, name) = if let Some(name) = path.file_name() {
            let parent = path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            (parent, name)
        } else if matches!(path.as_os_str().as_bytes(), b"." | b"/")
            || path.components().eq([std::path::Component::CurDir])
        {
            (path, OsStr::new("."))
        } else {
            return Err(filesystem_error(
                "open root",
                path,
                Field::Entry,
                Errno::INVAL,
            ));
        };
        let parent = copy::directory(parent, PIN | OFlags::DIRECTORY)?;
        let root = Node::pin(&parent, name, PathBuf::from("."))?;
        let initial = root.stamp()?;
        if initial.kind != Kind::Directory {
            return Err(filesystem_error(
                "open root",
                path,
                Field::Entry,
                Errno::NOTDIR,
            ));
        }
        let (watch, limit) = match init() {
            Ok(watch) => (Some(watch), None),
            Err(error) => (
                None,
                Some(notification_limit(error).ok_or_else(|| {
                    filesystem_error("initialize change watch", path, Field::Entry, error)
                })?),
            ),
        };
        Ok(Self {
            parent,
            name: name.to_owned(),
            initial,
            root,
            trusted_visible: trusted_xattrs_visible(),
            watch: RefCell::new(watch),
            watch_limit: std::cell::Cell::new(limit),
            pending_changes: RefCell::default(),
            watched: RefCell::default(),
        })
    }

    /// # Errors
    /// Fails if the root can no longer be pinned or its identity has changed.
    pub fn root(&self) -> Result<Node, PlatformError> {
        let root = Node::pin(&self.parent, &self.name, PathBuf::from("."))
            .map_err(|e| disappeared(e, Path::new(".")))?;
        let current = root.stamp()?;
        if (current.device, current.inode, current.mount)
            != (self.initial.device, self.initial.inode, self.initial.mount)
        {
            return Err(PlatformError::ChangedEntry { path: root.path });
        }
        let fd = self.root.fd.try_clone().map_err(|error| {
            filesystem_error("duplicate root handle", &root.path, Field::Entry, error)
        })?;
        Ok(Node {
            fd,
            path: root.path,
        })
    }

    /// Watch a directory or multiply linked inode through its pinned handle.
    /// # Errors
    /// Fails if the kernel refuses the watch.
    pub fn watch(&self, node: &Node, stamp: &Stamp) -> Result<(), PlatformError> {
        self.watch_with(node, stamp, |file, path, mask| {
            inotify::add_watch(file, path, mask)
        })
    }

    fn watch_with(
        &self,
        node: &Node,
        stamp: &Stamp,
        add: impl FnOnce(&File, PathBuf, inotify::WatchFlags) -> Result<i32, Errno>,
    ) -> Result<(), PlatformError> {
        use inotify::WatchFlags as Flags;

        if stamp.kind != Kind::Directory && stamp.links < 2 {
            return Ok(());
        }
        let mask = Flags::MODIFY
            | Flags::ATTRIB
            | Flags::CREATE
            | Flags::DELETE
            | Flags::MOVED_FROM
            | Flags::MOVED_TO
            | Flags::DELETE_SELF
            | Flags::MOVE_SELF;
        let added = {
            let watch = self.watch.borrow();
            let Some(file) = watch.as_ref() else {
                return Ok(());
            };
            add(file, proc_path(&node.fd), mask)
        };
        let id = match added {
            Ok(id) => id,
            Err(error) => {
                let limit = notification_limit(error).ok_or_else(|| {
                    filesystem_error("register change watch", &node.path, Field::Entry, error)
                })?;
                let pending = self.changes();
                // Closing the instance releases all of its watches.
                self.watch.borrow_mut().take();
                self.watched.borrow_mut().clear();
                self.watch_limit.set(Some(limit));
                *self.pending_changes.borrow_mut() = Some(pending);
                return Ok(());
            }
        };
        let path = node
            .path
            .components()
            .filter_map(|component| match component {
                Component::Normal(name) => Some(name.as_bytes().to_vec()),
                _ => None,
            })
            .collect();
        self.watched
            .borrow_mut()
            .entry(id)
            .or_default()
            .insert(path);
        Ok(())
    }

    /// Drain pending changes. Event loss is treated as an unstable attempt.
    /// # Errors
    /// Fails on event loss, a continuously busy queue, or a read error.
    pub fn changes(&self) -> Result<BTreeSet<RelativePath>, PlatformError> {
        if let Some(pending) = self.pending_changes.borrow_mut().take() {
            return pending;
        }
        let watch = self.watch.borrow();
        let Some(watch) = watch.as_ref() else {
            return Ok(BTreeSet::new());
        };
        let mut bytes = [MaybeUninit::uninit(); 4096];
        let mut reader = inotify::Reader::new(watch, &mut bytes);
        let watched = self.watched.borrow();
        let mut changes = BTreeSet::new();
        for _ in 0..65_536 {
            let event = match reader.next() {
                Ok(event) => event,
                Err(Errno::AGAIN) => return Ok(changes),
                Err(Errno::INTR) => continue,
                Err(error) => {
                    return Err(filesystem_error(
                        "read change events",
                        Path::new("."),
                        Field::Entry,
                        error,
                    ));
                }
            };
            if event.events().contains(inotify::ReadFlags::QUEUE_OVERFLOW) {
                break;
            }
            for binding in watched.get(&event.wd()).into_iter().flatten() {
                let mut path = binding.clone();
                if let Some(name) = event.file_name() {
                    path.push(name.to_bytes().to_vec());
                }
                changes.insert(path);
            }
        }
        Err(PlatformError::CaptureWatchOverflow)
    }

    #[must_use]
    pub fn notification_limit(&self) -> Option<NotificationLimit> {
        self.watch_limit.get()
    }

    #[must_use]
    pub fn trusted_visible(&self) -> bool {
        self.trusted_visible
    }
}

fn notification_limit(error: Errno) -> Option<NotificationLimit> {
    match error {
        Errno::NOSPC => Some(NotificationLimit::NoSpace),
        Errno::MFILE => Some(NotificationLimit::FileLimit),
        Errno::NOMEM => Some(NotificationLimit::NoMemory),
        _ => None,
    }
}

/// A pinned entry. Opening an `O_PATH` handle cannot activate a device or FIFO.
pub struct Node {
    fd: File,
    path: PathBuf,
}

impl Node {
    fn pin(parent: &File, name: &OsStr, path: PathBuf) -> Result<Self, PlatformError> {
        let fd = fs::openat(parent, name, PIN, Mode::empty())
            .map(File::from)
            .map_err(|error| filesystem_error("pin", &path, Field::Entry, error))?;
        Ok(Self { fd, path })
    }

    /// # Errors
    /// Fails if the child cannot be pinned or the name is invalid.
    pub fn child(&self, name: &[u8]) -> Result<Self, PlatformError> {
        if name.is_empty()
            || matches!(name, b"." | b"..")
            || name.contains(&b'/')
            || name.contains(&0)
        {
            return Err(filesystem_error(
                "pin child",
                &self.path,
                Field::Entry,
                Errno::INVAL,
            ));
        }
        let name = OsStr::from_bytes(name);
        let path = self.path.join(name);
        Self::pin(&self.fd, name, path.clone()).map_err(|error| disappeared(error, &path))
    }

    /// # Errors
    /// Fails if mandatory metadata or the mount ID is unavailable.
    pub fn stamp(&self) -> Result<Stamp, PlatformError> {
        self.stamp_of(&self.fd, Field::Entry)
    }

    fn stamp_of(&self, fd: &File, field: Field) -> Result<Stamp, PlatformError> {
        let stat = statx(fd, StatxFlags::BASIC_STATS | StatxFlags::MNT_ID).map_err(|err| {
            filesystem_error("stat required metadata and mount", &self.path, field, err)
        })?;
        let mode = u32::from(stat.stx_mode);
        Ok(Stamp {
            device: (u64::from(stat.stx_dev_major) << 32) | u64::from(stat.stx_dev_minor),
            inode: stat.stx_ino,
            mount: stat.stx_mnt_id,
            links: u64::from(stat.stx_nlink),
            kind: match FileType::from_raw_mode(mode) {
                FileType::Directory => Kind::Directory,
                FileType::RegularFile => Kind::File,
                FileType::Symlink => Kind::Symlink,
                FileType::Fifo => Kind::Fifo,
                FileType::Socket => Kind::Special(UnsupportedKind::Socket),
                file_type @ (FileType::CharacterDevice | FileType::BlockDevice) => Kind::Device {
                    kind: if file_type == FileType::CharacterDevice {
                        DeviceKind::Character
                    } else {
                        DeviceKind::Block
                    },
                    major: stat.stx_rdev_major,
                    minor: stat.stx_rdev_minor,
                },
                FileType::Unknown => Kind::Special(UnsupportedKind::Other),
            },
            size: stat.stx_size,
            mode: mode & 0o7777,
            mtime: Timestamp {
                seconds: stat.stx_mtime.tv_sec,
                nanoseconds: stat.stx_mtime.tv_nsec,
            },
            ctime: Timestamp {
                seconds: stat.stx_ctime.tv_sec,
                nanoseconds: stat.stx_ctime.tv_nsec,
            },
            owner: Ownership {
                uid: stat.stx_uid,
                gid: stat.stx_gid,
            },
        })
    }

    /// # Errors
    /// Fails if the directory cannot be opened or enumerated.
    pub fn names(&self) -> Result<Vec<Vec<u8>>, PlatformError> {
        let entry_error = |e| filesystem_error("enumerate", &self.path, Field::Entry, e);
        let readable = fs::openat(&self.fd, ".", DIRECTORY, Mode::empty()).map_err(entry_error)?;
        let entries = Dir::new(readable).map_err(entry_error)?;
        let mut names = Vec::new();
        for entry in entries {
            let entry = entry.map_err(entry_error)?;
            let name = entry.file_name().to_bytes();
            if !matches!(name, b"." | b"..") {
                names.push(name.to_vec());
            }
        }
        names.sort_unstable();
        Ok(names)
    }

    /// # Errors
    /// Fails if the link's bytes cannot be read from its handle.
    pub fn target(&self) -> Result<Vec<u8>, PlatformError> {
        fs::readlinkat(&self.fd, "", Vec::new())
            .map(std::ffi::CString::into_bytes)
            .map_err(|e| filesystem_error("read symlink", &self.path, Field::Content, e))
    }

    /// # Errors
    /// Fails on inaccessible required xattrs on the pinned inode.
    pub fn xattrs(&self, trusted_visible: bool) -> Result<XattrRead, Vec<PlatformError>> {
        // Following the procfs magic link jumps directly to the pinned dentry.
        // A pinned symlink stays a symlink, even if its source name is replaced.
        xattrs::read_all(
            xattrs::Target::Pinned(&proc_path(&self.fd)),
            &self.path,
            trusted_visible,
        )
    }

    /// Returns the optional birth time on the pinned inode.
    #[must_use]
    pub fn birth_time(&self) -> Option<Timestamp> {
        statx(&self.fd, StatxFlags::BTIME)
            .ok()
            .map(|stat| Timestamp {
                seconds: stat.stx_btime.tv_sec,
                nanoseconds: stat.stx_btime.tv_nsec,
            })
    }

    /// # Errors
    /// Fails on an unreadable file, a changed inode, or a reader error.
    pub fn stream(
        &self,
        before: &Stamp,
        consume: &mut dyn FnMut(&mut dyn Read) -> io::Result<()>,
    ) -> Result<(), PlatformError> {
        self.read_payload(before, |file| {
            consume(file).map_err(|error| self.payload_error(error))
        })
    }

    /// Observes allocation and streams the bytes under one stamp check.
    ///
    /// # Errors
    /// Fails on an unreadable or changed inode, an extent query error other
    /// than lack of support, or a reader error.
    pub fn stream_with_data_ranges(
        &self,
        before: &Stamp,
        consume: &mut dyn FnMut(&mut dyn Read) -> io::Result<()>,
    ) -> Result<Option<Vec<std::ops::Range<u64>>>, PlatformError> {
        self.read_payload(before, |file| {
            let ranges = crate::sparse::data_ranges(file, &self.path, before.size)?;
            fs::seek(&*file, fs::SeekFrom::Start(0))
                .map_err(|error| self.payload_error(error.into()))?;
            consume(file).map_err(|error| self.payload_error(error))?;
            Ok(ranges)
        })
    }

    fn payload_error(&self, error: io::Error) -> PlatformError {
        filesystem_error("read payload", &self.path, Field::Content, error)
    }

    fn read_payload<T>(
        &self,
        before: &Stamp,
        consume: impl FnOnce(&mut File) -> Result<T, PlatformError>,
    ) -> Result<T, PlatformError> {
        if before.kind != Kind::File || self.stamp()? != *before {
            return Err(PlatformError::ChangedEntry {
                path: self.path.clone(),
            });
        }
        let mut file = fs::open(
            proc_path(&self.fd),
            OFlags::RDONLY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map(File::from)
        .map_err(|error| self.payload_error(error.into()))?;
        let check = |file: &File| {
            if self.stamp_of(file, Field::Content)? == *before {
                Ok(())
            } else {
                Err(PlatformError::ChangedEntry {
                    path: self.path.clone(),
                })
            }
        };
        check(&file)?;
        let result = consume(&mut file);
        check(&file)?;
        result
    }
}

fn statx(fd: &File, flags: StatxFlags) -> Result<fs::Statx, Errno> {
    let stat = fs::statx(
        fd,
        "",
        AtFlags::EMPTY_PATH | AtFlags::SYMLINK_NOFOLLOW,
        flags,
    )?;
    if stat.stx_mask & flags.bits() == flags.bits() {
        Ok(stat)
    } else {
        Err(Errno::OPNOTSUPP)
    }
}

fn disappeared(error: PlatformError, path: &Path) -> PlatformError {
    if matches!(&error, PlatformError::Filesystem { source, .. } if source.kind() == io::ErrorKind::NotFound)
    {
        PlatformError::ChangedEntry {
            path: path.to_owned(),
        }
    } else {
        error
    }
}

/// Private attempt storage. Drop removes only the directory created here.
#[derive(Debug)]
pub struct Stage(PathBuf);

impl Stage {
    /// # Errors
    /// Fails if the staging parent cannot be checked or is inside the source.
    pub fn check_parent(parent: &Path, source: &Node) -> Result<(), PlatformError> {
        let fd = copy::directory(parent, PIN | OFlags::DIRECTORY)?;
        copy::ensure_outside_source(&source.fd, &fd, &source.path, parent)
    }

    /// # Errors
    /// Fails if the parent cannot hold a new private directory.
    pub fn new(parent: &Path) -> Result<Self, PlatformError> {
        let fd = copy::directory(parent, PIN | OFlags::DIRECTORY)?;
        let stage_error = |e| filesystem_error("create staging", parent, Field::Content, e);
        for _ in 0..8 {
            let mut random = [0; 16];
            super::random_bytes(&mut random)?;
            let name = format!(".dirt-capture-{:032x}", u128::from_ne_bytes(random));
            match fs::mkdirat(&fd, &name, Mode::RWXU) {
                Ok(()) => return Ok(Self(parent.join(name))),
                Err(Errno::EXIST) => {}
                Err(error) => return Err(stage_error(error)),
            }
        }
        Err(stage_error(Errno::EXIST))
    }

    /// # Errors
    /// Fails if free-space information is unavailable or overflows.
    pub fn available(&self) -> io::Result<u64> {
        let stat = fs::statvfs(&self.0)?;
        stat.f_bavail
            .checked_mul(stat.f_frsize)
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidData))
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        let _ = std_fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::Lab;

    #[test]
    fn notification_resource_errors_on_init_leave_the_root_readable() {
        let lab = Lab::new();
        for (error, reason) in [
            (Errno::NOSPC, NotificationLimit::NoSpace),
            (Errno::MFILE, NotificationLimit::FileLimit),
            (Errno::NOMEM, NotificationLimit::NoMemory),
        ] {
            let root = LinuxRoot::open_with(&lab.0, || Err(error)).unwrap();
            assert_eq!(root.notification_limit(), Some(reason));
            assert!(root.root().unwrap().names().unwrap().is_empty());
            assert!(root.changes().unwrap().is_empty());
        }
        assert!(matches!(
            LinuxRoot::open_with(&lab.0, || Err(Errno::ACCESS)),
            Err(PlatformError::Filesystem { .. })
        ));
    }

    #[test]
    fn watch_exhaustion_releases_the_instance_and_retains_pending_changes() {
        let lab = Lab::new();
        let root = LinuxRoot::open(&lab.0).unwrap();
        let node = root.root().unwrap();
        let stamp = node.stamp().unwrap();
        root.watch(&node, &stamp).unwrap();
        if root.notification_limit().is_some() {
            // The environment itself has no available watches.
            return;
        }
        std_fs::write(lab.0.join("fixture"), b"fixture").unwrap();
        assert!(matches!(
            root.watch_with(&node, &stamp, |_, _, _| Err(Errno::ACCESS)),
            Err(PlatformError::Filesystem { .. })
        ));
        root.watch_with(&node, &stamp, |_, _, _| Err(Errno::NOSPC))
            .unwrap();
        assert_eq!(root.notification_limit(), Some(NotificationLimit::NoSpace));
        assert!(root.watch.borrow().is_none());
        assert!(root.watched.borrow().is_empty());
        assert!(root.changes().unwrap().contains(&vec![b"fixture".to_vec()]));
    }
}
