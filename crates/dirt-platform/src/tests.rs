use super::*;
use std::{
    fs,
    os::unix::fs::{DirBuilderExt as _, MetadataExt as _, symlink},
    sync::atomic::{AtomicU64, Ordering},
};

pub(crate) struct Lab(pub PathBuf);
impl Lab {
    pub(crate) fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "dirt-platform-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        Self(root)
    }
}
impl Drop for Lab {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

struct Fixed;
impl RandomSource for Fixed {
    fn fill(&self, bytes: &mut [u8]) -> Result<(), PlatformError> {
        bytes.fill(0x0c);
        Ok(())
    }
}

#[test]
fn random_source_fills_and_can_be_replaced() {
    let mut first = [0; 1024];
    let mut second = [0; 1024];
    OsRandom.fill(&mut first).unwrap();
    random_bytes(&mut second).unwrap();
    random_bytes(&mut []).unwrap();
    for first in first.chunks_exact(64) {
        assert!(first.iter().any(|byte| *byte != 0));
    }
    assert_ne!(first, second);

    assert_eq!(
        new_dataset_id(&Fixed).unwrap(),
        DatasetId::from_random_bytes([0x0c; 16])
    );
    assert_eq!(
        new_capture_id(&Fixed).unwrap(),
        CaptureId::from_random_bytes([0x0c; 16])
    );
}

#[test]
fn xattrs_are_raw_and_never_follow_the_final_symlink() {
    let lab = Lab::new();
    let file = lab.0.join("fixture");
    fs::write(&file, b"fixture").unwrap();
    let mut fixture = Attributes::from([
        (b"user.empty".to_vec(), Vec::new()),
        (b"user.=slash/\xff".to_vec(), b"abc\0\xff".to_vec()),
        (b"user.large".to_vec(), vec![0x81; 700]),
    ]);
    for index in 0..25 {
        fixture.insert(format!("user.fixture-{index:02}").into_bytes(), vec![index]);
    }
    for (name, value) in &fixture {
        match set_xattr(&file, name, value) {
            Ok(()) => {}
            Err(PlatformError::Filesystem { source, .. })
                if source.raw_os_error() == Some(rustix::io::Errno::OPNOTSUPP.raw_os_error()) =>
            {
                require_or_skip("xattr", "xattr fixture: filesystem returned ENOTSUP");
                assert!(
                    read_xattrs(&file)
                        .unwrap()
                        .limits
                        .contains(&Limit::XattrsUnsupported { path: file })
                );
                return;
            }
            Err(error) => panic!("{error}"),
        }
    }
    let observed = read_xattrs(&file).unwrap();
    assert_eq!(observed.attributes, fixture);
    let symlink_path = lab.0.join("symlink");
    symlink("fixture", &symlink_path).unwrap();
    assert!(read_xattrs(&symlink_path).unwrap().attributes.is_empty());
    assert!(matches!(
        read_xattrs(&lab.0.join("missing")),
        Err(PlatformError::Filesystem {
            field: Field::Xattrs,
            ..
        })
    ));
    assert!(set_xattr(&symlink_path, b"user.empty", b"changed").is_err());
    remove_xattr(&file, b"user.empty").unwrap();
    assert!(
        !read_xattrs(&file)
            .unwrap()
            .attributes
            .contains_key(b"user.empty".as_slice())
    );
    assert!(apply_xattrs(&file, &Attributes::new()).unwrap().is_empty());
    assert!(read_xattrs(&file).unwrap().attributes.is_empty());
}

#[test]
fn birth_time_is_an_optional_observation() {
    let lab = Lab::new();
    let file = lab.0.join("fixture");
    fs::write(&file, b"fixture").unwrap();
    match birth_time(&file).unwrap() {
        Some(time) => {
            let dangling = lab.0.join("dangling");
            symlink("absent", &dangling).unwrap();
            assert!(birth_time(&dangling).unwrap().is_some());
            assert!(time.seconds > 0);
            assert!(time.nanoseconds < 1_000_000_000);
        }
        None => eprintln!("birth-time fixture: filesystem did not expose STATX_BTIME"),
    }
    let observed = EntryPath::new(vec![b"fixture".to_vec()]).unwrap();
    let missing = EntryPath::new(vec![b"missing".to_vec()]).unwrap();
    let table = birth_times([
        (observed.clone(), file.clone()),
        (missing, lab.0.join("missing")),
    ]);
    assert_eq!(
        table,
        ObservationTable::Supported(
            birth_time(&file)
                .unwrap()
                .map(|time| (observed, time))
                .into_iter()
                .collect()
        )
    );
    assert_eq!(birth_time(&lab.0.join("missing")).unwrap(), None);
}

#[test]
fn set_mode_updates_regular_file_special_bits_and_directory() {
    let lab = Lab::new();
    let file = lab.0.join("fixture");
    let directory = lab.0.join("directory");
    fs::write(&file, b"fixture").unwrap();
    fs::create_dir(&directory).unwrap();

    // Group membership comes from the runner-created file. This works without
    // CAP_FSETID and covers the permission bits restored after chown.
    for mode in [0o4640, 0o2640, 0o6640, 0o0000, 0o0640] {
        set_mode(&file, mode).unwrap();
        assert_eq!(fs::metadata(&file).unwrap().mode() & 0o7777, mode);
    }
    set_mode(&directory, 0o750).unwrap();
    assert_eq!(fs::metadata(&directory).unwrap().mode() & 0o7777, 0o750);
}

#[test]
fn set_mode_rejects_a_symlink_without_changing_its_target() {
    let lab = Lab::new();
    let file = lab.0.join("fixture");
    let link = lab.0.join("link");
    fs::write(&file, b"fixture").unwrap();
    symlink("fixture", &link).unwrap();
    let before = fs::metadata(&file).unwrap().mode();

    assert!(
        matches!(set_mode(&link, 0o700), Err(PlatformError::SymlinkMode { path }) if path == link)
    );
    assert_eq!(fs::metadata(&file).unwrap().mode(), before);
}

#[test]
fn ownership_and_nanosecond_mtime_syscalls_handle_files_and_dangling_symlinks() {
    let lab = Lab::new();
    let file = lab.0.join("fixture");
    let link = lab.0.join("dangling");
    fs::write(&file, b"fixture").unwrap();
    symlink("absent", &link).unwrap();

    for path in [&file, &link] {
        let before = fs::symlink_metadata(path).unwrap();
        let owner = Ownership {
            uid: before.uid(),
            gid: before.gid(),
        };
        set_owner(path, owner).unwrap();
        let time = Timestamp {
            seconds: 1_600_000_001,
            nanoseconds: 123_456_789,
        };
        set_mtime(path, time).unwrap();

        let after = fs::symlink_metadata(path).unwrap();
        assert_eq!((after.uid(), after.gid()), (owner.uid, owner.gid));
        assert_eq!(
            (after.mtime(), after.mtime_nsec()),
            (time.seconds, i64::from(time.nanoseconds))
        );
        assert_eq!(
            (after.atime(), after.atime_nsec()),
            (before.atime(), before.atime_nsec())
        );
    }
    assert!(!lab.0.join("absent").exists());
}

#[test]
fn trailing_separator_cannot_redirect_no_follow_operations_to_a_directory() {
    let lab = Lab::new();
    let target = lab.0.join("directory");
    let link = lab.0.join("link");
    fs::create_dir(&target).unwrap();
    symlink("directory", &link).unwrap();
    let path = lab.0.join("link/");
    let before = fs::metadata(&target).unwrap();
    let observed = fs::symlink_metadata(&link).unwrap();

    assert!(
        matches!(set_mode(&path, 0o700), Err(PlatformError::SymlinkMode { path: refused }) if refused.as_os_str() == path.as_os_str())
    );
    set_owner(
        &path,
        Ownership {
            uid: observed.uid(),
            gid: observed.gid(),
        },
    )
    .unwrap();
    let time = Timestamp {
        seconds: 1_600_000_001,
        nanoseconds: 123_456_789,
    };
    set_mtime(&path, time).unwrap();
    assert_eq!(fs::symlink_metadata(&link).unwrap().mtime(), time.seconds);
    assert_eq!(fs::metadata(&target).unwrap().mtime(), before.mtime());
    assert_eq!(birth_time(&path).unwrap(), birth_time(&link).unwrap());

    match set_xattr(&target, b"user.fixture", b"fixture") {
        Ok(()) => {
            assert!(read_xattrs(&path).unwrap().attributes.is_empty());
            assert!(set_xattr(&path, b"user.fixture", b"changed").is_err());
            let _ = remove_xattr(&path, b"user.fixture");
            assert_eq!(
                read_xattrs(&target).unwrap().attributes[b"user.fixture".as_slice()],
                b"fixture"
            );
        }
        Err(PlatformError::Filesystem { source, .. })
            if source.raw_os_error() == Some(rustix::io::Errno::OPNOTSUPP.raw_os_error()) =>
        {
            require_or_skip(
                "xattr",
                "trailing-slash xattr assertions: filesystem returned ENOTSUP",
            );
        }
        Err(error) => panic!("{error}"),
    }
}

fn read_only_manifest(uid: u32) -> dirt_core::manifest::Manifest {
    use dirt_core::{
        digest::ContentDigest,
        hash::HashAlgorithm,
        manifest::{Entry, EntryKind, EntryMetadata, ManifestBuilder},
    };

    let mut access_acl = 2_u32.to_le_bytes().to_vec();
    let named_uid = if uid == 12_345 { 12_346 } else { 12_345 };
    // The group permission bits represent the mask (5), not the owning
    // group's ACL entry (4). Reapplying the mode must preserve both.
    for (tag, permission, id) in [
        (1_u16, 4_u16, u32::MAX),
        (2, 5, named_uid),
        (4, 4, u32::MAX),
        (16, 5, u32::MAX),
        (32, 0, u32::MAX),
    ] {
        access_acl.extend_from_slice(&tag.to_le_bytes());
        access_acl.extend_from_slice(&permission.to_le_bytes());
        access_acl.extend_from_slice(&id.to_le_bytes());
    }
    let empty = EntryKind::RegularFile {
        size: 0,
        digest: ContentDigest(HashAlgorithm::Sha256.hasher(1).finalize()),
    };
    let mut builder = ManifestBuilder::default();
    for (name, kind, mode) in [
        (b"file".as_slice(), empty.clone(), 0o400),
        (b"directory", EntryKind::Directory, 0o500),
        (b"acl", empty, 0o450),
    ] {
        let mut xattrs = Attributes::from([(b"user.fixture".to_vec(), name.to_vec())]);
        if name == b"acl" {
            xattrs.insert(b"system.posix_acl_access".to_vec(), access_acl.clone());
        }
        builder.push(Entry {
            path: EntryPath::new(vec![name.to_vec()]).unwrap(),
            kind,
            metadata: EntryMetadata {
                mode: Some(mode),
                mtime: Some(Timestamp {
                    seconds: 1_600_000_001,
                    nanoseconds: 123_456_789,
                }),
                xattrs: Some(xattrs),
                ..EntryMetadata::default()
            },
        });
    }
    builder.build().unwrap()
}

fn assert_read_only_metadata(root: &Path, manifest: &dirt_core::manifest::Manifest) {
    for entry in manifest.entries() {
        let path = materialize::path_in(root, &entry.path);
        let observed = fs::metadata(&path).unwrap();
        assert_eq!(observed.mode() & 0o7777, entry.metadata.mode.unwrap());
        let time = entry.metadata.mtime.unwrap();
        assert_eq!(observed.mtime(), time.seconds);
        assert_eq!(observed.mtime_nsec(), i64::from(time.nanoseconds));
        assert_eq!(
            &read_xattrs(&path).unwrap().attributes,
            entry.metadata.xattrs.as_ref().unwrap()
        );
    }
}

#[test]
fn materializer_preserves_read_only_xattrs_and_acl_mask() {
    let lab = Lab::new();
    let manifest = read_only_manifest(fs::metadata(&lab.0).unwrap().uid());
    let output = lab.0.join("materialized");
    let differences = materialize::from_manifest(&manifest, |_| None, &output).unwrap();
    assert!(differences.metadata_failures.is_empty());
    assert!(differences.denied_devices.is_empty());
    assert_read_only_metadata(&output, &manifest);
}

#[test]
fn tree_copy_preserves_read_only_xattrs_and_acl_mask() {
    let lab = Lab::new();
    let manifest = read_only_manifest(fs::metadata(&lab.0).unwrap().uid());
    let source = lab.0.join("source");
    fs::create_dir(&source).unwrap();
    for entry in manifest.entries() {
        let path = materialize::path_in(&source, &entry.path);
        if matches!(entry.kind, dirt_core::manifest::EntryKind::Directory) {
            fs::create_dir(&path).unwrap();
        } else {
            fs::write(&path, []).unwrap();
        }
        let attrs = entry.metadata.xattrs.as_ref().unwrap();
        set_xattr(&path, b"user.fixture", &attrs[b"user.fixture".as_slice()]).unwrap();
        if let Some(acl) = attrs.get(b"system.posix_acl_access".as_slice()) {
            set_xattr(&path, b"system.posix_acl_access", acl).unwrap();
        }
        set_mode(&path, entry.metadata.mode.unwrap()).unwrap();
        set_mtime(&path, entry.metadata.mtime.unwrap()).unwrap();
    }
    assert_read_only_metadata(&source, &manifest);
    let output = lab.0.join("copied");
    let report = copy_tree(&source, &output).unwrap();
    assert!(report.differences.is_empty(), "{:?}", report.differences);
    assert_read_only_metadata(&output, &manifest);
}

fn require_or_skip(requirement: &str, reason: &str) {
    let required = std::env::var("DIRT_TEST_REQUIRE").unwrap_or_default();
    assert!(
        !required.split(',').any(|item| item == requirement),
        "required {requirement}: {reason}"
    );
    eprintln!("skipped {reason}");
}
