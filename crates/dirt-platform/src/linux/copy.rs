use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs::File,
    io,
    os::{fd::AsFd, unix::ffi::OsStrExt},
    path::{Component, Path, PathBuf},
};

use dirt_core::manifest::Ownership;
use rustix::{
    fs::{self, AtFlags, CWD, Dir, FileType, Mode, OFlags, SeekFrom, Stat},
    io::Errno,
};

use super::{
    PIN, effective_uid, owner_ids, proc_path, times, trusted_xattrs_visible,
    xattrs::{self, Target},
};
use crate::{CopyReport, Field, PlatformError, filesystem_error};

const DIRECTORY: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

pub(super) fn directory(path: &Path, flags: OFlags) -> Result<File, PlatformError> {
    let mut descriptor = None;
    for component in path.components() {
        let name = match component {
            Component::RootDir => OsStr::new("/"),
            Component::CurDir => OsStr::new("."),
            Component::Normal(name) => name,
            _ => {
                return Err(filesystem_error(
                    "open directory",
                    path,
                    Field::Entry,
                    io::Error::from(io::ErrorKind::InvalidInput),
                ));
            }
        };
        let opened = match &descriptor {
            Some(parent) => fs::openat(parent, name, flags, Mode::empty()),
            None => fs::openat(CWD, name, flags, Mode::empty()),
        };
        descriptor = Some(File::from(opened.map_err(|error| {
            filesystem_error("open directory", path, Field::Entry, error)
        })?));
    }
    descriptor.ok_or_else(|| {
        filesystem_error(
            "open directory",
            path,
            Field::Entry,
            io::Error::from(io::ErrorKind::InvalidInput),
        )
    })
}

fn stat(file: &File, path: &Path) -> Result<Stat, PlatformError> {
    fs::fstat(file).map_err(|error| filesystem_error("stat", path, Field::Entry, error))
}

fn unchanged(before: &Stat, after: &Stat, path: &Path) -> Result<(), PlatformError> {
    if before.st_dev != after.st_dev
        || before.st_ino != after.st_ino
        || before.st_ctime != after.st_ctime
        || before.st_ctime_nsec != after.st_ctime_nsec
        || before.st_mtime != after.st_mtime
        || before.st_mtime_nsec != after.st_mtime_nsec
        || before.st_size != after.st_size
        || before.st_mode != after.st_mode
    {
        return Err(PlatformError::ChangedEntry {
            path: path.to_owned(),
        });
    }
    Ok(())
}

struct Copier {
    report: CopyReport,
    links: BTreeMap<(u64, u64), PathBuf>,
    destination_root: File,
    trusted_visible: bool,
    unprivileged: bool,
}

struct Frame {
    source: File,
    destination: File,
    entries: Dir,
    before: Stat,
    relative: PathBuf,
}

impl Frame {
    fn new(
        source: File,
        destination: File,
        relative: PathBuf,
        path: &Path,
    ) -> Result<Self, PlatformError> {
        let before = stat(&source, path)?;
        let entries = Dir::read_from(&source)
            .map_err(|error| filesystem_error("enumerate", path, Field::Entry, error))?;
        Ok(Self {
            source,
            destination,
            entries,
            before,
            relative,
        })
    }
}

pub(crate) fn copy_tree(source: &Path, destination: &Path) -> Result<CopyReport, PlatformError> {
    let source_dir = directory(source, DIRECTORY)?;
    let parent = destination
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let name = destination.file_name().ok_or_else(|| {
        filesystem_error(
            "create directory",
            destination,
            Field::Entry,
            io::Error::from(io::ErrorKind::InvalidInput),
        )
    })?;
    let parent = directory(parent, DIRECTORY)?;
    ensure_outside_source(&source_dir, &parent, source, destination)?;
    let destination_dir = create_directory(&parent, name, destination)?;
    let destination_root = destination_dir.try_clone().map_err(|error| {
        filesystem_error(
            "duplicate directory descriptor",
            destination,
            Field::Entry,
            error,
        )
    })?;
    let mut copier = Copier {
        destination_root,
        report: CopyReport::default(),
        links: BTreeMap::new(),
        trusted_visible: trusted_xattrs_visible(),
        unprivileged: effective_uid().is_some_and(|uid| uid != 0),
    };
    let mut frames = vec![Frame::new(
        source_dir,
        destination_dir,
        PathBuf::new(),
        source,
    )?];
    while let Some(frame) = frames.last_mut() {
        let src_path = source.join(&frame.relative);
        let dest_path = destination.join(&frame.relative);
        if let Some(entry) = frame.entries.next() {
            let entry = entry
                .map_err(|error| filesystem_error("enumerate", &src_path, Field::Entry, error))?;
            let name = OsStr::from_bytes(entry.file_name().to_bytes());
            if name == "." || name == ".." {
                continue;
            }
            if let Some(child) = copier.copy_entry(frame, name, source, destination)? {
                frames.push(child);
            }
        } else {
            copier.fd_metadata(
                &frame.source,
                &frame.destination,
                &frame.before,
                &src_path,
                &dest_path,
            )?;
            unchanged(&frame.before, &stat(&frame.source, &src_path)?, &src_path)?;
            frames.pop();
        }
    }
    Ok(copier.report)
}

pub(super) fn ensure_outside_source(
    source: &File,
    parent: &File,
    source_path: &Path,
    destination: &Path,
) -> Result<(), PlatformError> {
    let origin = stat(source, source_path)?;
    let mut directory = parent.try_clone().map_err(|error| {
        filesystem_error(
            "duplicate parent descriptor",
            destination,
            Field::Entry,
            error,
        )
    })?;
    loop {
        let current = stat(&directory, destination)?;
        if (current.st_dev, current.st_ino) == (origin.st_dev, origin.st_ino) {
            return Err(filesystem_error(
                "create inside source",
                destination,
                Field::Entry,
                io::Error::from(io::ErrorKind::InvalidInput),
            ));
        }
        let parent = fs::openat(&directory, "..", PIN | OFlags::DIRECTORY, Mode::empty())
            .map(File::from)
            .map_err(|error| filesystem_error("open ancestor", destination, Field::Entry, error))?;
        let above = stat(&parent, destination)?;
        if (current.st_dev, current.st_ino) == (above.st_dev, above.st_ino) {
            return Ok(());
        }
        directory = parent;
    }
}

fn create_directory(parent: &File, name: &OsStr, path: &Path) -> Result<File, PlatformError> {
    fs::mkdirat(parent, name, Mode::RWXU)
        .and_then(|()| fs::openat(parent, name, DIRECTORY, Mode::empty()))
        .map(File::from)
        .map_err(|error| filesystem_error("create directory", path, Field::Entry, error))
}

struct Entry<'a> {
    parent: &'a Frame,
    name: &'a OsStr,
    source: PathBuf,
    destination: PathBuf,
}

impl Copier {
    fn copy_entry(
        &mut self,
        parent: &Frame,
        name: &OsStr,
        source: &Path,
        destination: &Path,
    ) -> Result<Option<Frame>, PlatformError> {
        let relative = parent.relative.join(name);
        let entry = Entry {
            parent,
            name,
            source: source.join(&relative),
            destination: destination.join(&relative),
        };
        // Pin without activating a device, opening a FIFO or following a symlink.
        let pinned = fs::openat(&parent.source, name, PIN, Mode::empty())
            .map(File::from)
            .map_err(|error| filesystem_error("pin entry", &entry.source, Field::Entry, error))?;
        let before = stat(&pinned, &entry.source)?;
        let kind = FileType::from_raw_mode(before.st_mode);
        if kind == FileType::Directory {
            let directory = fs::openat(&pinned, ".", DIRECTORY, Mode::empty())
                .map(File::from)
                .map_err(|error| {
                    filesystem_error("open directory", &entry.source, Field::Entry, error)
                })?;
            let destination = create_directory(&parent.destination, name, &entry.destination)?;
            return Frame::new(directory, destination, relative, &entry.source).map(Some);
        }
        if !matches!(kind, FileType::RegularFile | FileType::Symlink) {
            return Err(PlatformError::SpecialFile { path: entry.source });
        }
        let inode = (before.st_dev, before.st_ino);
        if let Some(prior) = self.links.get(&inode) {
            self.link(&entry, prior)?;
        } else {
            match kind {
                FileType::RegularFile => self.copy_file(&entry, &pinned, &before)?,
                FileType::Symlink => self.copy_symlink(&entry, &pinned, &before)?,
                _ => return Err(PlatformError::SpecialFile { path: entry.source }),
            }
            if before.st_nlink > 1 {
                self.links.insert(inode, relative);
            }
        }
        check_entry(&entry, &before)?;
        Ok(None)
    }

    fn link(&self, entry: &Entry<'_>, prior: &Path) -> Result<(), PlatformError> {
        let mut parent = self.destination_root.try_clone().map_err(|error| {
            filesystem_error(
                "open hardlink parent",
                &entry.destination,
                Field::Hardlinks,
                error,
            )
        })?;
        if let Some(directory) = prior.parent() {
            for part in directory {
                // The destination is private. O_PATH works even when the
                // completed directory's mode denies opening it for reading.
                parent = fs::openat(&parent, part, PIN | OFlags::DIRECTORY, Mode::empty())
                    .map(File::from)
                    .map_err(|error| {
                        filesystem_error(
                            "open hardlink parent",
                            &entry.destination,
                            Field::Hardlinks,
                            error,
                        )
                    })?;
            }
        }
        let name = prior
            .file_name()
            .ok_or_else(|| PlatformError::ChangedEntry {
                path: entry.destination.clone(),
            })?;
        fs::linkat(
            &parent,
            name,
            &entry.parent.destination,
            entry.name,
            AtFlags::empty(),
        )
        .map_err(|error| filesystem_error("link", &entry.destination, Field::Hardlinks, error))
    }

    fn copy_file(
        &mut self,
        entry: &Entry<'_>,
        pinned: &File,
        before: &Stat,
    ) -> Result<(), PlatformError> {
        // Reopen the pinned regular inode through procfs. A second openat by
        // name could activate a device swapped in after the O_PATH open.
        let mut source = fs::open(
            proc_path(pinned),
            OFlags::RDONLY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map(File::from)
        .map_err(|error| filesystem_error("read", &entry.source, Field::Content, error))?;
        let mut destination = fs::openat(
            &entry.parent.destination,
            entry.name,
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )
        .map(File::from)
        .map_err(|error| filesystem_error("create", &entry.destination, Field::Content, error))?;
        if fs::ioctl_ficlone(&destination, &source).is_err() {
            copy_extents(
                &mut source,
                &mut destination,
                before,
                &entry.source,
                &entry.destination,
            )?;
        }
        self.fd_metadata(
            &source,
            &destination,
            before,
            &entry.source,
            &entry.destination,
        )
    }

    fn copy_symlink(
        &mut self,
        entry: &Entry<'_>,
        pinned: &File,
        before: &Stat,
    ) -> Result<(), PlatformError> {
        let link = fs::readlinkat(pinned, "", Vec::new())
            .map_err(|error| filesystem_error("read link", &entry.source, Field::Content, error))?;
        let parent = &entry.parent.destination;
        fs::symlinkat(link.as_c_str(), parent, entry.name).map_err(|error| {
            filesystem_error("create symlink", &entry.destination, Field::Entry, error)
        })?;
        let (uid, gid) = owner_ids(&entry.destination, owner(before))?;
        self.ownership(
            fs::chownat(
                parent,
                entry.name,
                Some(uid),
                Some(gid),
                AtFlags::SYMLINK_NOFOLLOW,
            ),
            &entry.destination,
        )?;
        // Linux l*xattr cannot use an O_PATH symlink fd. Anchor the only
        // lookup to the pinned parent and never follow its final name.
        let source = proc_path(&entry.parent.source).join(entry.name);
        let destination = proc_path(parent).join(entry.name);
        check_entry(entry, before)?;
        self.attributes(
            Target::NoFollow(&source),
            Target::NoFollow(&destination),
            &entry.source,
            &entry.destination,
        )?;
        fs::utimensat(
            parent,
            entry.name,
            &times(before.st_mtime, nanos(before.st_mtime_nsec)),
            AtFlags::SYMLINK_NOFOLLOW,
        )
        .map_err(|error| filesystem_error("set", &entry.destination, Field::Mtime, error))
    }

    fn fd_metadata(
        &mut self,
        source: &File,
        destination: &File,
        before: &Stat,
        src_path: &Path,
        dst_path: &Path,
    ) -> Result<(), PlatformError> {
        let (uid, gid) = owner_ids(dst_path, owner(before))?;
        self.ownership(fs::fchown(destination, Some(uid), Some(gid)), dst_path)?;
        self.attributes(
            Target::Descriptor(source.as_fd()),
            Target::Descriptor(destination.as_fd()),
            src_path,
            dst_path,
        )?;
        fs::fchmod(destination, Mode::from_bits_truncate(before.st_mode))
            .map_err(|error| filesystem_error("set", dst_path, Field::Mode, error))?;
        fs::futimens(
            destination,
            &times(before.st_mtime, nanos(before.st_mtime_nsec)),
        )
        .map_err(|error| filesystem_error("set", dst_path, Field::Mtime, error))
    }

    fn ownership(&mut self, result: Result<(), Errno>, path: &Path) -> Result<(), PlatformError> {
        if let Err(error) = result {
            let issue = filesystem_error("set", path, Field::Ownership, error);
            if error == Errno::PERM && self.unprivileged {
                self.report.differences.push(issue);
            } else {
                return Err(issue);
            }
        }
        Ok(())
    }

    fn attributes(
        &mut self,
        source: Target<'_>,
        destination: Target<'_>,
        src_path: &Path,
        dst_path: &Path,
    ) -> Result<(), PlatformError> {
        let expected = xattrs::read(source, src_path, self.trusted_visible)?;
        let actual = xattrs::read(destination, dst_path, self.trusted_visible)?;
        self.report.limits.extend(expected.limits);
        self.report.limits.extend(actual.limits);
        xattrs::reconcile(
            destination,
            dst_path,
            &actual.attributes,
            &expected.attributes,
            &mut self.report.differences,
        );
        Ok(())
    }
}

fn check_entry(entry: &Entry<'_>, before: &Stat) -> Result<(), PlatformError> {
    let after = fs::statat(&entry.parent.source, entry.name, AtFlags::SYMLINK_NOFOLLOW)
        .map_err(|error| filesystem_error("recheck entry", &entry.source, Field::Entry, error))?;
    unchanged(before, &after, &entry.source)
}

fn owner(stat: &Stat) -> Ownership {
    Ownership {
        uid: stat.st_uid,
        gid: stat.st_gid,
    }
}

fn nanos(value: u64) -> i64 {
    // Linux stat nanoseconds fit within the fractional part of a second.
    i64::try_from(value).unwrap_or_default()
}

pub(crate) fn copy_payload(source: &Path, destination: &Path) -> Result<(), PlatformError> {
    let input =
        |operation, error: io::Error| filesystem_error(operation, source, Field::Content, error);
    let pinned = fs::open(source, PIN, Mode::empty())
        .map(File::from)
        .map_err(|error| input("pin file", error.into()))?;
    let before = stat(&pinned, source)?;
    if FileType::from_raw_mode(before.st_mode) != FileType::RegularFile {
        return Err(PlatformError::SpecialFile {
            path: source.to_owned(),
        });
    }
    let mut input_file = fs::open(
        proc_path(&pinned),
        OFlags::RDONLY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map(File::from)
    .map_err(|error| input("read file", error.into()))?;
    let mut output_file = fs::open(
        destination,
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    )
    .map(File::from)
    .map_err(|error| filesystem_error("create file", destination, Field::Content, error))?;
    if fs::ioctl_ficlone(&output_file, &input_file).is_err() {
        match copy_extents(
            &mut input_file,
            &mut output_file,
            &before,
            source,
            destination,
        ) {
            Err(PlatformError::SparseExtentsUnavailable { .. }) => {
                // The manifest defines exact bytes, regardless of allocation.
                use io::Seek as _;
                let output =
                    |error| filesystem_error("copy file", destination, Field::Content, error);
                input_file
                    .rewind()
                    .map_err(|error| input("rewind file", error))?;
                output_file.rewind().map_err(output)?;
                output_file.set_len(0).map_err(output)?;
                io::copy(&mut input_file, &mut output_file).map_err(output)?;
            }
            result => result?,
        }
    }
    unchanged(&before, &stat(&pinned, source)?, source)
}

fn copy_extents(
    source: &mut File,
    destination: &mut File,
    before: &Stat,
    source_path: &Path,
    destination_path: &Path,
) -> Result<(), PlatformError> {
    use io::{Read as _, Write as _};
    let input_error = |error| filesystem_error("copy extent", source_path, Field::Content, error);
    let output_error = |error: io::Error| {
        filesystem_error("write extent", destination_path, Field::Content, error)
    };
    let length = u64::try_from(before.st_size)
        .map_err(|_| input_error(io::ErrorKind::InvalidData.into()))?;
    let extents_error = |error: Errno| match error {
        Errno::INVAL | Errno::OPNOTSUPP | Errno::NOSYS => PlatformError::SparseExtentsUnavailable {
            path: source_path.to_owned(),
            source: error.into(),
        },
        _ => input_error(error.into()),
    };
    let mut position = 0;
    while position < length {
        let data = match fs::seek(&*source, SeekFrom::Data(position)) {
            Err(Errno::NXIO) => break,
            result => result.map_err(extents_error)?,
        };
        let hole = fs::seek(&*source, SeekFrom::Hole(data)).map_err(extents_error)?;
        if data < position || hole <= data || hole > length {
            return Err(PlatformError::ChangedEntry {
                path: source_path.to_owned(),
            });
        }
        fs::seek(&*source, SeekFrom::Start(data)).map_err(|error| input_error(error.into()))?;
        fs::seek(&*destination, SeekFrom::Start(data))
            .map_err(|error| output_error(error.into()))?;
        let mut extent = source.take(hole - data);
        let mut buffer = [0; 16_384];
        while extent.limit() != 0 {
            let read = match extent.read(&mut buffer) {
                Ok(0) => {
                    return Err(PlatformError::ChangedEntry {
                        path: source_path.to_owned(),
                    });
                }
                Ok(read) => read,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(input_error(error)),
            };
            destination
                .write_all(&buffer[..read])
                .map_err(output_error)?;
        }
        position = hole;
    }
    fs::ftruncate(destination, length).map_err(|error| output_error(error.into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::Lab;
    use std::os::unix::{
        fs::{MetadataExt, symlink},
        net::UnixListener,
    };

    #[test]
    fn swapped_symlink_cannot_redirect_pinned_file_or_root() {
        let lab = Lab::new();
        let source = lab.0.join("source");
        let destination = lab.0.join("destination");
        std::fs::create_dir(&source).unwrap();
        std::fs::create_dir(&destination).unwrap();
        std::fs::write(source.join("entry"), b"inside").unwrap();
        std::fs::write(lab.0.join("outside"), b"outside").unwrap();
        let frame = Frame::new(
            directory(&source, DIRECTORY).unwrap(),
            directory(&destination, DIRECTORY).unwrap(),
            PathBuf::new(),
            &source,
        )
        .unwrap();
        let pinned = File::from(fs::openat(&frame.source, "entry", PIN, Mode::empty()).unwrap());
        let before = stat(&pinned, &source.join("entry")).unwrap();
        std::fs::rename(source.join("entry"), source.join("old")).unwrap();
        symlink("../outside", source.join("entry")).unwrap();
        let entry = Entry {
            parent: &frame,
            name: OsStr::new("entry"),
            source: source.join("entry"),
            destination: destination.join("entry"),
        };
        let mut copier = Copier {
            report: CopyReport::default(),
            links: BTreeMap::new(),
            destination_root: directory(&destination, DIRECTORY).unwrap(),
            trusted_visible: trusted_xattrs_visible(),
            unprivileged: true,
        };
        copier.copy_file(&entry, &pinned, &before).unwrap();
        assert!(matches!(
            check_entry(&entry, &before),
            Err(PlatformError::ChangedEntry { .. })
        ));
        assert_eq!(std::fs::read(entry.destination).unwrap(), b"inside");
        assert_eq!(std::fs::read(lab.0.join("outside")).unwrap(), b"outside");

        symlink("source", lab.0.join("redirect")).unwrap();
        let unused = lab.0.join("unused");
        assert!(copy_tree(&lab.0.join("redirect"), &unused).is_err());
        assert!(!unused.exists());
    }

    #[test]
    fn refuses_to_create_staging_inside_source() {
        let lab = Lab::new();
        let source = lab.0.join("source");
        let parent = source.join("nested");
        std::fs::create_dir_all(&parent).unwrap();
        let destination = parent.join("staging");
        assert!(
            matches!(copy_tree(&source, &destination), Err(PlatformError::Filesystem { path, .. }) if path == destination)
        );
        assert!(!destination.exists());
    }

    #[test]
    fn refuses_special_files_without_opening_them() {
        let lab = Lab::new();
        let source = lab.0.join("source");
        std::fs::create_dir(&source).unwrap();
        let socket = source.join("socket");
        let _listener = UnixListener::bind(&socket).unwrap();
        assert!(
            matches!(copy_tree(&source, &lab.0.join("staged")), Err(PlatformError::SpecialFile { path }) if path == socket)
        );
    }

    #[test]
    fn extent_copy_preserves_leading_internal_and_trailing_holes() {
        use std::os::unix::fs::FileExt as _;
        let lab = Lab::new();
        let source = lab.0.join("source");
        let destination = lab.0.join("destination");
        std::fs::create_dir(&source).unwrap();
        std::fs::create_dir(&destination).unwrap();
        let mut input = File::create_new(source.join("sparse")).unwrap();
        input.set_len(4 * 1024 * 1024).unwrap();
        input.write_all_at(b"first", 1024 * 1024).unwrap();
        input.write_all_at(b"second", 2 * 1024 * 1024).unwrap();
        let frame = Frame::new(
            directory(&source, DIRECTORY).unwrap(),
            directory(&destination, DIRECTORY).unwrap(),
            PathBuf::new(),
            &source,
        )
        .unwrap();
        let entry = Entry {
            parent: &frame,
            name: OsStr::new("sparse"),
            source: source.join("sparse"),
            destination: destination.join("sparse"),
        };
        input = File::open(&entry.source).unwrap();
        let mut output = File::create_new(&entry.destination).unwrap();
        let before = stat(&input, &entry.source).unwrap();
        copy_extents(
            &mut input,
            &mut output,
            &before,
            &entry.source,
            &entry.destination,
        )
        .unwrap();
        assert_eq!(
            std::fs::read(&entry.source).unwrap(),
            std::fs::read(&entry.destination).unwrap()
        );
        assert_eq!(
            fs::seek(&input, SeekFrom::Data(0)),
            fs::seek(&output, SeekFrom::Data(0))
        );
        assert!(output.metadata().unwrap().blocks() < 128);
    }
}
