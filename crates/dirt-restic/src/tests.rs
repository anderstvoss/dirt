use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::{MetadataExt, symlink},
    path::Path,
};

use dirt_core::{
    digest::ContentDigest,
    manifest::{
        Entry, EntryKind, EntryMetadata, EntryPath, HardlinkGroup, ManifestBuilder, Ownership,
        Timestamp,
    },
};

use super::*;
use crate::tree::{Attributes, Difference, Field};

struct TestXattrs;
impl Xattrs for TestXattrs {
    fn read(&self, _: &Path) -> io::Result<Option<Attributes>> {
        Ok(Some(BTreeMap::from([(
            b"user.test".to_vec(),
            b"fixture".to_vec(),
        )])))
    }
}

#[test]
fn restic_json_accepts_unknown_fields_and_messages() {
    let expected = "abcd0123abcd0123abcd0123abcd0123abcd0123abcd0123abcd0123abcd0123";
    let fixture = format!(
        r#"{{"message_type":"status","seconds_elapsed":1}}
{{"message_type":"future","snapshot_id":"{expected}"}}
{{"message_type":"summary","extra":[null,{{"future":"\ud83d\udd12\ud800","fraction":-1e+9}}],"snapshot_id":"{expected}"}}
"#
    );
    assert_eq!(
        restic::message_id(fixture.as_bytes(), "summary", "snapshot_id"),
        SnapshotId::parse(expected)
    );
    assert!(restic::message_id(fixture.as_bytes(), "changed", "new_snapshot_id").is_none());
    assert!(json::parse(br#"{"list":[1,]}"#).is_err());
    assert!(json::parse(br#"{"value":1e}"#).is_err());
    assert!(json::parse(r#"{"value":"\u00öl"}"#.as_bytes()).is_err());
    assert!(json::parse(format!("{}0{}", "[".repeat(512), "]".repeat(512)).as_bytes()).is_err());
}

#[test]
fn exit_codes_and_snapshot_ids_are_typed() {
    for (code, exit) in [
        (1, Exit::Failed),
        (3, Exit::Incomplete),
        (10, Exit::RepositoryMissing),
        (11, Exit::Locked),
        (12, Exit::WrongPassword),
    ] {
        assert_eq!(Exit::from_code(Some(code)), exit);
    }
    assert_eq!(Exit::from_code(None), Exit::Other(None));
    for invalid in ["latest", "--prune", "abcd", ""] {
        assert!(SnapshotId::parse(invalid).is_none());
    }
}

#[test]
fn exact_tags_and_recovery_instructions() {
    let capture = "01930000-0000-7000-8000-000000000001";
    let dataset = "00000000-0000-4000-8000-000000000002";
    assert_eq!(
        tags(
            capture.parse().unwrap(),
            dataset.parse().unwrap(),
            "complete"
        ),
        format!("dirt-v1,dirt-capture={capture},dirt-dataset={dataset},dirt-role=complete")
    );
    for snippet in [
        "restic snapshots --tag dirt-v1",
        "restic restore <id> --include /data",
        "%XX",
        "your own Restic password",
        "record.digest",
    ] {
        assert!(README.contains(snippet));
    }
}

fn entry(name: &[u8], kind: EntryKind, metadata: EntryMetadata) -> Entry {
    Entry {
        path: EntryPath::new(vec![name.to_vec()]).unwrap(),
        kind,
        metadata,
    }
}

fn regular(bytes: &[u8]) -> EntryKind {
    let mut hash = HashAlgorithm::Sha256.hasher(1);
    hash.update(bytes);
    EntryKind::RegularFile {
        size: bytes.len() as u64,
        digest: ContentDigest(hash.finalize()),
    }
}

#[test]
fn verifier_reports_each_difference_and_unverified_field() {
    let scratch = Scratch::new(&env::temp_dir()).unwrap();
    let root = &scratch.0;
    fs::write(root.join("file"), b"wrong").unwrap();
    fs::write(root.join("kind"), []).unwrap();
    fs::create_dir(root.join("extra")).unwrap();
    symlink("other", root.join("symlink")).unwrap();
    let file_meta = fs::metadata(root.join("file")).unwrap();
    let mut builder = ManifestBuilder::default();
    builder.push(entry(
        b"file",
        regular(b"expected"),
        EntryMetadata {
            mode: Some((file_meta.mode() & 0o7777) ^ 0o100),
            owner: Some(Ownership {
                uid: file_meta.uid() ^ 1,
                gid: file_meta.gid() ^ 1,
            }),
            mtime: Some(Timestamp {
                seconds: file_meta.mtime(),
                nanoseconds: u32::try_from(file_meta.mtime_nsec()).unwrap() ^ 1,
            }),
            xattrs: Some(BTreeMap::new()),
            hardlink_group: None,
        },
    ));
    builder.push(entry(
        b"missing-empty",
        EntryKind::Directory,
        EntryMetadata::default(),
    ));
    builder.push(entry(
        b"kind",
        EntryKind::Directory,
        EntryMetadata::default(),
    ));
    builder.push(entry(
        b"symlink",
        EntryKind::Symlink {
            target: b"\xff".to_vec(),
        },
        EntryMetadata::default(),
    ));
    let manifest = builder.build().unwrap();
    let report = tree::verify(root, &manifest, &UnsupportedXattrs).unwrap();
    assert_eq!(
        report
            .differences
            .iter()
            .map(|item| &item.field)
            .collect::<Vec<_>>(),
        [
            &Field::Size,
            &Field::Digest,
            &Field::Mode,
            &Field::Ownership {
                expected: Ownership {
                    uid: file_meta.uid() ^ 1,
                    gid: file_meta.gid() ^ 1
                },
                actual: Ownership {
                    uid: file_meta.uid(),
                    gid: file_meta.gid()
                },
            },
            &Field::Mtime,
            &Field::Kind,
            &Field::Missing,
            &Field::Target,
            &Field::Extra,
        ]
    );
    assert_eq!(
        report.unverified,
        [Difference {
            path: manifest.entries()[0].path.clone(),
            field: Field::Xattrs
        }]
    );

    let report = tree::verify(root, &manifest, &TestXattrs).unwrap();
    assert!(report.unverified.is_empty());
    assert!(
        report
            .differences
            .iter()
            .any(|diff| diff.field == Field::Xattrs)
    );
}

#[test]
fn verifier_checks_hardlink_equivalence_in_both_directions() {
    let scratch = Scratch::new(&env::temp_dir()).unwrap();
    let root = &scratch.0;
    fs::write(root.join("a"), b"file").unwrap();
    fs::write(root.join("b"), b"file").unwrap();
    fs::hard_link(root.join("a"), root.join("c")).unwrap();
    let mut builder = ManifestBuilder::default();
    for name in [b"a", b"b", b"c"] {
        let metadata = EntryMetadata {
            hardlink_group: (*name != *b"c").then(|| HardlinkGroup(b"same inode".to_vec())),
            ..EntryMetadata::default()
        };
        builder.push(entry(name, regular(b"file"), metadata));
    }
    let manifest = builder.build().unwrap();
    let report = tree::verify(root, &manifest, &UnsupportedXattrs).unwrap();
    assert_eq!(report.differences.len(), 3);
    assert!(
        report
            .differences
            .iter()
            .all(|diff| diff.field == Field::Hardlinks)
    );
    fs::remove_file(root.join("b")).unwrap();
    fs::remove_file(root.join("c")).unwrap();
    fs::hard_link(root.join("a"), root.join("b")).unwrap();
    fs::write(root.join("c"), b"file").unwrap();
    assert!(
        tree::verify(root, &manifest, &UnsupportedXattrs)
            .unwrap()
            .is_match()
    );
}
