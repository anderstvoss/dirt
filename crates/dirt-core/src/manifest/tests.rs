use super::*;
use crate::hash::HashAlgorithm;

fn path(components: &[&[u8]]) -> EntryPath {
    EntryPath::new(components.iter().map(|name| name.to_vec()).collect()).unwrap()
}

fn entry(components: &[&[u8]], kind: EntryKind) -> Entry {
    Entry {
        path: path(components),
        kind,
        metadata: EntryMetadata::default(),
    }
}

fn file(contents: &[u8]) -> EntryKind {
    let mut hasher = HashAlgorithm::Sha256.hasher(1);
    hasher.update(contents);
    EntryKind::RegularFile {
        size: contents.len().try_into().unwrap(),
        digest: ContentDigest(hasher.finalize()),
    }
}

fn linked(name: &[u8], kind: EntryKind) -> Entry {
    let mut entry = entry(&[name], kind);
    entry.metadata.hardlink_group = Some(HardlinkGroup(vec![0xff]));
    entry
}

fn build(entries: impl IntoIterator<Item = Entry>) -> Result<Manifest, ManifestError> {
    let mut builder = ManifestBuilder::default();
    for entry in entries {
        builder.push(entry);
    }
    builder.build()
}

#[test]
fn rejects_root_and_invalid_components() {
    assert_eq!(EntryPath::new(vec![]), Err(PathError::EmptyPath));
    for invalid in [&b""[..], b".", b"..", b"a/b", b"a\0b"] {
        assert_eq!(
            EntryPath::new(vec![b"dir".to_vec(), invalid.to_vec()]),
            Err(PathError::InvalidComponent {
                index: 1,
                bytes: invalid.to_vec()
            })
        );
    }
    assert!(EntryPath::new(vec![vec![0xff], b"a\\b".to_vec()]).is_ok());
    assert!(build([]).unwrap().entries().is_empty());
}

#[test]
fn preserves_raw_path_order_metadata_and_symlink_targets() {
    let mut regular = linked(b"a!", file(b"data"));
    regular.metadata.mode = Some(0o640);
    regular.metadata.mtime = Some(ModificationTime {
        seconds: -5,
        nanoseconds: 123,
    });
    regular.metadata.xattrs = Some(BTreeMap::from([
        (vec![0xff], vec![]),
        (b"user.fixture".to_vec(), vec![0, 0xff]),
    ]));
    let expected = [
        entry(&[b"a"], EntryKind::Directory),
        linked_inside_dir(),
        regular,
        entry(&[b"empty"], EntryKind::Directory),
        entry(
            &[b"relative"],
            EntryKind::Symlink {
                target: b"missing".to_vec(),
            },
        ),
        entry(
            &[b"\xff"],
            EntryKind::Symlink {
                target: b"/missing/\xff".to_vec(),
            },
        ),
    ];
    let forward = build(expected.iter().cloned()).unwrap();
    let reverse = build(expected.iter().rev().cloned()).unwrap();
    assert_eq!(forward.entries(), &expected);
    assert_eq!(forward, reverse);
}

fn linked_inside_dir() -> Entry {
    let mut entry = linked(b"z", file(b"data"));
    entry.path = path(&[b"a", b"z"]);
    entry
}

#[test]
fn rejects_duplicate_paths_regardless_of_insertion_order() {
    let dir = entry(&[b"same"], EntryKind::Directory);
    let regular = entry(&[b"same"], file(b""));
    let error = Err(ManifestError::DuplicatePath(dir.path.clone()));
    assert_eq!(build([dir.clone(), regular.clone()]), error);
    assert_eq!(build([regular, dir]), error);
}

#[test]
fn rejects_missing_and_non_directory_parents() {
    let child = entry(&[b"a", b"b"], file(b""));
    let parent = path(&[b"a"]);
    assert_eq!(
        build([child.clone()]),
        Err(ManifestError::MissingParent {
            path: child.path.clone(),
            parent: parent.clone()
        })
    );
    for kind in [
        file(b""),
        EntryKind::Symlink {
            target: b"a".to_vec(),
        },
    ] {
        assert_eq!(
            build([child.clone(), entry(&[b"a"], kind)]),
            Err(ManifestError::ParentNotDirectory {
                path: child.path.clone(),
                parent: parent.clone()
            })
        );
    }
}

#[test]
fn rejects_unsupported_kinds_with_path() {
    for kind in [UnsupportedKind::Socket, UnsupportedKind::Other] {
        let unsupported = entry(&[b"special"], EntryKind::Unsupported(kind));
        let path = unsupported.path.clone();
        assert_eq!(
            build([unsupported]),
            Err(ManifestError::UnsupportedKind { path, kind })
        );
    }
}

#[test]
fn reports_paths_and_invalid_components_with_canonical_escaping() {
    let child = entry(&[b"a b", b"\xff\n= %"], EntryKind::Directory);
    let error = build([child]).unwrap_err();
    assert_eq!(
        error.to_string(),
        "entry a%20b/%FF%0A%3D%20%25 has missing parent a%20b"
    );

    let invalid = EntryPath::new(vec![b"a/\0\xff".to_vec()]).unwrap_err();
    assert_eq!(
        invalid.to_string(),
        "invalid component at index 0: a%2F%00%FF"
    );
    let empty = EntryPath::new(vec![vec![]]).unwrap_err();
    assert_eq!(empty.to_string(), "invalid component at index 0: <empty>");
}

#[test]
fn reports_unsupported_file_kinds_by_name() {
    let error = build([entry(
        &[b"a b"],
        EntryKind::Unsupported(UnsupportedKind::Socket),
    )])
    .unwrap_err();
    assert_eq!(error.to_string(), "entry a%20b has unsupported kind socket");
    assert_eq!(
        crate::encoding::EncodeError::UnsupportedKind(UnsupportedKind::Socket).to_string(),
        "unsupported entry kind socket"
    );
}

#[test]
fn rejects_hardlinks_on_non_regular_entries() {
    for kind in [
        EntryKind::Directory,
        EntryKind::Symlink { target: vec![] },
        EntryKind::Fifo,
        EntryKind::Device {
            kind: DeviceKind::Block,
            major: 1,
            minor: 0,
        },
    ] {
        let invalid = linked(b"link", kind);
        let path = invalid.path.clone();
        assert_eq!(
            build([invalid]),
            Err(ManifestError::HardlinkOnNonRegularFile(path))
        );
    }
}

#[test]
fn rejects_hardlinks_with_a_different_size_or_digest() {
    let first = linked(b"a", file(b"a"));
    let EntryKind::RegularFile { digest, .. } = &first.kind else {
        unreachable!()
    };
    for kind in [
        file(b"b"),
        EntryKind::RegularFile {
            size: 2,
            digest: digest.clone(),
        },
    ] {
        let other = linked(b"b", kind);
        let error = Err(ManifestError::InconsistentHardlinkGroup {
            first: first.path.clone(),
            other: other.path.clone(),
        });
        assert_eq!(build([other.clone(), first.clone()]), error);
        assert_eq!(build([first.clone(), other]), error);
    }
}

#[test]
fn canonical_order_compares_components_before_joined_path_bytes() {
    let parent = entry(&[b"a"], EntryKind::Directory);
    let child = entry(&[b"a", b"b"], file(b""));
    let sibling = entry(&[b"a-b"], file(b""));
    assert!(parent.path < child.path);
    assert!(child.path < sibling.path);
    let manifest = build([sibling.clone(), child.clone(), parent.clone()]).unwrap();
    assert_eq!(manifest.entries(), &[parent, child, sibling]);
}

#[test]
fn compares_each_observed_hardlink_metadata_field_across_the_group() {
    let omitted = linked(b"a", file(b"data"));
    let mut observed = linked(b"b", file(b"data"));
    observed.metadata.mode = Some(0o640);
    observed.metadata.owner = Some(Ownership {
        uid: 1000,
        gid: 1000,
    });
    observed.metadata.mtime = Some(ModificationTime {
        seconds: 1,
        nanoseconds: 2,
    });
    observed.metadata.xattrs = Some(BTreeMap::new());

    let mut matching = observed.clone();
    matching.path = path(&[b"c"]);
    assert!(build([matching.clone(), omitted.clone(), observed.clone()]).is_ok());

    for metadata in [
        EntryMetadata {
            mode: Some(0o600),
            ..matching.metadata.clone()
        },
        EntryMetadata {
            owner: Some(Ownership { uid: 0, gid: 1000 }),
            ..matching.metadata.clone()
        },
        EntryMetadata {
            owner: Some(Ownership { uid: 1000, gid: 0 }),
            ..matching.metadata.clone()
        },
        EntryMetadata {
            mtime: Some(ModificationTime {
                seconds: 1,
                nanoseconds: 3,
            }),
            ..matching.metadata.clone()
        },
        EntryMetadata {
            xattrs: Some(BTreeMap::from([(b"user.fixture".to_vec(), vec![0xff])])),
            ..matching.metadata.clone()
        },
    ] {
        let conflicting = Entry {
            metadata,
            ..matching.clone()
        };
        let error = Err(ManifestError::InconsistentHardlinkGroup {
            first: observed.path.clone(),
            other: conflicting.path.clone(),
        });
        assert_eq!(
            build([omitted.clone(), observed.clone(), conflicting.clone()]),
            error
        );
        assert_eq!(
            build([conflicting, observed.clone(), omitted.clone()]),
            error
        );
    }
}
