use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use dirt_core::{
    digest::FullStateDigest,
    encoding::{DecodeErrorKind, digest_parts, encode_manifest, encode_record},
    graph::{CaptureRecord, Catalog},
    hash::HashAlgorithm,
    identity::{CaptureId, DatasetId},
    manifest::{Entry, EntryKind, EntryMetadata, EntryPath, Manifest, ManifestBuilder},
    state::full_state_digest,
};
use dirt_store::{Store, StoreError};

const ALGORITHM: HashAlgorithm = HashAlgorithm::Sha256;
const DATASET: DatasetId = DatasetId::from_bytes([1; 16]);
const OTHER_DATASET: DatasetId = DatasetId::from_bytes([2; 16]);

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        loop {
            let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
            let path =
                std::env::temp_dir().join(format!("dirt-store-{}-{sequence}", std::process::id()));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => panic!("cannot create test directory: {error}"),
            }
        }
    }

    fn store(&self) -> Store {
        Store::new(&self.0, ALGORITHM)
    }

    fn record_path(&self, id: CaptureId) -> PathBuf {
        self.0.join("records").join(id.to_string())
    }

    fn manifest_path(&self, digest: &FullStateDigest) -> PathBuf {
        let (algorithm, hex) = digest_parts(&digest.0).unwrap();
        self.0.join("manifests").join(algorithm).join(hex)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn manifest(mode: u32) -> Manifest {
    let mut builder = ManifestBuilder::default();
    builder.push(Entry {
        path: EntryPath::new(vec![b"dir".to_vec()]).unwrap(),
        kind: EntryKind::Directory,
        metadata: EntryMetadata {
            mode: Some(mode),
            ..EntryMetadata::default()
        },
    });
    builder.build().unwrap()
}

fn id(value: u8) -> CaptureId {
    CaptureId::from_bytes([value; 16])
}

fn record(value: u8, dataset: DatasetId, parents: Vec<CaptureId>) -> CaptureRecord {
    CaptureRecord::try_new(
        id(value),
        dataset,
        parents,
        full_state_digest(&manifest(0o755), ALGORITHM).unwrap(),
    )
    .unwrap()
}

#[test]
fn round_trips_canonical_bytes_and_record_state() {
    let fixture = Fixture::new();
    let store = store_with_new_root(&fixture.0);
    let tree = manifest(0o755);
    let capture = record(0xab, DATASET, vec![]);

    let state = store.put_manifest(&tree).unwrap();
    store.put_record(&capture).unwrap();
    assert_eq!(capture.state(), &state);
    let loaded = store.get_record(capture.id()).unwrap();
    assert_eq!(loaded, capture);
    assert_eq!(store.get_manifest(loaded.state()).unwrap(), tree);

    let (algorithm, hex) = digest_parts(&state.0).unwrap();
    assert_eq!(
        fs::read_to_string(
            fixture
                .0
                .join("nested/store/manifests")
                .join(algorithm)
                .join(hex)
        )
        .unwrap(),
        encode_manifest(&tree).unwrap()
    );
    assert_eq!(
        fs::read_to_string(
            fixture
                .0
                .join("nested/store/records")
                .join(loaded.id().to_string())
        )
        .unwrap(),
        encode_record(&capture).unwrap()
    );
}

fn store_with_new_root(root: &Path) -> Store {
    Store::new(root.join("nested/store"), ALGORITHM)
}

#[test]
fn rebuilds_ordered_dag_after_manifest_directory_is_removed() {
    let fixture = Fixture::new();
    let store = fixture.store();
    let captures = [
        record(1, DATASET, vec![id(3), id(2)]),
        record(2, DATASET, vec![id(4)]),
        record(3, DATASET, vec![]),
        record(4, DATASET, vec![]),
    ];
    store.put_manifest(&manifest(0o755)).unwrap();
    for capture in &captures {
        store.put_record(capture).unwrap();
    }
    fs::remove_dir_all(fixture.0.join("manifests")).unwrap();

    let expected = Catalog::rebuild(DATASET, captures.clone()).unwrap();
    let actual = store.rebuild_catalog(DATASET).unwrap();
    assert_eq!(
        actual.roots().collect::<Vec<_>>(),
        expected.roots().collect::<Vec<_>>()
    );
    for capture in captures {
        assert_eq!(actual.parents(capture.id()), expected.parents(capture.id()));
    }
    assert_eq!(actual.topological_order(), expected.topological_order());
    assert_eq!(
        store.record_ids().unwrap(),
        vec![id(1), id(2), id(3), id(4)]
    );
}

#[test]
fn rejects_flipped_record_byte_and_reports_decode_error() {
    let fixture = Fixture::new();
    let store = fixture.store();
    let capture = record(1, DATASET, vec![]);
    store.put_record(&capture).unwrap();
    let path = fixture.record_path(capture.id());
    let mut bytes = fs::read(&path).unwrap();
    bytes[0] ^= 1;
    fs::write(&path, bytes).unwrap();
    assert!(matches!(
        store.get_record(capture.id()),
        Err(StoreError::Decode { path: actual, source }) if actual == path && source.line == 1
    ));
}

#[test]
fn rejects_truncated_record() {
    let fixture = Fixture::new();
    let store = fixture.store();
    let capture = record(1, DATASET, vec![]);
    store.put_record(&capture).unwrap();
    let path = fixture.record_path(capture.id());
    let mut bytes = fs::read(&path).unwrap();
    bytes.pop();
    fs::write(&path, bytes).unwrap();
    assert!(matches!(
        store.get_record(capture.id()),
        Err(StoreError::Decode { source, .. }) if source.reason == DecodeErrorKind::LineFormat
    ));
}

#[test]
fn rejects_record_under_another_id_on_lookup_and_rebuild() {
    let fixture = Fixture::new();
    let store = fixture.store();
    let capture = record(1, DATASET, vec![]);
    store.put_record(&capture).unwrap();
    fs::rename(fixture.record_path(id(1)), fixture.record_path(id(2))).unwrap();
    for result in [
        store.get_record(id(2)).map(|_| ()),
        store.rebuild_catalog(DATASET).map(|_| ()),
    ] {
        assert!(matches!(
            result,
            Err(StoreError::RecordIdMismatch { expected, actual }) if expected == id(2) && actual == id(1)
        ));
    }
}

#[test]
fn rejects_canonical_manifest_under_another_digest() {
    let fixture = Fixture::new();
    let store = fixture.store();
    let expected = store.put_manifest(&manifest(0o755)).unwrap();
    let actual = full_state_digest(&manifest(0o754), ALGORITHM).unwrap();
    fs::write(
        fixture.manifest_path(&expected),
        encode_manifest(&manifest(0o754)).unwrap(),
    )
    .unwrap();
    assert!(matches!(
        store.get_manifest(&expected),
        Err(StoreError::ManifestDigestMismatch { expected: key, actual: found })
            if key == expected && found == actual
    ));
}

#[test]
fn reports_unknown_record_filename() {
    let fixture = Fixture::new();
    let store = fixture.store();
    store.put_record(&record(1, DATASET, vec![])).unwrap();
    let invalid = fixture.0.join("records/unknown");
    fs::write(&invalid, []).unwrap();
    assert!(matches!(store.record_ids(), Err(StoreError::InvalidName(path)) if path == invalid));
}

#[test]
fn rejects_uppercase_record_and_manifest_names() {
    let fixture = Fixture::new();
    let store = fixture.store();
    let capture = record(0xab, DATASET, vec![]);
    store.put_record(&capture).unwrap();
    let path = fixture.record_path(capture.id());
    let bytes = fs::read(&path).unwrap();
    fs::remove_file(&path).unwrap();
    let uppercase = path.with_file_name(capture.id().to_string().to_ascii_uppercase());
    fs::write(&uppercase, bytes).unwrap();
    assert!(matches!(store.record_ids(), Err(StoreError::InvalidName(path)) if path == uppercase));
    assert!(
        matches!(store.get_record(capture.id()), Err(StoreError::InvalidName(path)) if path == uppercase)
    );

    let digest = store.put_manifest(&manifest(0o755)).unwrap();
    let path = fixture.manifest_path(&digest);
    let bytes = fs::read(&path).unwrap();
    fs::remove_file(&path).unwrap();
    let (_, hex) = digest_parts(&digest.0).unwrap();
    let uppercase = path.with_file_name(hex.to_ascii_uppercase());
    fs::write(&uppercase, bytes).unwrap();
    assert!(
        matches!(store.get_manifest(&digest), Err(StoreError::InvalidName(path)) if path == uppercase)
    );
}

#[test]
fn identical_puts_are_no_ops_and_conflicts_preserve_the_existing_bytes() {
    let fixture = Fixture::new();
    let store = fixture.store();
    let capture = record(1, DATASET, vec![]);
    let tree = manifest(0o755);
    store.put_record(&capture).unwrap();
    store.put_record(&capture).unwrap();
    let digest = store.put_manifest(&tree).unwrap();
    assert_eq!(store.put_manifest(&tree).unwrap(), digest);

    let conflicting = record(1, OTHER_DATASET, vec![]);
    let path = fixture.record_path(capture.id());
    assert!(
        matches!(store.put_record(&conflicting), Err(StoreError::Conflict(found)) if found == path)
    );
    assert_eq!(store.get_record(capture.id()).unwrap(), capture);
    assert_eq!(
        fs::read_to_string(path).unwrap(),
        encode_record(&capture).unwrap()
    );

    let path = fixture.manifest_path(&digest);
    fs::write(&path, b"partial").unwrap();
    assert!(matches!(store.put_manifest(&tree), Err(StoreError::Conflict(found)) if found == path));
    assert_eq!(fs::read(path).unwrap(), b"partial");
}

#[test]
fn interrupted_writes_are_ignored_and_can_be_retried() {
    let fixture = Fixture::new();
    let store = fixture.store();
    let existing = record(1, DATASET, vec![]);
    let pending = record(2, DATASET, vec![]);
    store.put_record(&existing).unwrap();
    let stale_record = fixture
        .record_path(id(2))
        .with_file_name(".dirt-tmp-record");
    fs::write(&stale_record, b"dirt-record 1").unwrap();
    let existing_tree = manifest(0o755);
    let pending_tree = manifest(0o700);
    let existing_digest = store.put_manifest(&existing_tree).unwrap();
    let pending_digest = full_state_digest(&pending_tree, ALGORITHM).unwrap();
    let stale_manifest = fixture
        .manifest_path(&pending_digest)
        .with_file_name(".dirt-tmp-manifest");
    fs::write(&stale_manifest, b"dirt-manifest 1").unwrap();

    assert_eq!(store.record_ids().unwrap(), vec![existing.id()]);
    assert_eq!(store.get_manifest(&existing_digest).unwrap(), existing_tree);
    assert!(
        matches!(store.get_record(pending.id()), Err(StoreError::Io(error)) if error.kind() == io::ErrorKind::NotFound)
    );
    assert!(
        matches!(store.get_manifest(&pending_digest), Err(StoreError::Io(error)) if error.kind() == io::ErrorKind::NotFound)
    );

    store.put_record(&pending).unwrap();
    assert_eq!(store.put_manifest(&pending_tree).unwrap(), pending_digest);
    assert_eq!(store.get_record(pending.id()).unwrap(), pending);
    assert_eq!(store.get_manifest(&pending_digest).unwrap(), pending_tree);
    assert_eq!(fs::read(stale_record).unwrap(), b"dirt-record 1");
    assert_eq!(fs::read(stale_manifest).unwrap(), b"dirt-manifest 1");
}

#[test]
fn rebuild_filters_two_datasets_and_handles_empty_store() {
    let fixture = Fixture::new();
    let store = fixture.store();
    assert!(
        store
            .rebuild_catalog(DATASET)
            .unwrap()
            .topological_order()
            .is_empty()
    );
    for capture in [
        record(1, DATASET, vec![id(2)]),
        record(2, DATASET, vec![]),
        record(3, OTHER_DATASET, vec![]),
        record(4, OTHER_DATASET, vec![id(3)]),
    ] {
        store.put_record(&capture).unwrap();
    }
    assert_eq!(
        store.rebuild_catalog(DATASET).unwrap().topological_order(),
        vec![id(2), id(1)]
    );
    assert_eq!(
        store
            .rebuild_catalog(OTHER_DATASET)
            .unwrap()
            .topological_order(),
        vec![id(3), id(4)]
    );
}

#[test]
fn rejects_invalid_utf8_before_decoding() {
    let fixture = Fixture::new();
    let store = fixture.store();
    let capture = record(1, DATASET, vec![]);
    store.put_record(&capture).unwrap();
    let path = fixture.record_path(capture.id());
    fs::write(&path, [0xff]).unwrap();
    assert!(matches!(
        store.get_record(capture.id()),
        Err(StoreError::InvalidUtf8 { path: actual, .. }) if actual == path
    ));
}

#[cfg(unix)]
#[test]
fn rejects_symlinks_in_store_owned_locations() {
    use std::os::unix::fs::symlink;

    let fixture = Fixture::new();
    let target = Fixture::new();
    let store = fixture.store();
    let other_store = target.store();
    let capture = record(1, DATASET, vec![]);
    store.put_record(&capture).unwrap();
    other_store.put_record(&capture).unwrap();
    let path = fixture.record_path(capture.id());
    fs::remove_file(&path).unwrap();
    symlink(target.record_path(capture.id()), &path).unwrap();
    assert!(matches!(
        store.get_record(capture.id()),
        Err(StoreError::UnexpectedFileType(actual)) if actual == path
    ));
    assert!(matches!(
        store.put_record(&capture),
        Err(StoreError::UnexpectedFileType(actual)) if actual == path
    ));

    let manifests = fixture.0.join("manifests");
    symlink(&target.0, &manifests).unwrap();
    assert!(matches!(
        store.put_manifest(&manifest(0o755)),
        Err(StoreError::UnexpectedFileType(path)) if path == manifests
    ));
    assert_eq!(fs::read_dir(&target.0).unwrap().count(), 1);
}
