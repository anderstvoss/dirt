use std::{collections::BTreeSet, fs, path::Path, str};

use crate::{
    digest::{ContentDigest, FullStateDigest, PartDigest},
    graph::{CaptureRecord, Catalog},
    identity::{CaptureId, DatasetId},
    manifest::{
        Entry, EntryKind, EntryMetadata, EntryPath, HardlinkGroup, Manifest, ManifestBuilder,
        ModificationTime, Ownership, Timestamp,
    },
    observations::ObservationTable,
    part::{PartForm, PartKind, StoredPart},
};

use super::*;

const INDEX: &str = include_str!("../../../../docs/spec/vectors/README.md");

pub(crate) fn unhex(file: &str) -> Vec<u8> {
    let (pairs, remainder) = file.strip_suffix('\n').unwrap().as_bytes().as_chunks::<2>();
    assert!(remainder.is_empty(), "odd number of hex digits");
    pairs
        .iter()
        .map(|pair| u8::from_str_radix(str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}

fn assert_canonical_vector(name: &str, file: &str, extension: Option<&str>) {
    if extension == Some("hex") {
        let bytes = unhex(file);
        let decoded = StoredPart::Bundle(bytes.clone())
            .decode(PartKind::Filesystem)
            .unwrap();
        assert_eq!(
            decoded.store(PartForm::Bundle),
            StoredPart::Bundle(bytes),
            "{name}"
        );
        return;
    }
    let canonical = if file.starts_with("dirt-manifest ") {
        encode_manifest(&decode_manifest(file).unwrap_or_else(|error| panic!("{name}: {error}")))
    } else if file.starts_with("dirt-observations ") {
        encode_observations(
            &decode_observations(file).unwrap_or_else(|error| panic!("{name}: {error}")),
        )
    } else if file.starts_with("dirt-provenance ") {
        encode_provenance(
            &decode_provenance(file).unwrap_or_else(|error| panic!("{name}: {error}")),
        )
    } else {
        encode_record(&decode_record(file).unwrap_or_else(|error| panic!("{name}: {error}")))
    };
    assert_eq!(canonical.unwrap(), file, "{name}");
}

#[test]
fn all_indexed_vectors_match() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/spec/vectors");
    let mut files = BTreeSet::new();
    for line in INDEX.lines().filter_map(|line| line.strip_prefix("| ")) {
        let columns: Vec<_> = line.trim_end_matches(" |").split(" | ").collect();
        let name = columns[0];
        let extension = Path::new(name).extension().and_then(|ext| ext.to_str());
        if !matches!(extension, Some("txt" | "hex")) {
            continue;
        }
        assert!(files.insert(root.join(name)), "{name} indexed twice");
        let file = fs::read_to_string(root.join(name)).unwrap();
        if let [_, _] = columns.as_slice() {
            assert_canonical_vector(name, &file, extension);
            continue;
        }

        let [_, object, expected, line, _] = columns.as_slice() else {
            panic!("{name}: bad index row")
        };
        let bytes = if extension == Some("hex") {
            unhex(&file)
        } else {
            file.into_bytes()
        };
        let expected_line = line.parse::<usize>().unwrap();
        if *expected == "Utf8" {
            let error = str::from_utf8(&bytes).unwrap_err();
            let line = bytes[..error.valid_up_to()]
                .split(|&byte| byte == b'\n')
                .count();
            assert_eq!(line, expected_line, "{name}");
            continue;
        }
        let text = str::from_utf8(&bytes).unwrap();
        let error = match *object {
            "manifest" => decode_manifest(text).expect_err(name),
            "record" => decode_record(text).expect_err(name),
            "provenance" => decode_provenance(text).expect_err(name),
            "observations" => decode_observations(text).expect_err(name),
            _ => panic!("{name}: unknown object in index"),
        };
        let reason = match &error.reason {
            Kind::Path(_) => "Path".to_owned(),
            Kind::Manifest(error) => match error {
                crate::manifest::ManifestError::MissingParent { .. } => "MissingParent".to_owned(),
                crate::manifest::ManifestError::ParentNotDirectory { .. } => {
                    "ParentNotDirectory".to_owned()
                }
                crate::manifest::ManifestError::HardlinkOnNonRegularFile(_) => {
                    "HardlinkOnNonRegularFile".to_owned()
                }
                crate::manifest::ManifestError::InconsistentHardlinkGroup { .. } => {
                    "InconsistentHardlinkGroup".to_owned()
                }
                crate::manifest::ManifestError::InvalidDeviceNumber(_) => {
                    "InvalidDeviceNumber".to_owned()
                }
                crate::manifest::ManifestError::InvalidAttribute { .. } => {
                    "InvalidAttribute".to_owned()
                }
                _ => panic!("{name}: unexpected manifest error {error:?}"),
            },
            other => format!("{other:?}"),
        };
        assert_eq!(reason, *expected, "{name}");
        assert_eq!(error.line, expected_line, "{name}");
    }
    for directory in [&root, &root.join("invalid")] {
        for entry in fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path
                .extension()
                .is_some_and(|ext| ext == "txt" || ext == "hex")
            {
                assert!(files.remove(&path), "unindexed vector: {path:?}");
            }
        }
    }
    assert!(files.is_empty());
}

#[test]
fn every_byte_pair_round_trips() {
    for set in [EscapeSet::NameOrKey, EscapeSet::Value] {
        for pair in 0..=u16::MAX {
            let raw = pair.to_be_bytes();
            let mut encoded = String::new();
            escape(&mut encoded, &raw, set);
            assert_eq!(unescape(&encoded, set).unwrap(), raw);
        }
    }
}

/// Deterministic generator for varied byte strings with no dependency or entropy.
struct Generate(u64);

impl Generate {
    fn bytes<const N: usize>(&mut self) -> [u8; N] {
        std::array::from_fn(|_| {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0.to_le_bytes()[0]
        })
    }

    fn raw(&mut self) -> Vec<u8> {
        let [length] = self.bytes();
        (0..length % 20).map(|_| self.bytes::<1>()[0]).collect()
    }

    fn digest(&mut self) -> DigestValue {
        DigestValue {
            algorithm: HashAlgorithm::Sha256,
            schema_version: 1,
            bytes: self.bytes::<32>().to_vec(),
        }
    }
}

fn build(entries: impl IntoIterator<Item = Entry>) -> Manifest {
    let mut builder = ManifestBuilder::default();
    for entry in entries {
        builder.push(entry);
    }
    builder.build().unwrap()
}

#[test]
fn generated_manifests_round_trip_independent_of_push_order() {
    let mut generate = Generate(7129);
    for case in 0..512 {
        let mut entries = vec![Entry {
            path: EntryPath::new(vec![b"a".to_vec()]).unwrap(),
            kind: EntryKind::Directory,
            metadata: EntryMetadata::default(),
        }];
        for suffix in b'b'..=b'e' {
            let mut name = vec![suffix, 0xff];
            name.extend(
                generate
                    .raw()
                    .into_iter()
                    .filter(|b| !matches!(b, 0 | b'/')),
            );
            let kind = match (case + usize::from(suffix)) % 3 {
                0 => EntryKind::Directory,
                1 => EntryKind::RegularFile {
                    size: u64::from_le_bytes(generate.bytes()),
                    digest: ContentDigest(generate.digest()),
                },
                _ => EntryKind::Symlink {
                    target: generate.raw(),
                },
            };
            let [flags] = generate.bytes();
            let file = matches!(kind, EntryKind::RegularFile { .. });
            entries.push(Entry {
                path: EntryPath::new(vec![b"a".to_vec(), name]).unwrap(),
                kind,
                metadata: EntryMetadata {
                    mode: (flags & 1 != 0).then(|| u32::from_le_bytes(generate.bytes())),
                    owner: (flags & 16 != 0).then(|| Ownership {
                        uid: u32::from_le_bytes(generate.bytes()),
                        gid: u32::from_le_bytes(generate.bytes()),
                    }),
                    mtime: (flags & 2 != 0).then(|| ModificationTime {
                        seconds: i64::from_le_bytes(generate.bytes()),
                        nanoseconds: u32::from_le_bytes(generate.bytes()) % 1_000_000_000,
                    }),
                    xattrs: (flags & 4 != 0).then(|| {
                        (0..flags % 4)
                            .map(|_| (generate.raw(), generate.raw()))
                            .collect()
                    }),
                    extended: std::collections::BTreeMap::new(),
                    hardlink_group: (flags & 8 != 0 && file).then(|| {
                        let mut key = vec![suffix];
                        key.extend(generate.raw());
                        HardlinkGroup(key)
                    }),
                },
            });
        }
        let manifest = build(entries.iter().cloned());
        let canonical = encode_manifest(&manifest).unwrap();
        assert_eq!(decode_manifest(&canonical).unwrap(), manifest);
        assert_eq!(
            encode_manifest(&build(entries.into_iter().rev())).unwrap(),
            canonical
        );
    }
}

#[test]
fn ownership_round_trips_at_the_unsigned_bounds() {
    let owned = "dirt-manifest 1\na d owner=0:4294967295\nb d\n";
    let manifest = decode_manifest(owned).unwrap();
    assert_eq!(
        manifest.entries()[0].metadata.owner,
        Some(Ownership {
            uid: 0,
            gid: u32::MAX,
        })
    );
    assert_eq!(manifest.entries()[1].metadata.owner, None);
    assert_eq!(encode_manifest(&manifest).unwrap(), owned);
}

#[test]
fn observations_distinguish_availability_missing_keys_and_recorded_bytes() {
    let availability = include_str!("../../../../docs/spec/vectors/observations-availability.txt");
    let observations = decode_observations(availability).unwrap();
    let ObservationTable::Supported(users) = observations.users else {
        panic!("expected supported users");
    };
    assert!(users.is_empty());
    assert_eq!(observations.groups, ObservationTable::Unsupported);
    assert_eq!(observations.birth_times, ObservationTable::Unsupported);

    let populated = include_str!("../../../../docs/spec/vectors/observations.txt");
    let observations = decode_observations(populated).unwrap();
    let ObservationTable::Supported(users) = &observations.users else {
        panic!("expected supported users");
    };
    let ObservationTable::Supported(groups) = &observations.groups else {
        panic!("expected supported groups");
    };
    assert_eq!(users[&2], b"user/a");
    assert_eq!(users[&10], b"user-a\xff");
    assert_eq!(groups[&0], b"");
    assert!(!groups.contains_key(&1));
    assert_eq!(encode_observations(&observations).unwrap(), populated);
}

#[test]
fn observations_encoder_rejects_an_invalid_nanosecond_offset() {
    let mut observations = decode_observations(
        "dirt-observations 1\nusers unsupported\ngroups unsupported\nbirth-times supported\n",
    )
    .unwrap();
    observations.birth_times = ObservationTable::Supported(
        [(
            EntryPath::new(vec![b"a".to_vec()]).unwrap(),
            Timestamp {
                seconds: 0,
                nanoseconds: 1_000_000_000,
            },
        )]
        .into(),
    );
    assert_eq!(
        encode_observations(&observations),
        Err(EncodeError::NanosecondOffset(1_000_000_000))
    );
}

#[test]
fn generated_records_round_trip() {
    let mut generate = Generate(8239);
    for count in (0..12).cycle().take(512) {
        let id = CaptureId::from_bytes(generate.bytes());
        let dataset = DatasetId::from_bytes(generate.bytes());
        let parents = (0..count)
            .map(|_| CaptureId::from_bytes(generate.bytes()))
            .collect();
        let captured = Timestamp {
            seconds: i64::from_le_bytes(generate.bytes()),
            nanoseconds: u32::from_le_bytes(generate.bytes()) % 1_000_000_000,
        };
        let record = CaptureRecord::try_new(
            id,
            dataset,
            captured,
            parents,
            FullStateDigest(generate.digest()),
            PartDigest(generate.digest()),
        )
        .unwrap();
        assert_eq!(
            decode_record(&encode_record(&record).unwrap()).unwrap(),
            record
        );
    }
}

#[test]
fn record_vectors_rebuild_history_without_manifest_data() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/spec/vectors");
    let read = |name| decode_record(&fs::read_to_string(root.join(name)).unwrap()).unwrap();
    let root_record = read("record-root.txt");
    let linear = read("record-linear.txt");
    let merge = read("record-merge.txt");
    let without = read("record-without-observations.txt");
    let with = read("record-with-observations.txt");
    assert!(without.capture().is_none());
    assert!(with.capture().is_some());
    assert_ne!(with.filesystem(), without.filesystem());
    assert_eq!(with.state(), without.state());
    let catalog = Catalog::rebuild(
        merge.dataset(),
        [merge.clone(), linear.clone(), root_record.clone()],
    )
    .unwrap();
    assert_eq!(
        catalog.parents(merge.id()),
        Some([linear.id(), root_record.id()].as_slice())
    );
    assert_eq!(
        catalog.ancestors(merge.id()).unwrap(),
        BTreeSet::from([linear.id(), root_record.id()])
    );
    assert_eq!(
        catalog.topological_order(),
        [root_record.id(), linear.id(), merge.id()]
    );
}

#[test]
fn encoder_rejects_other_digest_schema_versions() {
    let mut state = Generate(1).digest();
    state.schema_version = 2;
    let record = CaptureRecord::try_new(
        CaptureId::from_bytes([1; 16]),
        DatasetId::from_bytes([2; 16]),
        Timestamp {
            seconds: 0,
            nanoseconds: 0,
        },
        vec![],
        FullStateDigest(state),
        PartDigest(Generate(1).digest()),
    )
    .unwrap();
    assert_eq!(
        encode_record(&record),
        Err(EncodeError::DigestSchemaVersion(2))
    );
}

#[test]
fn encoder_rejects_wrong_digest_length() {
    let mut digest = Generate(1).digest();
    digest.bytes.pop();
    let manifest = build([Entry {
        path: EntryPath::new(vec![b"a".to_vec()]).unwrap(),
        kind: EntryKind::RegularFile {
            size: 0,
            digest: ContentDigest(digest),
        },
        metadata: EntryMetadata::default(),
    }]);
    assert_eq!(
        encode_manifest(&manifest),
        Err(EncodeError::DigestLength {
            expected: 32,
            actual: 31
        })
    );
}

#[test]
fn encoder_rejects_non_normalized_modification_time() {
    let manifest = build([Entry {
        path: EntryPath::new(vec![b"a".to_vec()]).unwrap(),
        kind: EntryKind::Directory,
        metadata: EntryMetadata {
            mtime: Some(ModificationTime {
                seconds: 0,
                nanoseconds: 1_000_000_000,
            }),
            ..EntryMetadata::default()
        },
    }]);
    assert_eq!(
        encode_manifest(&manifest),
        Err(EncodeError::NanosecondOffset(1_000_000_000))
    );
}

#[test]
fn encoder_rejects_non_normalized_capture_time() {
    let record = CaptureRecord::try_new(
        CaptureId::from_bytes([1; 16]),
        DatasetId::from_bytes([2; 16]),
        Timestamp {
            seconds: 0,
            nanoseconds: 1_000_000_000,
        },
        Vec::new(),
        FullStateDigest(Generate(1).digest()),
        PartDigest(Generate(2).digest()),
    )
    .unwrap();
    assert_eq!(
        encode_record(&record),
        Err(EncodeError::NanosecondOffset(1_000_000_000))
    );
}

#[test]
fn record_timestamp_requires_canonical_digits_and_no_zone() {
    let root = include_str!("../../../../docs/spec/vectors/record-root.txt");
    let captured = root.lines().nth(3).unwrap();
    for invalid in [
        "-0.000000001",
        "+1.000000000",
        "01.000000000",
        "1.00000000",
        "1.0000000000",
        "1.00000000x",
        "1.000000000Z",
        "1.000000000+00:00",
        "9223372036854775808.000000000",
    ] {
        let text = root.replace(captured, &format!("captured {invalid}"));
        let error = decode_record(&text).unwrap_err();
        assert_eq!((error.line, error.reason), (4, Kind::Number), "{invalid}");
    }
}

#[test]
fn legacy_vector_files_are_byte_identical() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/spec/vectors");
    for line in include_str!("legacy-vector-checksums.txt").lines() {
        let (expected, name) = line.split_once("  ").unwrap();
        let mut hash = HashAlgorithm::Sha256.hasher(1);
        hash.update(&fs::read(root.join(name)).unwrap());
        let actual = hash.finalize().to_string();
        // These auxiliary files are subject to Git's checkout line endings.
        // The vector inputs and expected digests all have eol=lf and are
        // checked byte for byte on every platform.
        let windows_checkout = match name {
            ".gitattributes" => {
                Some("sha256:16f6aa2da619c433456c6a678091f171b0e32da7c332bc49f29e3c23da0a01ff")
            }
            "digests/README.md" => {
                Some("sha256:c9767c6bea44ac775c5d38d1c1b6128c03e0c224e3a95318c1496741f9c6da2c")
            }
            _ => None,
        };
        if !cfg!(windows) || windows_checkout != Some(actual.as_str()) {
            assert_eq!(actual, format!("sha256:{expected}"), "{name}");
        }
    }
}

#[test]
fn extended_vector_projections_match() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/spec/vectors");
    for name in [
        "root-attributes",
        "root-empty",
        "attribute-ancillary",
        "attribute-critical",
        "attribute-unknown-critical",
        "attribute-payload",
        "attribute-order",
        "attribute-linux-data",
    ] {
        let manifest =
            decode_manifest(&fs::read_to_string(root.join(format!("{name}.txt"))).unwrap())
                .unwrap();
        let expected = fs::read_to_string(root.join(format!("{name}-projection.txt"))).unwrap();
        assert_eq!(encode_content_tree(&manifest).unwrap(), expected, "{name}");
    }
}

#[test]
fn hardlink_attributes_agree_when_both_present() {
    let prefix = "dirt-manifest 1\n";
    let payload =
        "f 0 sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855 hardlink=pair";
    let text = format!("{prefix}a {payload} dirt.note=a\nb {payload} dirt.note=b\n");
    assert!(matches!(
        decode_manifest(&text).unwrap_err().reason,
        Kind::Manifest(ManifestError::InconsistentHardlinkGroup { .. })
    ));
}

#[test]
fn linux_data_has_the_registered_class_kind_and_consistent_hardlinks() {
    let file = "f 9 sha256:a92bfd02c450af0360dea55f99018b267c91eb4d4dbe50142135af7282c612e6";
    for row in [
        "a d linux.data=".to_owned(),
        format!("a {file} !linux.data="),
        format!(
            "a {file} linux.data@9,sha256:a92bfd02c450af0360dea55f99018b267c91eb4d4dbe50142135af7282c612e6"
        ),
        "a f 0 sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855 linux.data="
            .to_owned(),
    ] {
        assert!(
            matches!(
                decode_manifest(&format!("dirt-manifest 1\n{row}\n"))
                    .unwrap_err()
                    .reason,
                Kind::Manifest(ManifestError::InvalidAttribute { .. })
            ),
            "{row}"
        );
    }
    for other in ["", " linux.data=1+2"] {
        let text = format!(
            "dirt-manifest 1\na {file} hardlink=pair linux.data=\nb {file} hardlink=pair{other}\n"
        );
        assert!(
            matches!(
                decode_manifest(&text).unwrap_err().reason,
                Kind::Manifest(ManifestError::InconsistentHardlinkGroup { .. })
            ),
            "{other}"
        );
    }
}
