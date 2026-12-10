use super::*;
use std::{
    fs,
    os::unix::fs::{DirBuilderExt as _, symlink},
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
        new_capture_id(42, &Fixed).unwrap(),
        CaptureId::from_timestamp_and_random(42, [0x0c; 10]).unwrap()
    );
    assert!(matches!(
        new_capture_id(u64::MAX, &Fixed),
        Err(PlatformError::Timestamp(_))
    ));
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
                eprintln!("skipped xattr fixture: filesystem returned ENOTSUP");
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
