use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use dirt_core::{
    capture::CaptureError,
    digest::{ContentDigest, FullStateDigest, ObservationsDigest},
    encoding::{
        DecodeErrorKind, decode_manifest, decode_observations, digest_parts, encode_manifest,
        encode_observations, encode_record,
    },
    graph::{CaptureRecord, Catalog},
    hash::HashAlgorithm,
    identity::{CaptureId, DatasetId},
    manifest::{Entry, EntryKind, EntryMetadata, EntryPath, Manifest, ManifestBuilder, Timestamp},
    observations::Observations,
    state::{content_tree_digest, full_state_digest, observations_digest, record_digest},
};
use dirt_store::{Capture, Store, StoreError};

const ALGORITHM: HashAlgorithm = HashAlgorithm::Sha256;
const CAPTURED: Timestamp = Timestamp {
    seconds: -1,
    nanoseconds: 123_456_789,
};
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

    fn record_digest_path(&self, id: CaptureId) -> PathBuf {
        self.0.join("record-digests").join(id.to_string())
    }

    fn manifest_path(&self, digest: &FullStateDigest) -> PathBuf {
        let (algorithm, hex) = digest_parts(&digest.0).unwrap();
        self.0.join("manifests").join(algorithm).join(hex)
    }

    fn observations_path(&self, digest: &ObservationsDigest) -> PathBuf {
        let (algorithm, hex) = digest_parts(&digest.0).unwrap();
        self.0.join("observations").join(algorithm).join(hex)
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
        CAPTURED,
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
fn round_trips_a_manifest_with_ownership() {
    let fixture = Fixture::new();
    let store = fixture.store();
    let canonical = "dirt-manifest 1\ndir d mode=755 owner=1000:1000\n";
    let tree = decode_manifest(canonical).unwrap();

    let state = store.put_manifest(&tree).unwrap();
    assert_eq!(state, full_state_digest(&tree, ALGORITHM).unwrap());
    assert_eq!(store.get_manifest(&state).unwrap(), tree);
    assert_eq!(
        fs::read_to_string(fixture.manifest_path(&state)).unwrap(),
        canonical
    );
}

fn observations(seconds: u32) -> Observations {
    decode_observations(&format!(
        "dirt-observations 1\nusers supported\nuser 1000 name=user-a\ngroups unsupported\nbirth-times supported\nbirth dir {seconds}.000000000\n"
    ))
    .unwrap()
}

fn capture_manifest() -> Manifest {
    decode_manifest("dirt-manifest 1\ndir d mode=755 owner=1000:1000\n").unwrap()
}

fn capture_record(
    value: u8,
    manifest: &Manifest,
    observations: Option<&Observations>,
) -> CaptureRecord {
    let state = full_state_digest(manifest, ALGORITHM).unwrap();
    let record = CaptureRecord::try_new(id(value), DATASET, CAPTURED, vec![], state).unwrap();
    match observations {
        Some(observations) => {
            record.with_observations(observations_digest(observations, ALGORITHM).unwrap())
        }
        None => record,
    }
}

#[test]
fn complete_captures_round_trip_with_and_without_observations() {
    let fixture = Fixture::new();
    let store = fixture.store();
    let manifest = capture_manifest();
    for (value, observations) in [(1, None), (2, Some(observations(0)))] {
        let record = capture_record(value, &manifest, observations.as_ref());
        store
            .put_capture(&record, &manifest, observations.as_ref(), None)
            .unwrap();
        assert_eq!(
            store.get_capture(record.id()).unwrap(),
            Capture {
                record,
                manifest: manifest.clone(),
                observations,
                provenance: None,
            }
        );
    }
}

#[test]
fn complete_write_rejects_inconsistent_objects_before_creating_any_files() {
    let fixture = Fixture::new();
    let store = fixture.store();
    let manifest = capture_manifest();
    let observations = observations(0);
    let record = capture_record(1, &manifest, Some(&observations));
    let error = store
        .put_capture(&record, &manifest, None, None)
        .unwrap_err();
    assert!(matches!(
        error,
        StoreError::InconsistentCapture { id, source: CaptureError::MissingObservations }
            if id == record.id()
    ));
    assert_eq!(fixture.0.read_dir().unwrap().count(), 0);
}

#[test]
fn complete_read_identifies_each_missing_object() {
    let fixture = Fixture::new();
    let store = fixture.store();
    let manifest = capture_manifest();
    let observations = observations(0);
    let record = capture_record(1, &manifest, Some(&observations));
    assert!(matches!(
        store.get_capture(record.id()),
        Err(StoreError::MissingCaptureRecord(id)) if id == record.id()
    ));
    store.put_record(&record).unwrap();
    assert!(matches!(
        store.get_capture(record.id()),
        Err(StoreError::MissingCaptureManifest { id, digest })
            if id == record.id() && &digest == record.state()
    ));
    store.put_manifest(&manifest).unwrap();
    assert!(matches!(
        store.get_capture(record.id()),
        Err(StoreError::MissingCaptureObservations { id, digest })
            if id == record.id() && Some(&digest) == record.observations()
    ));
}

#[test]
fn complete_read_checks_objects_that_pass_individual_verification() {
    let fixture = Fixture::new();
    let store = fixture.store();
    let manifest = manifest(0o755);
    let observations = observations(0);
    let record = capture_record(1, &manifest, Some(&observations));
    let state = store.put_manifest(&manifest).unwrap();
    let key = store.put_observations(&observations).unwrap();
    store.put_record(&record).unwrap();
    assert_eq!(store.get_record(record.id()).unwrap(), record);
    assert_eq!(store.get_manifest(&state).unwrap(), manifest);
    assert_eq!(store.get_observations(&key).unwrap(), observations);
    assert!(matches!(
        store.get_capture(record.id()),
        Err(StoreError::InconsistentCapture { id, source: CaptureError::UnusedUserId(1000) })
            if id == record.id()
    ));
}

#[test]
fn complete_write_retries_after_interruption_before_record_publication() {
    let fixture = Fixture::new();
    let store = fixture.store();
    let manifest = capture_manifest();
    let observations = observations(0);
    let record = capture_record(1, &manifest, Some(&observations));
    let digest_directory = fixture.0.join("record-digests");
    fs::write(&digest_directory, b"block publication").unwrap();
    assert!(matches!(
        store.put_capture(&record, &manifest, Some(&observations), None),
        Err(StoreError::UnexpectedFileType(path)) if path == digest_directory
    ));
    assert_eq!(store.get_manifest(record.state()).unwrap(), manifest);
    assert_eq!(
        store
            .get_observations(record.observations().unwrap())
            .unwrap(),
        observations
    );
    assert!(!fixture.record_path(record.id()).exists());

    // Also model the boundary after the digest sidecar was written.
    fs::remove_file(&digest_directory).unwrap();
    fs::create_dir(&digest_directory).unwrap();
    fs::write(
        fixture.record_digest_path(record.id()),
        record_digest_text(&record),
    )
    .unwrap();
    assert!(
        store
            .rebuild_catalog(DATASET)
            .unwrap()
            .record(record.id())
            .is_none()
    );

    store
        .put_capture(&record, &manifest, Some(&observations), None)
        .unwrap();
    assert_eq!(store.get_capture(record.id()).unwrap().record, record);
}

#[test]
fn catalog_rebuild_keeps_complete_capture_history_without_the_objects() {
    let fixture = Fixture::new();
    let store = fixture.store();
    let manifest = capture_manifest();
    let observations = observations(0);
    let record = capture_record(1, &manifest, Some(&observations));
    store
        .put_capture(&record, &manifest, Some(&observations), None)
        .unwrap();
    fs::remove_dir_all(fixture.0.join("manifests")).unwrap();
    fs::remove_dir_all(fixture.0.join("observations")).unwrap();
    assert_eq!(
        store.rebuild_catalog(DATASET).unwrap().record(record.id()),
        Some(&record)
    );
}

#[test]
fn captures_share_a_manifest_and_keep_distinct_observations() {
    let fixture = Fixture::new();
    let store = fixture.store();
    let mut builder = ManifestBuilder::default();
    builder.push(manifest(0o755).entries()[0].clone());
    let mut hasher = ALGORITHM.hasher(1);
    hasher.update(b"data");
    builder.push(Entry {
        path: EntryPath::new(vec![b"dir".to_vec(), b"file".to_vec()]).unwrap(),
        kind: EntryKind::RegularFile {
            size: 4,
            digest: ContentDigest(hasher.finalize()),
        },
        metadata: EntryMetadata::default(),
    });
    let tree = builder.build().unwrap();
    let content = content_tree_digest(&tree, ALGORITHM).unwrap();
    let first_observations = observations(0);
    let second_observations = observations(1);
    let first_key = store.put_observations(&first_observations).unwrap();
    let second_key = store.put_observations(&second_observations).unwrap();
    assert_ne!(first_key, second_key);
    assert_eq!(
        store.put_observations(&first_observations).unwrap(),
        first_key
    );

    let state = store.put_manifest(&tree).unwrap();
    let first = CaptureRecord::try_new(id(1), DATASET, CAPTURED, vec![], state.clone())
        .unwrap()
        .with_observations(first_key);
    let second_state = store.put_manifest(&tree).unwrap();
    let second = CaptureRecord::try_new(id(2), DATASET, CAPTURED, vec![first.id()], second_state)
        .unwrap()
        .with_observations(second_key);
    store.put_record(&first).unwrap();
    store.put_record(&second).unwrap();
    let first_loaded = store.get_record(first.id()).unwrap();
    let second_loaded = store.get_record(second.id()).unwrap();
    assert_eq!(first_loaded, first);
    assert_eq!(second_loaded, second);
    for record in [&first_loaded, &second_loaded] {
        assert_eq!(record.state(), &state);
        let stored = store.get_manifest(record.state()).unwrap();
        assert_eq!(stored, tree);
        assert_eq!(content_tree_digest(&stored, ALGORITHM).unwrap(), content);
    }
    assert_eq!(
        fixture
            .manifest_path(&state)
            .parent()
            .unwrap()
            .read_dir()
            .unwrap()
            .count(),
        1
    );
    assert_ne!(
        record_digest(&first_loaded, ALGORITHM).unwrap(),
        record_digest(&second_loaded, ALGORITHM).unwrap()
    );
    assert_eq!(
        store
            .get_observations(first_loaded.observations().unwrap())
            .unwrap(),
        first_observations
    );
    assert_eq!(
        store
            .get_observations(second_loaded.observations().unwrap())
            .unwrap(),
        second_observations
    );

    fs::remove_dir_all(fixture.0.join("observations")).unwrap();
    fs::remove_dir_all(fixture.0.join("manifests")).unwrap();
    let catalog = store.rebuild_catalog(DATASET).unwrap();
    assert_eq!(catalog.record(first.id()), Some(&first));
    assert_eq!(catalog.record(second.id()), Some(&second));
}

#[test]
fn verifies_observations_on_read_and_preserves_conflicting_bytes() {
    let fixture = Fixture::new();
    let store = fixture.store();
    let original = observations(0);
    let expected = store.put_observations(&original).unwrap();
    let path = fixture.observations_path(&expected);
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        encode_observations(&original).unwrap()
    );

    let replacement = observations(1);
    let actual = observations_digest(&replacement, ALGORITHM).unwrap();
    let changed = encode_observations(&replacement).unwrap();
    fs::write(&path, &changed).unwrap();
    assert!(matches!(
        store.get_observations(&expected),
        Err(StoreError::ObservationsDigestMismatch { expected: key, actual: value })
            if key == expected && value == actual
    ));
    assert!(
        matches!(store.put_observations(&original), Err(StoreError::Conflict(key)) if key == path)
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), changed);

    fs::write(&path, "dirt-observations 1\n").unwrap();
    assert!(matches!(
        store.get_observations(&expected),
        Err(StoreError::Decode { path: key, source }) if key == path && source.line == 2
    ));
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
    let error = store.get_manifest(&expected).unwrap_err();
    assert!(matches!(
        &error,
        StoreError::ManifestDigestMismatch { expected: key, actual: found }
            if key == &expected && found == &actual
    ));
    let message = error.to_string();
    let (_, expected_hex) = digest_parts(&expected.0).unwrap();
    let (_, actual_hex) = digest_parts(&actual.0).unwrap();
    assert_eq!(
        message,
        format!(
            "manifest digest mismatch: expected sha256:{expected_hex}, got sha256:{actual_hex}"
        )
    );
    assert!(!message.contains("DigestValue"));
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
fn listing_rejects_uppercase_and_direct_lookup_verifies_resolved_aliases() {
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
    match store.get_record(capture.id()) {
        Ok(found) => assert_eq!(found, capture),
        Err(StoreError::Io(error)) => assert_eq!(error.kind(), io::ErrorKind::NotFound),
        result => panic!("unexpected alias lookup result: {result:?}"),
    }

    let digest = store.put_manifest(&manifest(0o755)).unwrap();
    let path = fixture.manifest_path(&digest);
    let bytes = fs::read(&path).unwrap();
    fs::remove_file(&path).unwrap();
    let (_, hex) = digest_parts(&digest.0).unwrap();
    let uppercase = path.with_file_name(hex.to_ascii_uppercase());
    fs::write(&uppercase, bytes).unwrap();
    match store.get_manifest(&digest) {
        Ok(found) => assert_eq!(found, manifest(0o755)),
        Err(StoreError::Io(error)) => assert_eq!(error.kind(), io::ErrorKind::NotFound),
        result => panic!("unexpected alias lookup result: {result:?}"),
    }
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
    let sidecar = fixture.record_digest_path(capture.id());
    assert!(
        matches!(store.put_record(&conflicting), Err(StoreError::Conflict(found)) if found == sidecar)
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
    let target_entries = fs::read_dir(&target.0).unwrap().count();
    symlink(&target.0, &manifests).unwrap();
    assert!(matches!(
        store.put_manifest(&manifest(0o755)),
        Err(StoreError::UnexpectedFileType(path)) if path == manifests
    ));
    assert_eq!(fs::read_dir(&target.0).unwrap().count(), target_entries);
}

fn record_digest_text(capture: &CaptureRecord) -> String {
    let digest = record_digest(capture, ALGORITHM).unwrap();
    let (algorithm, hex) = digest_parts(&digest.0).unwrap();
    format!("{algorithm}:{hex}\n")
}

#[test]
fn parent_id_edit_is_detected_by_lookup_and_rebuild() {
    let fixture = Fixture::new();
    let store = fixture.store();
    let capture = record(1, DATASET, vec![id(2)]);
    store.put_record(&capture).unwrap();
    let path = fixture.record_path(capture.id());
    let mut edited = fs::read(&path).unwrap();
    let parent = edited
        .windows(b"parents ".len())
        .position(|field| field == b"parents ")
        .unwrap();
    edited[parent + b"parents ".len()] ^= 1;
    fs::write(&path, edited).unwrap();

    assert!(
        matches!(store.get_record(capture.id()), Err(StoreError::RecordDigestMismatch { id, .. }) if id == capture.id())
    );
    assert!(
        matches!(store.rebuild_catalog(DATASET), Err(StoreError::RecordDigestMismatch { id, .. }) if id == capture.id())
    );
}

#[test]
fn state_digest_edit_is_detected_even_with_canonical_text() {
    let fixture = Fixture::new();
    let store = fixture.store();
    let capture = record(1, DATASET, vec![]);
    store.put_record(&capture).unwrap();
    let path = fixture.record_path(capture.id());
    let mut edited = fs::read(&path).unwrap();
    let hex_start = edited.iter().position(|byte| *byte == b':').unwrap() + 1;
    edited[hex_start] = if edited[hex_start] == b'0' {
        b'1'
    } else {
        b'0'
    };
    fs::write(&path, edited).unwrap();

    assert!(
        matches!(store.get_record(capture.id()), Err(StoreError::RecordDigestMismatch { id, .. }) if id == capture.id())
    );
    assert!(
        matches!(store.rebuild_catalog(DATASET), Err(StoreError::RecordDigestMismatch { id, .. }) if id == capture.id())
    );
}

#[test]
fn capture_time_edit_is_detected_even_with_canonical_text() {
    let fixture = Fixture::new();
    let store = fixture.store();
    let capture = record(1, DATASET, vec![]);
    store.put_record(&capture).unwrap();
    assert_eq!(store.get_record(capture.id()).unwrap().captured(), CAPTURED);

    let path = fixture.record_path(capture.id());
    let original = fs::read_to_string(&path).unwrap();
    let edited = original.replace("captured -1.123456789", "captured -1.123456788");
    assert_ne!(original, edited);
    fs::write(path, edited).unwrap();

    assert!(
        matches!(store.get_record(capture.id()), Err(StoreError::RecordDigestMismatch { id, .. }) if id == capture.id())
    );
}

#[test]
fn existing_record_without_sidecar_is_rejected() {
    let fixture = Fixture::new();
    let store = fixture.store();
    let capture = record(1, DATASET, vec![]);
    store.put_record(&capture).unwrap();
    let sidecar = fixture.record_digest_path(capture.id());
    fs::remove_file(&sidecar).unwrap();

    assert!(
        matches!(store.get_record(capture.id()), Err(StoreError::MissingRecordDigest(id)) if id == capture.id())
    );
    assert!(
        matches!(store.rebuild_catalog(DATASET), Err(StoreError::MissingRecordDigest(id)) if id == capture.id())
    );
    assert!(
        matches!(store.put_record(&capture), Err(StoreError::MissingRecordDigest(id)) if id == capture.id())
    );
    assert!(!sidecar.exists());
}

#[test]
fn orphan_sidecar_reserves_the_digest_until_a_matching_retry() {
    let fixture = Fixture::new();
    let store = fixture.store();
    let orphan = record(1, OTHER_DATASET, vec![]);
    let capture = record(1, DATASET, vec![]);
    store.put_record(&orphan).unwrap();
    let sidecar = fixture.record_digest_path(capture.id());
    assert_eq!(
        fs::read_to_string(&sidecar).unwrap(),
        record_digest_text(&orphan)
    );
    fs::remove_file(fixture.record_path(capture.id())).unwrap();

    assert!(store.record_ids().unwrap().is_empty());
    assert!(
        store
            .rebuild_catalog(OTHER_DATASET)
            .unwrap()
            .topological_order()
            .is_empty()
    );
    assert!(
        matches!(store.get_record(capture.id()), Err(StoreError::Io(error)) if error.kind() == io::ErrorKind::NotFound)
    );
    assert!(
        matches!(store.put_record(&capture), Err(StoreError::Conflict(path)) if path == sidecar)
    );
    assert!(!fixture.record_path(capture.id()).exists());
    assert_eq!(
        fs::read_to_string(&sidecar).unwrap(),
        record_digest_text(&orphan)
    );

    store.put_record(&orphan).unwrap();
    assert_eq!(store.get_record(orphan.id()).unwrap(), orphan);
    assert_eq!(
        fs::read_to_string(sidecar).unwrap(),
        record_digest_text(&orphan)
    );
}

#[test]
fn sidecar_requires_a_canonical_tagged_digest_and_lf() {
    let fixture = Fixture::new();
    let store = fixture.store();
    let capture = record(1, DATASET, vec![]);
    store.put_record(&capture).unwrap();
    let sidecar = fixture.record_digest_path(capture.id());
    let canonical = record_digest_text(&capture);
    let (_, hex) = digest_parts(&record_digest(&capture, ALGORITHM).unwrap().0).unwrap();
    for invalid in [
        canonical.trim_end().to_owned(),
        format!("{canonical}\n"),
        canonical.to_ascii_uppercase(),
        format!("unknown:{hex}\n"),
    ] {
        fs::write(&sidecar, invalid).unwrap();
        assert!(
            matches!(store.get_record(capture.id()), Err(StoreError::InvalidRecordDigest(path)) if path == sidecar)
        );
    }
}

#[test]
fn direct_lookup_verifies_many_records_independently_of_listing() {
    const COUNT: u128 = 3_000;
    let fixture = Fixture::new();
    let store = fixture.store();
    fs::create_dir(fixture.0.join("records")).unwrap();
    fs::create_dir(fixture.0.join("record-digests")).unwrap();

    let state = full_state_digest(&manifest(0o755), ALGORITHM).unwrap();
    let records: Vec<_> = (0..COUNT)
        .map(|index| {
            CaptureRecord::try_new(
                CaptureId::from_bytes(index.to_be_bytes()),
                DATASET,
                CAPTURED,
                vec![],
                state.clone(),
            )
            .unwrap()
        })
        .collect();
    for capture in &records {
        fs::write(
            fixture.record_path(capture.id()),
            encode_record(capture).unwrap(),
        )
        .unwrap();
        fs::write(
            fixture.record_digest_path(capture.id()),
            record_digest_text(capture),
        )
        .unwrap();
    }
    assert_eq!(store.record_ids().unwrap().len(), records.len());
    let unknown = fixture.0.join("records/unrelated");
    fs::write(&unknown, []).unwrap();
    assert!(matches!(store.record_ids(), Err(StoreError::InvalidName(path)) if path == unknown));
    for capture in records.iter().rev() {
        assert_eq!(store.get_record(capture.id()).unwrap(), *capture);
    }
}

fn race_puts(fixture: &Fixture, captures: &[CaptureRecord]) -> Vec<Result<(), StoreError>> {
    let barrier = std::sync::Barrier::new(captures.len());
    std::thread::scope(|scope| {
        let writers: Vec<_> = captures
            .iter()
            .map(|capture| {
                let barrier = &barrier;
                scope.spawn(move || {
                    let store = fixture.store();
                    barrier.wait();
                    store.put_record(capture)
                })
            })
            .collect();
        writers
            .into_iter()
            .map(|writer| writer.join().unwrap())
            .collect()
    })
}

#[test]
fn conflicting_record_writers_preserve_the_winners_sidecar_and_record() {
    let fixture = Fixture::new();
    let captures: Vec<_> = (1..=8)
        .map(|value| record(1, DatasetId::from_bytes([value; 16]), vec![]))
        .collect();
    let sidecar = fixture.record_digest_path(id(1));
    let results = race_puts(&fixture, &captures);
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    let winner = fixture.store().get_record(id(1)).unwrap();
    for (candidate, result) in captures.iter().zip(results) {
        if *candidate == winner {
            assert!(result.is_ok());
        } else {
            assert!(matches!(result, Err(StoreError::Conflict(path)) if path == sidecar));
        }
    }
    assert_eq!(
        fs::read_to_string(sidecar).unwrap(),
        record_digest_text(&winner)
    );
    assert_eq!(
        fs::read_to_string(fixture.record_path(id(1))).unwrap(),
        encode_record(&winner).unwrap()
    );
    for dir in ["record-digests", "records"] {
        assert_eq!(fs::read_dir(fixture.0.join(dir)).unwrap().count(), 1);
    }
}

#[test]
fn identical_record_writers_all_succeed_and_leave_one_verified_pair() {
    let fixture = Fixture::new();
    let capture = record(1, DATASET, vec![]);
    let captures = vec![capture.clone(); 8];
    let results = race_puts(&fixture, &captures);
    assert!(results.iter().all(Result::is_ok), "{results:?}");
    assert_eq!(fixture.store().get_record(id(1)).unwrap(), capture);
    assert_eq!(
        fs::read_to_string(fixture.record_digest_path(id(1))).unwrap(),
        record_digest_text(&capture)
    );
    for dir in ["record-digests", "records"] {
        assert_eq!(fs::read_dir(fixture.0.join(dir)).unwrap().count(), 1);
    }
}

#[test]
fn complete_read_reports_missing_and_corrupt_provenance() {
    use dirt_core::{
        encoding::{decode_provenance, encode_provenance},
        state::provenance_digest,
    };

    let fixture = Fixture::new();
    let store = fixture.store();
    let manifest = capture_manifest();
    let mut provenance =
        decode_provenance(include_str!("../../../docs/spec/vectors/provenance.txt")).unwrap();
    let digest = provenance_digest(&provenance, ALGORITHM).unwrap();
    assert_eq!(store.put_provenance(&provenance).unwrap(), digest);
    assert_eq!(store.get_provenance(&digest).unwrap(), provenance);
    let record = capture_record(10, &manifest, None).with_provenance(digest.clone());
    store
        .put_capture(&record, &manifest, None, Some(&provenance))
        .unwrap();
    assert_eq!(
        store.get_capture(record.id()).unwrap().provenance,
        Some(provenance.clone())
    );
    let (algorithm, hex) = digest_parts(&digest.0).unwrap();
    let path = fixture.0.join("provenance").join(algorithm).join(hex);
    provenance.finished.nanoseconds = 0;
    fs::write(&path, encode_provenance(&provenance).unwrap()).unwrap();
    assert!(
        matches!(store.get_capture(record.id()), Err(StoreError::ProvenanceDigestMismatch { expected, .. }) if expected == digest)
    );
    fs::remove_file(path).unwrap();
    assert!(
        matches!(store.get_capture(record.id()), Err(StoreError::MissingCaptureProvenance { id, .. }) if id == record.id())
    );
}
