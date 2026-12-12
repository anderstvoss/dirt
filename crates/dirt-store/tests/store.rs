use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use dirt_core::{
    capture::CaptureError,
    encoding::{
        DecodeErrorKind, decode_manifest, decode_observations, digest_parts, encode_record,
    },
    graph::{CaptureRecord, Catalog},
    hash::HashAlgorithm,
    identity::{CaptureId, DatasetId},
    manifest::{Entry, EntryKind, EntryMetadata, EntryPath, Manifest, ManifestBuilder, Timestamp},
    part::{Part, PartForm, PartKind, StoredPart},
    state::{full_state_digest, record_digest},
};
use dirt_store::{Store, StoreError};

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

    fn capture_path(&self, id: CaptureId) -> PathBuf {
        self.0.join("captures").join(id.to_string())
    }

    fn record_path(&self, id: CaptureId) -> PathBuf {
        self.capture_path(id).join("record")
    }

    fn record_digest_path(&self, id: CaptureId) -> PathBuf {
        self.capture_path(id).join("record.digest")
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
    let manifest = manifest(0o755);
    let filesystem = Part::filesystem(&manifest, None).unwrap();
    capture_record(value, dataset, parents, &manifest, &filesystem)
}

fn capture_record(
    value: u8,
    dataset: DatasetId,
    parents: Vec<CaptureId>,
    manifest: &Manifest,
    filesystem: &Part,
) -> CaptureRecord {
    CaptureRecord::try_new(
        id(value),
        dataset,
        CAPTURED,
        parents,
        full_state_digest(manifest, ALGORITHM).unwrap(),
        filesystem.digest(ALGORITHM),
    )
    .unwrap()
}

fn capture_part() -> Part {
    Part::from_sections(
        PartKind::Capture,
        [
            ("future-evidence", "evidence 1\nfixture é\n"),
            (
                "provenance",
                include_str!("../../../docs/spec/vectors/provenance.txt"),
            ),
        ],
    )
    .unwrap()
}

fn write_bundle(path: &Path, part: &Part) {
    let StoredPart::Bundle(bytes) = part.store(PartForm::Bundle) else {
        panic!("expected bundle")
    };
    fs::write(path, bytes).unwrap();
}

#[test]
fn round_trips_canonical_bytes_and_record_state() {
    let fixture = Fixture::new();
    let root = fixture.0.join("nested/store");
    let store = Store::new(&root, ALGORITHM);
    let canonical = "dirt-manifest 1\ndir d mode=755 owner=1000:1000\n";
    let tree = decode_manifest(canonical).unwrap();
    let filesystem = Part::filesystem(&tree, None).unwrap();
    let capture = capture_record(0xab, DATASET, vec![], &tree, &filesystem);
    store.put_capture(&capture, &filesystem, None).unwrap();
    let loaded = store.get_capture(capture.id()).unwrap();
    assert_eq!(loaded.record, capture);
    assert_eq!(loaded.metadata.manifest, tree);
    assert_eq!(loaded.filesystem.section("entries"), Some(canonical));
    let dir = root.join("captures").join(capture.id().to_string());
    assert_eq!(
        StoredPart::Bundle(fs::read(dir.join("filesystem")).unwrap()),
        filesystem.store(PartForm::Bundle)
    );
    assert_eq!(
        fs::read_to_string(dir.join("record")).unwrap(),
        encode_record(&capture).unwrap()
    );
}

#[test]
fn complete_captures_round_trip_in_either_form_with_optional_metadata() {
    let manifest = decode_manifest("dirt-manifest 1\ndir d owner=1000:1000\n").unwrap();
    let observed = decode_observations("dirt-observations 1\nusers supported\nuser 1000 name=user-a\ngroups unsupported\nbirth-times supported\nbirth dir 0.000000000\n").unwrap();
    for form in [PartForm::Bundle, PartForm::Piecewise] {
        let fixture = Fixture::new();
        let store = fixture.store().with_part_form(form);
        let capture = capture_part();
        for (value, observations, part) in [(1, None, None), (2, Some(&observed), Some(&capture))] {
            let filesystem = Part::filesystem(&manifest, observations).unwrap();
            let mut record = capture_record(value, DATASET, vec![], &manifest, &filesystem);
            if let Some(capture) = part {
                record = record.with_capture(capture.digest(ALGORITHM));
            }
            store.put_capture(&record, &filesystem, part).unwrap();
            // Default-form readers and idempotent writers also understand piecewise parts.
            fixture
                .store()
                .put_capture(&record, &filesystem, part)
                .unwrap();
            let loaded = fixture.store().get_capture(record.id()).unwrap();
            assert_eq!(loaded.record, record);
            assert_eq!(loaded.filesystem, filesystem);
            assert_eq!(loaded.metadata.manifest, manifest);
            assert_eq!(loaded.metadata.observations.as_ref(), observations);
            assert_eq!(loaded.capture.as_ref(), part);
            assert_eq!(loaded.metadata.provenance.is_some(), part.is_some());
            assert_eq!(
                fixture
                    .capture_path(record.id())
                    .join("filesystem")
                    .is_dir(),
                form == PartForm::Piecewise
            );
        }
    }
}

#[test]
fn complete_write_rejects_inconsistent_objects_before_creating_any_files() {
    let fixture = Fixture::new();
    let filesystem = Part::filesystem(&manifest(0o754), None).unwrap();
    let record = capture_record(1, DATASET, vec![], &manifest(0o755), &filesystem);
    assert!(matches!(
        fixture.store().put_capture(&record, &filesystem, None),
        Err(StoreError::InconsistentCapture {
            source: CaptureError::StateDigestMismatch { .. },
            ..
        })
    ));
    assert_eq!(fs::read_dir(&fixture.0).unwrap().count(), 0);
}

#[test]
fn complete_read_identifies_each_missing_object_and_can_upgrade_record_only() {
    let fixture = Fixture::new();
    let store = fixture.store();
    let filesystem = Part::filesystem(&manifest(0o755), None).unwrap();
    let capture = capture_part();
    let record = record(1, DATASET, vec![]).with_capture(capture.digest(ALGORITHM));
    let id = record.id();
    assert!(
        matches!(store.get_capture(id), Err(StoreError::MissingCaptureRecord(found)) if found == id)
    );
    store.put_record(&record).unwrap();
    assert!(
        matches!(store.get_capture(id), Err(StoreError::MissingPart { id: found, kind: PartKind::Filesystem }) if found == id)
    );
    store
        .put_capture(&record, &filesystem, Some(&capture))
        .unwrap();
    fs::remove_file(fixture.capture_path(id).join("capture")).unwrap();
    assert!(
        matches!(store.get_capture(id), Err(StoreError::MissingPart { id: found, kind: PartKind::Capture }) if found == id)
    );
}

#[test]
fn complete_read_checks_objects_that_pass_individual_verification() {
    let fixture = Fixture::new();
    let filesystem = Part::filesystem(&manifest(0o754), None).unwrap();
    let record = capture_record(1, DATASET, vec![], &manifest(0o755), &filesystem);
    fixture.store().put_record(&record).unwrap();
    write_bundle(
        &fixture.capture_path(record.id()).join("filesystem"),
        &filesystem,
    );
    assert!(matches!(
        fixture.store().get_capture(record.id()),
        Err(StoreError::InconsistentCapture {
            source: CaptureError::StateDigestMismatch { .. },
            ..
        })
    ));
}

#[test]
fn complete_write_retries_after_interruption_before_record_publication() {
    let fixture = Fixture::new();
    let store = fixture.store();
    let filesystem = Part::filesystem(&manifest(0o755), None).unwrap();
    let capture = capture_part();
    let record = record(1, DATASET, vec![]).with_capture(capture.digest(ALGORITHM));
    let id = record.id();
    let dir = fixture.capture_path(id);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("record.digest"), record_digest_text(&record)).unwrap();
    write_bundle(&dir.join("capture"), &capture);
    fs::write(dir.join(".dirt-tmp-filesystem"), b"partial").unwrap();
    assert!(store.record_ids().unwrap().is_empty());
    let conflict = self::record(1, OTHER_DATASET, vec![]);
    assert!(matches!(
        store.put_capture(&conflict, &filesystem, None),
        Err(StoreError::Conflict(_))
    ));
    assert!(!dir.join("filesystem").exists());
    store
        .put_capture(&record, &filesystem, Some(&capture))
        .unwrap();
    assert_eq!(store.get_capture(id).unwrap().record, record);
    assert_eq!(store.record_ids().unwrap(), [id]);
    assert_eq!(
        fs::read(dir.join(".dirt-tmp-filesystem")).unwrap(),
        b"partial"
    );
}

#[test]
fn identical_metadata_is_published_independently_for_each_capture() {
    let fixture = Fixture::new();
    let store = fixture.store();
    let filesystem = Part::filesystem(&manifest(0o755), None).unwrap();
    let capture = capture_part();
    let first = record(1, DATASET, vec![]).with_capture(capture.digest(ALGORITHM));
    let second = record(2, DATASET, vec![first.id()]).with_capture(capture.digest(ALGORITHM));
    for capture_record in [&first, &second] {
        store
            .put_capture(capture_record, &filesystem, Some(&capture))
            .unwrap();
        let dir = fixture.capture_path(capture_record.id());
        for name in ["record", "record.digest", "filesystem", "capture"] {
            assert!(dir.join(name).is_file());
        }
    }
    assert!(!fixture.0.join("manifests").exists());
    assert!(!fixture.0.join("observations").exists());
    for name in ["filesystem", "capture"] {
        let first_path = fixture.capture_path(first.id()).join(name);
        let second_path = fixture.capture_path(second.id()).join(name);
        assert_eq!(
            fs::read(&first_path).unwrap(),
            fs::read(&second_path).unwrap()
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            assert_ne!(
                fs::metadata(&first_path).unwrap().ino(),
                fs::metadata(&second_path).unwrap().ino()
            );
        }
        fs::remove_file(first_path).unwrap();
    }
    assert_eq!(store.get_capture(second.id()).unwrap().record, second);
    fs::remove_file(fixture.capture_path(second.id()).join("filesystem")).unwrap();
    fs::remove_file(fixture.capture_path(second.id()).join("capture")).unwrap();
    assert_eq!(
        store.rebuild_catalog(DATASET).unwrap(),
        Catalog::rebuild(DATASET, [first, second]).unwrap()
    );
}

#[test]
fn rejects_canonical_bundle_under_a_different_part_reference_and_preserves_conflicts() {
    let fixture = Fixture::new();
    let store = fixture.store();
    let filesystem = Part::filesystem(&manifest(0o755), None).unwrap();
    let changed = Part::filesystem(&manifest(0o754), None).unwrap();
    let record = record(1, DATASET, vec![]);
    store.put_capture(&record, &filesystem, None).unwrap();
    let path = fixture.capture_path(record.id()).join("filesystem");
    write_bundle(&path, &changed);
    let before = fs::read(&path).unwrap();
    let error = store.get_capture(record.id()).unwrap_err();
    assert!(matches!(
        &error, StoreError::InconsistentCapture { source: CaptureError::PartDigestMismatch { expected, actual, .. }, .. }
        if expected == record.filesystem() && *actual == changed.digest(ALGORITHM)
    ));
    assert!(error.to_string().contains(&format!(
        "expected {}, got {}",
        record.filesystem(),
        changed.digest(ALGORITHM)
    )));
    assert!(
        matches!(store.put_capture(&record, &filesystem, None), Err(StoreError::Conflict(found)) if found == path)
    );
    assert_eq!(fs::read(&path).unwrap(), before);
}

#[test]
fn rebuilds_ordered_dag_from_records_alone() {
    let fixture = Fixture::new();
    let store = fixture.store();
    let captures = [
        record(1, DATASET, vec![id(3), id(2)]),
        record(2, DATASET, vec![id(4)]),
        record(3, DATASET, vec![]),
        record(4, DATASET, vec![]),
    ];
    for capture in &captures {
        store.put_record(capture).unwrap();
    }
    assert_eq!(
        store.rebuild_catalog(DATASET).unwrap(),
        Catalog::rebuild(DATASET, captures).unwrap()
    );
    assert_eq!(store.record_ids().unwrap(), [id(1), id(2), id(3), id(4)]);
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
    fs::rename(fixture.capture_path(id(1)), fixture.capture_path(id(2))).unwrap();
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
fn reports_unknown_record_filename() {
    let fixture = Fixture::new();
    let store = fixture.store();
    store.put_record(&record(1, DATASET, vec![])).unwrap();
    let invalid = fixture.0.join("captures/unknown");
    fs::write(&invalid, []).unwrap();
    assert!(matches!(store.record_ids(), Err(StoreError::InvalidName(path)) if path == invalid));
}

#[test]
fn listing_rejects_uppercase_and_direct_lookup_verifies_resolved_aliases() {
    let fixture = Fixture::new();
    let store = fixture.store();
    let capture = record(0xab, DATASET, vec![]);
    store.put_record(&capture).unwrap();
    let path = fixture.capture_path(capture.id());
    let uppercase = path.with_file_name(capture.id().to_string().to_ascii_uppercase());
    fs::rename(&path, &uppercase).unwrap();
    assert!(matches!(store.record_ids(), Err(StoreError::InvalidName(path)) if path == uppercase));
    match store.get_record(capture.id()) {
        Ok(found) => assert_eq!(found, capture),
        Err(StoreError::Io(error)) => assert_eq!(error.kind(), io::ErrorKind::NotFound),
        result => panic!("unexpected alias lookup result: {result:?}"),
    }
}

#[test]
fn identical_record_puts_are_no_ops_and_conflicts_preserve_the_existing_bytes() {
    let fixture = Fixture::new();
    let store = fixture.store();
    let capture = record(1, DATASET, vec![]);
    store.put_record(&capture).unwrap();
    store.put_record(&capture).unwrap();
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

    let filesystem = Part::filesystem(&manifest(0o755), None).unwrap();
    let part = fixture.capture_path(capture.id()).join("filesystem");
    let target_entries = fs::read_dir(&target.0).unwrap().count();
    fs::remove_file(&path).unwrap();
    store.put_record(&capture).unwrap();
    symlink(&target.0, &part).unwrap();
    assert!(
        matches!(store.get_capture(capture.id()), Err(StoreError::UnexpectedFileType(path)) if path == part)
    );
    assert!(
        matches!(store.put_capture(&capture, &filesystem, None), Err(StoreError::UnexpectedFileType(path)) if path == part)
    );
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
    let hex_start = edited
        .windows(b"state sha256:".len())
        .position(|bytes| bytes == b"state sha256:")
        .unwrap()
        + b"state sha256:".len();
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

    let state = full_state_digest(&manifest(0o755), ALGORITHM).unwrap();
    let part = Part::filesystem(&manifest(0o755), None)
        .unwrap()
        .digest(ALGORITHM);
    let records: Vec<_> = (0..COUNT)
        .map(|index| {
            CaptureRecord::try_new(
                CaptureId::from_bytes(index.to_be_bytes()),
                DATASET,
                CAPTURED,
                vec![],
                state.clone(),
                part.clone(),
            )
            .unwrap()
        })
        .collect();
    for capture in &records {
        fs::create_dir_all(fixture.capture_path(capture.id())).unwrap();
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
    let unknown = fixture.0.join("captures/unrelated");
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
    assert_eq!(fs::read_dir(fixture.0.join("captures")).unwrap().count(), 1);
    assert_eq!(
        fs::read_dir(fixture.capture_path(id(1))).unwrap().count(),
        2
    );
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
    assert_eq!(fs::read_dir(fixture.0.join("captures")).unwrap().count(), 1);
    assert_eq!(
        fs::read_dir(fixture.capture_path(id(1))).unwrap().count(),
        2
    );
}

#[test]
fn concurrent_complete_writers_can_choose_different_storage_forms() {
    let fixture = Fixture::new();
    let filesystem = Part::filesystem(&manifest(0o755), None).unwrap();
    let capture = capture_part();
    let record = record(1, DATASET, vec![]).with_capture(capture.digest(ALGORITHM));
    let barrier = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        let write = |form| {
            let store = fixture.store().with_part_form(form);
            barrier.wait();
            store.put_capture(&record, &filesystem, Some(&capture))
        };
        let bundle = scope.spawn(move || write(PartForm::Bundle));
        let piecewise = scope.spawn(move || write(PartForm::Piecewise));
        bundle.join().unwrap().unwrap();
        piecewise.join().unwrap().unwrap();
    });
    let loaded = fixture.store().get_capture(record.id()).unwrap();
    assert_eq!(loaded.filesystem, filesystem);
    assert_eq!(loaded.capture, Some(capture));
    assert_eq!(
        fs::read_dir(fixture.capture_path(record.id()))
            .unwrap()
            .count(),
        4
    );
}

#[test]
fn a_damaged_published_record_refuses_to_add_metadata() {
    let fixture = Fixture::new();
    let store = fixture.store();
    let record = record(1, DATASET, vec![]);
    let filesystem = Part::filesystem(&manifest(0o755), None).unwrap();
    store.put_record(&record).unwrap();
    let path = fixture.record_path(record.id());
    fs::write(&path, b"partial record").unwrap();
    assert!(
        matches!(store.put_capture(&record, &filesystem, None), Err(StoreError::Conflict(found)) if found == path)
    );
    assert!(
        !fixture
            .capture_path(record.id())
            .join("filesystem")
            .exists()
    );
}
