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

fn record(manifest: &Manifest, observations: Option<&Observations>) -> CaptureRecord {
    let record = CaptureRecord::try_new(
        CaptureId::from_bytes([1; 16]),
        DatasetId::from_bytes([2; 16]),
        Timestamp {
            seconds: -1,
            nanoseconds: 123_456_789,
        },
        vec![],
        full_state_digest(manifest, ALGORITHM).unwrap(),
    )
    .unwrap();
    match observations {
        Some(observations) => {
            record.with_observations(observations_digest(observations, ALGORITHM).unwrap())
        }
        None => record,
    }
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
        assert_eq!(
            validate_capture(
                &record(&manifest, observations),
                &manifest,
                observations,
                None
            ),
            Ok(())
        );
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
    let record = record(&manifest, None);
    let changed = decode_manifest("dirt-manifest 1\na d\n").unwrap();
    assert_eq!(
        validate_capture(&record, &changed, None, None),
        Err(CaptureError::StateDigestMismatch {
            expected: record.state().clone(),
            actual: full_state_digest(&changed, ALGORITHM).unwrap(),
        })
    );
}

#[test]
fn requires_the_record_and_observations_object_to_agree_on_presence() {
    let manifest = manifest();
    let observations = observations();
    let with = record(&manifest, Some(&observations));
    let without = record(&manifest, None);
    assert_eq!(
        validate_capture(&with, &manifest, None, None),
        Err(CaptureError::MissingObservations)
    );
    assert_eq!(
        validate_capture(&without, &manifest, Some(&observations), None),
        Err(CaptureError::UnexpectedObservations)
    );
}

#[test]
fn rejects_a_different_observations_digest() {
    let manifest = manifest();
    let original = observations();
    let changed = Observations {
        users: ObservationTable::Unsupported,
        ..original.clone()
    };
    let record = record(&manifest, Some(&original));
    assert_eq!(
        validate_capture(&record, &manifest, Some(&changed), None),
        Err(CaptureError::ObservationsDigestMismatch {
            expected: observations_digest(&original, ALGORITHM).unwrap(),
            actual: observations_digest(&changed, ALGORITHM).unwrap(),
        })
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
        validate_capture(
            &record(&manifest, Some(&observations)),
            &manifest,
            Some(&observations),
            None,
        ),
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
            validate_capture(
                &record(&manifest, Some(&observations)),
                &manifest,
                Some(&observations),
                None,
            ),
            Err(expected)
        );
    }
}

#[test]
fn validates_provenance_reference_and_excluded_paths_without_observations() {
    let manifest = manifest();
    let mut provenance = crate::encoding::decode_provenance(include_str!(
        "../../../../docs/spec/vectors/provenance.txt"
    ))
    .unwrap();
    provenance.exclusions.clear();
    let plain = record(&manifest, None);
    let linked = plain
        .clone()
        .with_provenance(provenance_digest(&provenance, ALGORITHM).unwrap());
    assert_eq!(
        validate_capture(&linked, &manifest, None, Some(&provenance)),
        Ok(())
    );
    assert_eq!(
        validate_capture(&linked, &manifest, None, None),
        Err(CaptureError::MissingProvenance)
    );
    assert_eq!(
        validate_capture(&plain, &manifest, None, Some(&provenance)),
        Err(CaptureError::UnexpectedProvenance)
    );
    let mut changed = provenance;
    let excluded = manifest.entries()[0].path.clone();
    changed.exclusions.insert(excluded.clone());
    assert!(matches!(
        validate_capture(&linked, &manifest, None, Some(&changed)),
        Err(CaptureError::ProvenanceDigestMismatch { .. })
    ));
    let relinked = plain.with_provenance(provenance_digest(&changed, ALGORITHM).unwrap());
    assert_eq!(
        validate_capture(&relinked, &manifest, None, Some(&changed)),
        Err(CaptureError::ExcludedEntryPresent(excluded))
    );
}
