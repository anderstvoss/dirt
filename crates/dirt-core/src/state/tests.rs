use std::{collections::BTreeMap, fmt::Write as _, fs, path::Path};

use crate::{
    encoding::{decode_manifest, decode_observations, decode_provenance, decode_record},
    manifest::{
        Entry, EntryKind, EntryPath, HardlinkGroup, ManifestBuilder, ModificationTime, Timestamp,
    },
    observations::ObservationTable,
    part::{Part, PartKind, StoredPart},
};

use super::*;

const ALGORITHM: HashAlgorithm = HashAlgorithm::Sha256;
const WORKED_FULL: &str = include_str!("../../../../docs/spec/vectors/worked-full.txt");
const OWNERSHIP_ONLY: &str = include_str!("../../../../docs/spec/vectors/ownership-only.txt");
const WORKED_PROJECTION: &str = include_str!("../../../../docs/spec/vectors/worked-projection.txt");
const ROOT_RECORD: &str = include_str!("../../../../docs/spec/vectors/record-root.txt");

#[test]
fn every_accepted_vector_matches_its_expected_digests() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/spec/vectors");
    let expected_dir = root.join("digests");
    let mut count = 0;
    for entry in fs::read_dir(&root).unwrap() {
        let path = entry.unwrap().path();
        if path
            .extension()
            .is_none_or(|ext| ext != "txt" && ext != "hex")
        {
            continue;
        }
        let text = fs::read_to_string(&path).unwrap();
        let mut actual = String::new();
        if text.starts_with("dirt-manifest ") {
            let manifest = decode_manifest(&text).unwrap();
            for (kind, digest) in [
                (
                    "content-tree",
                    content_tree_digest(&manifest, ALGORITHM).unwrap().0,
                ),
                (
                    "full-state",
                    full_state_digest(&manifest, ALGORITHM).unwrap().0,
                ),
            ] {
                write_vector_line(&mut actual, kind, &digest);
            }
        } else if text.starts_with("dirt-observations ") {
            let observations = decode_observations(&text).unwrap();
            let empty = decode_manifest("dirt-manifest 1\n").unwrap();
            let part = Part::filesystem(&empty, Some(&observations)).unwrap();
            write_vector_line(
                &mut actual,
                "section-observations",
                &part.section_digest("observations", ALGORITHM).unwrap().0,
            );
        } else if text.starts_with("dirt-provenance ") {
            let part = Part::capture(&decode_provenance(&text).unwrap()).unwrap();
            write_vector_line(
                &mut actual,
                "section-provenance",
                &part.section_digest("provenance", ALGORITHM).unwrap().0,
            );
            write_vector_line(&mut actual, "part-capture", &part.digest(ALGORITHM).0);
        } else if path.extension().is_some_and(|ext| ext == "hex") {
            let part = StoredPart::Bundle(crate::encoding::tests::unhex(&text))
                .decode(PartKind::Filesystem)
                .unwrap();
            for name in ["entries", "evidence"] {
                write_vector_line(
                    &mut actual,
                    &format!("section-{name}"),
                    &part.section_digest(name, ALGORITHM).unwrap().0,
                );
            }
            write_vector_line(&mut actual, "part-filesystem", &part.digest(ALGORITHM).0);
        } else {
            let record = decode_record(&text).unwrap();
            write_vector_line(
                &mut actual,
                "record",
                &record_digest(&record, ALGORITHM).unwrap().0,
            );
        }

        let expected = expected_dir.join(path.with_extension("txt").file_name().unwrap());
        assert_eq!(actual, fs::read_to_string(expected).unwrap(), "{path:?}");
        count += 1;
    }
    let expected_count = fs::read_dir(expected_dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "txt"))
        .count();
    assert_eq!(count, expected_count);
}

fn write_vector_line(out: &mut String, kind: &str, digest: &DigestValue) {
    assert_eq!(digest.schema_version, 1);
    let tag = match digest.algorithm {
        HashAlgorithm::Sha256 => "sha256",
    };
    write!(out, "{kind} {tag}:").unwrap();
    for byte in &digest.bytes {
        write!(out, "{byte:02x}").unwrap();
    }
    out.push('\n');
}

fn build(entries: impl IntoIterator<Item = Entry>) -> Manifest {
    let mut builder = ManifestBuilder::default();
    for entry in entries {
        builder.push(entry);
    }
    builder.build().unwrap()
}

fn digests(manifest: &Manifest) -> (ContentTreeDigest, FullStateDigest) {
    (
        content_tree_digest(manifest, ALGORITHM).unwrap(),
        full_state_digest(manifest, ALGORITHM).unwrap(),
    )
}

#[test]
fn projection_matches_the_spec_example_byte_for_byte() {
    let manifest = decode_manifest(WORKED_FULL).unwrap();
    assert_eq!(encode_content_tree(&manifest).unwrap(), WORKED_PROJECTION);
}

#[test]
fn changing_ownership_keeps_the_content_tree_and_changes_full_state() {
    let (content, full) = digests(&decode_manifest(WORKED_FULL).unwrap());
    let (changed_content, changed_full) = digests(&decode_manifest(OWNERSHIP_ONLY).unwrap());
    assert_eq!(content, changed_content);
    assert_ne!(full, changed_full);
}

#[test]
fn observations_change_only_the_section_part_and_record_digests() {
    let manifest = decode_manifest(WORKED_FULL).unwrap();
    let (content, full) = digests(&manifest);
    let root = decode_record(ROOT_RECORD).unwrap();
    let first = decode_observations(
        "dirt-observations 1\nusers unsupported\ngroups unsupported\nbirth-times supported\nbirth empty 0.000000000\n",
    )
    .unwrap();
    let mut second = first.clone();
    let ObservationTable::Supported(times) = &mut second.birth_times else {
        panic!("expected birth times");
    };
    times.insert(
        manifest.entries()[0].path.clone(),
        Timestamp {
            seconds: 2,
            nanoseconds: 0,
        },
    );

    let make_part = |observations| Part::filesystem(&manifest, observations).unwrap();
    let make_record = |part: &Part| {
        CaptureRecord::try_new(
            root.id(),
            root.dataset(),
            root.captured(),
            vec![],
            full.clone(),
            part.digest(ALGORITHM),
        )
        .unwrap()
    };
    let first_part = make_part(Some(&first));
    let second_part = make_part(Some(&second));
    assert_ne!(
        first_part.section_digest("observations", ALGORITHM),
        second_part.section_digest("observations", ALGORITHM)
    );
    assert_ne!(first_part.digest(ALGORITHM), second_part.digest(ALGORITHM));
    let record = make_record(&make_part(None));
    let first_record = make_record(&first_part);
    let second_record = make_record(&second_part);
    assert_eq!(first_record.state(), second_record.state());
    assert_eq!(first_record.state(), &full);
    assert_eq!(digests(&manifest), (content, full));
    let first_digest = record_digest(&first_record, ALGORITHM).unwrap();
    assert_ne!(
        first_digest,
        record_digest(&second_record, ALGORITHM).unwrap()
    );
    assert_ne!(first_digest, record_digest(&record, ALGORITHM).unwrap());
}

#[test]
fn changing_each_metadata_field_changes_only_full_state() {
    let manifest = decode_manifest(WORKED_PROJECTION).unwrap();
    let (content, full) = digests(&manifest);

    let file = &manifest.entries()[1];
    let mut mode = file.clone();
    mode.metadata.mode = Some(0o644);
    let mut mtime = file.clone();
    mtime.metadata.mtime = Some(ModificationTime {
        seconds: -1,
        nanoseconds: 42,
    });
    let mut xattrs = file.clone();
    xattrs.metadata.xattrs = Some(BTreeMap::from([(b"example".to_vec(), b"value".to_vec())]));
    let mut hardlink = file.clone();
    hardlink.metadata.hardlink_group = Some(HardlinkGroup(b"pair".to_vec()));

    for changed in [mode, mtime, xattrs, hardlink] {
        let variant = build(manifest.entries().iter().map(|entry| {
            if entry.path == changed.path {
                changed.clone()
            } else {
                entry.clone()
            }
        }));
        let (variant_content, variant_full) = digests(&variant);
        assert_eq!(content, variant_content);
        assert_ne!(full, variant_full);
    }
}

#[test]
fn changing_content_changes_both_digests() {
    let manifest = decode_manifest(WORKED_PROJECTION).unwrap();
    let entries = manifest.entries();
    let (content, full) = digests(&manifest);

    let mut size = entries.to_vec();
    let EntryKind::RegularFile { size: bytes, .. } = &mut size[1].kind else {
        panic!("expected regular file");
    };
    *bytes += 1;

    let mut digest = entries.to_vec();
    let EntryKind::RegularFile { digest: value, .. } = &mut digest[1].kind else {
        panic!("expected regular file");
    };
    value.0.bytes[0] ^= 1;

    let mut target = entries.to_vec();
    target[2].kind = EntryKind::Symlink {
        target: b"new/target".to_vec(),
    };

    let mut renamed = entries.to_vec();
    renamed[1].path = EntryPath::new(vec![b"renamed".to_vec()]).unwrap();

    let mut added = entries.to_vec();
    added.push(Entry {
        path: EntryPath::new(vec![b"another-empty".to_vec()]).unwrap(),
        ..entries[0].clone()
    });

    for changed in [size, digest, target, renamed, added] {
        let (variant_content, variant_full) = digests(&build(changed));
        assert_ne!(content, variant_content);
        assert_ne!(full, variant_full);
    }
}

#[test]
fn prefixes_separate_all_three_domains_even_for_the_same_bytes() {
    let manifest = decode_manifest(WORKED_PROJECTION).unwrap();
    let record = decode_record(ROOT_RECORD).unwrap();
    let (content, full) = digests(&manifest);
    let record_on_manifest_bytes = hash(ALGORITHM, RECORD_V1_PREFIX, WORKED_PROJECTION);

    assert_ne!(content.0.bytes, full.0.bytes);
    assert_ne!(content.0.bytes, record_on_manifest_bytes.bytes);
    assert_ne!(full.0.bytes, record_on_manifest_bytes.bytes);

    let record = record_digest(&record, ALGORITHM).unwrap();
    assert_ne!(record.0.bytes, content.0.bytes);
    assert_ne!(record.0.bytes, full.0.bytes);
}

#[test]
fn insertion_order_does_not_affect_manifest_digests() {
    let manifest = decode_manifest(WORKED_FULL).unwrap();
    let forward = build(manifest.entries().iter().cloned());
    let reverse = build(manifest.entries().iter().rev().cloned());
    assert_eq!(digests(&forward), digests(&reverse));
}

#[test]
fn unrepresentable_objects_return_the_canonical_encoding_error() {
    let manifest = decode_manifest(WORKED_FULL).unwrap();
    let mut bad_time = manifest.entries().to_vec();
    bad_time[0].metadata.mtime = Some(ModificationTime {
        seconds: 0,
        nanoseconds: 1_000_000_000,
    });

    let mut bad_digest = manifest.entries().to_vec();
    let EntryKind::RegularFile { digest, .. } = &mut bad_digest[1].kind else {
        panic!("expected regular file");
    };
    digest.0.bytes.pop();

    for entries in [bad_time, bad_digest] {
        let invalid = build(entries);
        let error = encode_manifest(&invalid).unwrap_err();
        assert_eq!(content_tree_digest(&invalid, ALGORITHM), Err(error));
        assert_eq!(full_state_digest(&invalid, ALGORITHM), Err(error));
    }

    let record = decode_record(ROOT_RECORD).unwrap();
    let mut state = record.state().clone();
    state.0.schema_version = 2;
    let invalid = CaptureRecord::try_new(
        record.id(),
        record.dataset(),
        record.captured(),
        vec![],
        state,
        record.filesystem().clone(),
    )
    .unwrap();
    let error = encode_record(&invalid).unwrap_err();
    assert_eq!(record_digest(&invalid, ALGORITHM), Err(error));
}
