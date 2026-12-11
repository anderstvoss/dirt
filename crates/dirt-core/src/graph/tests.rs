use super::*;
use crate::{
    digest::DigestValue,
    encoding::{EncodeError, encode_record},
    hash::HashAlgorithm,
    identity::RepositoryId,
    state::record_digest,
};

fn id(n: u8) -> CaptureId {
    CaptureId::from_random_bytes([n; 16])
}

fn dataset() -> DatasetId {
    DatasetId::from_random_bytes([1; 16])
}

const CAPTURED: Timestamp = Timestamp {
    seconds: -1,
    nanoseconds: 123_456_789,
};

fn record(n: u8, parents: &[u8]) -> CaptureRecord {
    CaptureRecord::try_new(
        id(n),
        dataset(),
        CAPTURED,
        parents.iter().copied().map(id).collect(),
        FullStateDigest(DigestValue {
            algorithm: HashAlgorithm::Sha256,
            schema_version: 1,
            bytes: vec![7],
        }),
        PartDigest(HashAlgorithm::Sha256.hasher(1).finalize()),
    )
    .unwrap()
}

#[test]
fn equal_state_captures_branch_from_an_earlier_base() {
    let base = record(4, &[]);
    let linear = record(2, &[4]);
    let branch = record(3, &[4]);
    assert_eq!(linear.state(), branch.state());
    assert_ne!(linear.id(), branch.id());

    let catalog = Catalog::rebuild(dataset(), [base, linear, branch, record(9, &[])]).unwrap();
    assert_eq!(catalog.roots().collect::<Vec<_>>(), [id(4), id(9)]);
    assert_eq!(catalog.children(id(4)).collect::<Vec<_>>(), [id(2), id(3)]);
    assert_eq!(catalog.topological_order(), [id(4), id(2), id(3), id(9)]);
}

#[test]
fn late_parent_resolves_without_rewriting_ancestry() {
    let child = record(1, &[9]);
    let mut catalog = Catalog::rebuild(dataset(), [child.clone()]).unwrap();
    assert_eq!(catalog.roots().next(), None);
    assert_eq!(catalog.record(id(9)), None);
    assert_eq!(catalog.parents(id(1)), Some([id(9)].as_slice()));
    assert_eq!(catalog.children(id(9)).collect::<Vec<_>>(), [id(1)]);
    assert_eq!(catalog.unresolved_parents().collect::<Vec<_>>(), [id(9)]);
    assert_eq!(catalog.ancestors(id(1)), Some(BTreeSet::from([id(9)])));
    assert_eq!(catalog.topological_order(), [id(1)]);

    catalog.insert(record(9, &[6])).unwrap();
    assert_eq!(catalog.unresolved_parents().collect::<Vec<_>>(), [id(6)]);
    catalog.insert(record(6, &[])).unwrap();
    assert_eq!(catalog.unresolved_parents().next(), None);
    assert_eq!(catalog.record(id(1)), Some(&child));
    assert_eq!(
        catalog.ancestors(id(1)),
        Some(BTreeSet::from([id(6), id(9)]))
    );
    assert_eq!(catalog.topological_order(), [id(6), id(9), id(1)]);
}

#[test]
fn identical_replay_is_idempotent_and_conflicts_are_atomic() {
    let original = record(3, &[2, 1]);
    let mut catalog = Catalog::rebuild(
        dataset(),
        [original.clone(), record(1, &[]), record(2, &[])],
    )
    .unwrap();
    let before = catalog.clone();
    catalog.insert(original.clone()).unwrap();
    assert_eq!(catalog, before);
    assert_eq!(catalog.parents(id(3)), Some([id(2), id(1)].as_slice()));
    assert_eq!(catalog.topological_order(), [id(1), id(2), id(3)]);

    assert_eq!(
        catalog.insert(record(3, &[1, 2])),
        Err(CatalogError::ConflictingRecord(id(3)))
    );
    let mut different_state = original;
    different_state.state.0.bytes.push(8);
    assert_eq!(
        catalog.insert(different_state),
        Err(CatalogError::ConflictingRecord(id(3)))
    );
    assert_eq!(catalog, before);
}

#[test]
fn foreign_dataset_is_rejected_without_mutation() {
    let mut catalog = Catalog::new(dataset());
    let mut foreign = record(1, &[]);
    foreign.dataset = DatasetId::from_random_bytes([2; 16]);
    let expected = CatalogError::WrongDataset {
        expected: dataset(),
        actual: foreign.dataset(),
    };
    assert_eq!(catalog.insert(foreign), Err(expected));
    assert_eq!(catalog, Catalog::new(dataset()));
}

#[test]
fn self_cycle_and_late_cycle_are_rejected_without_mutation() {
    let mut catalog = Catalog::rebuild(dataset(), [record(1, &[2]), record(2, &[3])]).unwrap();
    let before = catalog.clone();
    for (n, parents) in [(4, [4]), (3, [1])] {
        assert_eq!(
            catalog.insert(record(n, &parents)),
            Err(CatalogError::Cycle(id(n)))
        );
        assert_eq!(catalog, before);
    }
    catalog.insert(record(3, &[])).unwrap();
    assert_eq!(catalog.topological_order(), [id(3), id(2), id(1)]);
}

#[test]
fn every_delivery_order_for_a_small_dag_matches_incremental() {
    fn permute(records: &mut [CaptureRecord], next: usize, expected: &Catalog) {
        if next == records.len() {
            let rebuilt = Catalog::rebuild(dataset(), records.iter().cloned()).unwrap();
            assert_eq!(&rebuilt, expected);
            assert_eq!(rebuilt.topological_order(), expected.topological_order());
            return;
        }
        for index in next..records.len() {
            records.swap(next, index);
            permute(records, next + 1, expected);
            records.swap(next, index);
        }
    }

    let mut records = [
        record(2, &[4]),
        record(1, &[2, 3]),
        record(4, &[]),
        record(3, &[]),
        record(5, &[1, 9]),
    ];
    let mut expected = Catalog::new(dataset());
    for capture in records.iter().cloned() {
        expected.insert(capture).unwrap();
    }
    assert_eq!(
        expected.topological_order(),
        [id(3), id(4), id(2), id(1), id(5)]
    );
    permute(&mut records, 0, &expected);
}

#[test]
fn larger_dag_replays_after_fixed_seed_shuffles() {
    let records: Vec<_> = (0..96)
        .map(|n| match n {
            0 | 1 => record(n, &[]),
            _ => record(n, &[n / 2, n / 2 - 1]),
        })
        .collect();
    let expected = Catalog::rebuild(dataset(), records.iter().cloned()).unwrap();
    let mut seed = 42_u32;
    let mut shuffled = records;
    for _ in 0..16 {
        for end in (1..96_u32).rev() {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            shuffled.swap(end as usize, (seed % (end + 1)) as usize);
        }
        let rebuilt = Catalog::rebuild(dataset(), shuffled.iter().cloned()).unwrap();
        assert_eq!(rebuilt, expected);
        assert_eq!(rebuilt.topological_order(), expected.topological_order());
    }
}

#[test]
fn context_placement_and_locator_changes_preserve_identity() {
    let capture = record(1, &[]);
    let mut catalog = Catalog::rebuild(dataset(), [capture.clone()]).unwrap();
    let before = catalog.clone();
    // Simulate two observations paired with the same capture record.
    let observation = |n| {
        (
            capture.clone(),
            CaptureContext {
                source_workspace: Some(WorkspaceId::from_bytes([n; 16])),
                provenance: Some(format!("fixture observation {n}")),
            },
            RepositoryId::from_random_bytes([n; 16]),
            format!("fixture locator {n}"),
        )
    };
    let (original_record, original_context, original_placement, original_locator) = observation(1);
    let (new_record, new_context, new_placement, new_locator) = observation(2);
    assert_ne!(
        original_context.source_workspace,
        new_context.source_workspace
    );
    assert_ne!(original_context.provenance, new_context.provenance);
    assert_ne!(original_placement, new_placement);
    assert_ne!(original_locator, new_locator);
    assert_eq!(original_record, new_record);
    catalog.insert(new_record).unwrap();
    assert_eq!(catalog, before);
    assert_eq!(catalog.record(id(1)).unwrap().state(), capture.state());
}

#[test]
fn repeated_parent_is_rejected_without_changing_the_catalog() {
    let parent = record(1, &[]);
    let mut catalog = Catalog::rebuild(dataset(), [parent]).unwrap();
    let before = catalog.clone();
    let mut invalid = record(3, &[2, 1]);
    invalid.parents.push(id(2));
    assert_eq!(
        catalog.insert(invalid),
        Err(CatalogError::RepeatedParent {
            capture: id(3),
            parent: id(2)
        }),
    );
    assert_eq!(catalog, before);
}

#[test]
fn rebuild_rejects_repeated_parents() {
    let mut invalid = record(2, &[1]);
    invalid.parents.push(id(1));
    assert_eq!(
        Catalog::rebuild(dataset(), [record(1, &[]), invalid]),
        Err(CatalogError::RepeatedParent {
            capture: id(2),
            parent: id(1)
        }),
    );
}

#[test]
fn encoder_and_record_digest_reject_unvalidated_repeated_parents() {
    let mut invalid = record(2, &[1]);
    invalid.parents.push(id(1));
    let expected = EncodeError::Record(CatalogError::RepeatedParent {
        capture: id(2),
        parent: id(1),
    });
    assert_eq!(encode_record(&invalid), Err(expected));
    assert_eq!(
        record_digest(&invalid, HashAlgorithm::Sha256),
        Err(expected)
    );
}

#[test]
fn checked_constructor_rejects_repeated_parents() {
    let root = record(1, &[]);
    assert_eq!(
        CaptureRecord::try_new(
            id(2),
            dataset(),
            CAPTURED,
            vec![id(1), id(1)],
            root.state().clone(),
            root.filesystem().clone(),
        ),
        Err(CatalogError::RepeatedParent {
            capture: id(2),
            parent: id(1)
        }),
    );
    assert_eq!(
        CaptureRecord::try_new(
            id(2),
            dataset(),
            CAPTURED,
            vec![id(1)],
            root.state().clone(),
            root.filesystem().clone(),
        ),
        Ok(record(2, &[1])),
    );
}

#[test]
fn records_alone_reconstruct_the_complete_tree() {
    let records = [
        record(1, &[5, 4]),
        record(4, &[]),
        record(5, &[8]),
        record(8, &[]),
    ];
    let catalog = Catalog::rebuild(dataset(), records.clone()).unwrap();

    assert_eq!(catalog.roots().collect::<Vec<_>>(), [id(4), id(8)]);
    for capture in &records {
        assert_eq!(catalog.parents(capture.id()), Some(capture.parents()));
    }
    assert_eq!(catalog.parents(id(1)), Some([id(5), id(4)].as_slice()));
    assert_eq!(catalog.topological_order(), [id(4), id(8), id(5), id(1)]);
    assert_eq!(catalog.unresolved_parents().next(), None);
}
