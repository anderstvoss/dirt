use crate::{
    encoding::{DecodeErrorKind, decode_manifest, decode_observations},
    hash::HashAlgorithm,
    identity::{CaptureId, DatasetId},
    manifest::Timestamp,
};

use super::*;

const ALGORITHM: HashAlgorithm = HashAlgorithm::Sha256;

fn manifest() -> Manifest {
    decode_manifest("dirt-manifest 1\na d owner=1000:0\na/b d owner=0:1000\na-b d\n").unwrap()
}

fn observations() -> Observations {
    decode_observations(
        "dirt-observations 1\nusers supported\nuser 1000 name=user-a\ngroups supported\ngroup 1000 name=group-a\nbirth-times supported\nbirth a/b 0.000000000\n",
    )
    .unwrap()
}

fn record(manifest: &Manifest, filesystem: &Part) -> CaptureRecord {
    CaptureRecord::try_new(
        CaptureId::from_bytes([1; 16]),
        DatasetId::from_bytes([2; 16]),
        Timestamp {
            seconds: -1,
            nanoseconds: 123_456_789,
        },
        vec![],
        full_state_digest(manifest, ALGORITHM).unwrap(),
        filesystem.digest(ALGORITHM),
    )
    .unwrap()
}

fn validate_observation_fixture(
    manifest: &Manifest,
    observations: Option<&Observations>,
) -> Result<CaptureMetadata, CaptureError> {
    let filesystem = Part::filesystem(manifest, observations).unwrap();
    validate_capture(&record(manifest, &filesystem), &filesystem, None)
}

#[test]
fn accepts_partial_tables_and_observations_with_unsupported_sections() {
    let manifest = manifest();
    let partial = observations();
    let unsupported = decode_observations(
        "dirt-observations 1\nusers unsupported\ngroups unsupported\nbirth-times unsupported\n",
    )
    .unwrap();
    for observations in [None, Some(&partial), Some(&unsupported)] {
        let verified = validate_observation_fixture(&manifest, observations).unwrap();
        assert_eq!(verified.manifest, manifest);
        assert_eq!(verified.observations.as_ref(), observations);
    }
    let error = decode_observations(
        "dirt-observations 1\nusers unsupported\ngroups unsupported\nbirth-times unsupported\nbirth a/b 0.000000000\n",
    )
    .unwrap_err();
    assert_eq!(error.reason, DecodeErrorKind::Field);
    assert_eq!(error.line, 5);
}

#[test]
fn rejects_a_different_manifest_digest() {
    let manifest = manifest();
    let changed = decode_manifest("dirt-manifest 1\na d\n").unwrap();
    let filesystem = Part::filesystem(&changed, None).unwrap();
    let record = record(&manifest, &filesystem);
    assert_eq!(
        validate_capture(&record, &filesystem, None),
        Err(CaptureError::StateDigestMismatch {
            expected: record.state().clone(),
            actual: full_state_digest(&changed, ALGORITHM).unwrap(),
        })
    );
}

#[test]
fn requires_the_record_and_capture_part_to_agree_on_presence() {
    let manifest = manifest();
    let filesystem = Part::filesystem(&manifest, None).unwrap();
    let part = Part::from_sections(PartKind::Capture, [("future", "future 1\n")]).unwrap();
    let without = record(&manifest, &filesystem);
    let with = without.clone().with_capture(part.digest(ALGORITHM));
    assert_eq!(
        validate_capture(&with, &filesystem, None),
        Err(CaptureError::MissingCapturePart)
    );
    assert_eq!(
        validate_capture(&without, &filesystem, Some(&part)),
        Err(CaptureError::UnexpectedCapturePart)
    );
    assert!(validate_capture(&with, &filesystem, Some(&part)).is_ok());
    let changed = Part::from_sections(PartKind::Capture, [("future", "future 2\n")]).unwrap();
    assert_eq!(
        validate_capture(&with, &filesystem, Some(&changed)),
        Err(CaptureError::PartDigestMismatch {
            kind: PartKind::Capture,
            expected: part.digest(ALGORITHM),
            actual: changed.digest(ALGORITHM),
        })
    );
}

#[test]
fn rejects_a_different_filesystem_part_digest() {
    let manifest = manifest();
    let original = observations();
    let changed = Observations {
        users: ObservationTable::Unsupported,
        ..original.clone()
    };
    let expected = Part::filesystem(&manifest, Some(&original)).unwrap();
    let actual = Part::filesystem(&manifest, Some(&changed)).unwrap();
    let record = record(&manifest, &expected);
    assert_eq!(
        validate_capture(&record, &actual, None),
        Err(CaptureError::PartDigestMismatch {
            kind: PartKind::Filesystem,
            expected: expected.digest(ALGORITHM),
            actual: actual.digest(ALGORITHM),
        })
    );
}

#[test]
fn rejects_excluded_directory_and_any_captured_descendants() {
    let manifest = manifest();
    let filesystem = Part::filesystem(&manifest, None).unwrap();
    let mut provenance =
        decode_provenance(include_str!("../../../../docs/spec/vectors/provenance.txt")).unwrap();
    let excluded = manifest.entries()[0].path.clone();
    provenance.exclusions = [excluded.clone()].into();
    let part = Part::capture(&provenance).unwrap();
    let record = record(&manifest, &filesystem).with_capture(part.digest(ALGORITHM));
    assert_eq!(
        validate_capture(&record, &filesystem, Some(&part)),
        Err(CaptureError::ExcludedEntry(excluded))
    );
}

#[test]
fn rejects_a_manifest_entry_at_a_skipped_socket_path() {
    let manifest = manifest();
    let filesystem = Part::filesystem(&manifest, None).unwrap();
    let mut provenance =
        decode_provenance(include_str!("../../../../docs/spec/vectors/provenance.txt")).unwrap();
    provenance.exclusions.clear();
    let path = manifest.entries()[0].path.clone();
    provenance
        .limits
        .insert(crate::provenance::DeclaredLimit::SocketSkipped(
            path.clone(),
        ));
    let part = Part::capture(&provenance).unwrap();
    let record = record(&manifest, &filesystem).with_capture(part.digest(ALGORITHM));
    assert_eq!(
        validate_capture(&record, &filesystem, Some(&part)),
        Err(CaptureError::SkippedSocketEntry(path))
    );
}

#[test]
fn rejects_a_birth_time_for_an_absent_entry() {
    let manifest = manifest();
    let path = EntryPath::new(vec![b"a".to_vec(), b"absent".to_vec()]).unwrap();
    let observations = Observations {
        birth_times: ObservationTable::Supported(
            [(
                path.clone(),
                Timestamp {
                    seconds: 0,
                    nanoseconds: 0,
                },
            )]
            .into(),
        ),
        ..observations()
    };
    assert_eq!(
        validate_observation_fixture(&manifest, Some(&observations)),
        Err(CaptureError::UnknownBirthTimePath(path))
    );
}

#[test]
fn rejects_user_and_group_rows_when_the_id_is_used_only_in_the_other_role() {
    let manifest = decode_manifest("dirt-manifest 1\na d owner=1000:0\n").unwrap();
    let users = Observations {
        users: ObservationTable::Supported([(0, b"user-a".to_vec())].into()),
        groups: ObservationTable::Unsupported,
        birth_times: ObservationTable::Unsupported,
    };
    let groups = Observations {
        users: ObservationTable::Unsupported,
        groups: ObservationTable::Supported([(1000, b"group-a".to_vec())].into()),
        birth_times: ObservationTable::Unsupported,
    };
    for (observations, expected) in [
        (users, CaptureError::UnusedUserId(0)),
        (groups, CaptureError::UnusedGroupId(1000)),
    ] {
        assert_eq!(
            validate_observation_fixture(&manifest, Some(&observations)),
            Err(expected)
        );
    }
}

#[test]
fn root_birth_and_owner_observations_bind_to_explicit_root() {
    let observations = decode_observations(include_str!(
        "../../../../docs/spec/vectors/observations-root-birth.txt"
    ))
    .unwrap();
    let implicit = decode_manifest("dirt-manifest 1\nchild d\n").unwrap();
    assert!(
        matches!(validate_observation_fixture(&implicit, Some(&observations)),
        Err(CaptureError::UnknownBirthTimePath(path)) if path.is_root())
    );
    let explicit = decode_manifest("dirt-manifest 1\n/ d owner=1000:1000\nchild d\n").unwrap();
    validate_observation_fixture(&explicit, Some(&observations)).unwrap();
    let owners = decode_observations("dirt-observations 1\nusers supported\nuser 1000 name=alice\ngroups supported\ngroup 1000 name=group\nbirth-times unsupported\n").unwrap();
    validate_observation_fixture(&explicit, Some(&owners)).unwrap();
}
