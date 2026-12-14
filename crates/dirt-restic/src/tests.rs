use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::{MetadataExt, symlink},
    path::Path,
};

use dirt_core::{
    digest::ContentDigest,
    manifest::{
        Entry, EntryKind, EntryMetadata, EntryPath, HardlinkGroup, Manifest, ManifestBuilder,
        Ownership, Timestamp,
    },
};

use super::*;
use crate::tree::{Difference, Field};
use dirt_platform::{PlatformError, XattrRead};

struct TestXattrs;
impl Xattrs for TestXattrs {
    fn read(&self, _: &Path) -> Result<Option<XattrRead>, PlatformError> {
        Ok(Some(XattrRead {
            attributes: BTreeMap::from([(b"user.test".to_vec(), b"fixture".to_vec())]),
            limits: Vec::new(),
        }))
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
        format!(
            "dirt,dirt-layout=2,dirt-v1,dirt-capture={capture},dirt-dataset={dataset},dirt-role=complete"
        )
    );
    for snippet in [
        "restic snapshots --tag dirt-role=complete,dirt-layout=2",
        "recover.py SNAPSHOT DEST",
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
            extended: std::collections::BTreeMap::new(),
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
        [
            Difference {
                path: EntryPath::root(),
                field: Field::RootMetadata
            },
            Difference {
                path: manifest.entries()[0].path.clone(),
                field: Field::Xattrs
            }
        ]
    );

    let report = tree::verify(root, &manifest, &TestXattrs).unwrap();
    assert_eq!(
        report.unverified,
        [Difference {
            path: EntryPath::root(),
            field: Field::RootMetadata
        }]
    );
    assert!(
        report
            .differences
            .iter()
            .any(|diff| matches!(diff.field, Field::Xattr { .. }))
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
    assert_legacy_tree_match(&tree::verify(root, &manifest, &UnsupportedXattrs).unwrap());
}

#[test]
fn namespace_tokens_accounts_and_mounts() {
    let root = Scratch::new(&env::temp_dir()).unwrap();
    let token = namespace::host_token().unwrap();
    assert!(namespace::valid_host(&token));
    assert_ne!(token, namespace::host_token().unwrap());
    namespace::write_accounts(&root.0).unwrap();
    assert_eq!(
        fs::read_to_string(root.0.join("passwd")).unwrap(),
        "dirt:x:0:0:dirt:/nonexistent:/bin/false\n"
    );
    assert_eq!(
        fs::read_to_string(root.0.join("group")).unwrap(),
        "dirt:x:0:\n"
    );
    let command = Mount::default()
        .command(None, &root.0, &std::process::Command::new("restic"), &token)
        .unwrap();
    let args: Vec<_> = command.get_args().collect();
    assert!(
        args.windows(4)
            .any(|part| part == ["--mount", "--uts", "--propagation", "private"])
    );
    assert!(args.iter().any(|arg| *arg == token.as_str()));
    assert!(
        command
            .get_envs()
            .any(|(key, value)| key == "TZ" && value == Some(std::ffi::OsStr::new("UTC")))
    );
}

#[test]
fn shadowed_paths_are_refused_even_via_symlinks() {
    let root = Scratch::new(&env::temp_dir()).unwrap();
    let real = root.0.join("real");
    fs::create_dir(&real).unwrap();
    let alias = root.0.join("alias");
    symlink(&real, &alias).unwrap();
    assert!(matches!(
        namespace::check_path(&real, &alias.join("repo"), ShadowedPath::Repository),
        Err(Error::Shadowed(ShadowedPath::Repository))
    ));
}

pub(crate) fn test_snapshot() -> SnapshotId {
    SnapshotId::parse(&"a".repeat(64)).unwrap()
}

#[test]
fn install_restore_returns_an_ownership_only_report() {
    let root = Scratch::new(&env::temp_dir()).unwrap();
    let destination = root.0.join("destination");
    fs::create_dir(root.0.join("data")).unwrap();
    fs::write(root.0.join("data/fixture"), b"fixture").unwrap();
    let mut report = Report {
        tree_checked: true,
        ..Report::default()
    };
    report.difference(
        &EntryPath::new(vec![b"fixture".to_vec()]).unwrap(),
        Field::Ownership {
            expected: Ownership { uid: 42, gid: 43 },
            actual: Ownership {
                uid: 1000,
                gid: 1000,
            },
        },
    );
    let outcome = install_restore(&root.0, &destination, &test_snapshot(), report).unwrap();
    assert!(!outcome.is_match());
    assert_eq!(outcome.differences.len(), 1);
    assert_eq!(fs::read(destination.join("fixture")).unwrap(), b"fixture");
}

#[test]
fn install_restore_rejects_other_differences_and_unverified_fields() {
    let root = Scratch::new(&env::temp_dir()).unwrap();
    let destination = root.0.join("destination");
    fs::create_dir(root.0.join("data")).unwrap();
    fs::create_dir(&destination).unwrap();
    let path = EntryPath::new(vec![b"fixture".to_vec()]).unwrap();
    let reports = [
        Report {
            differences: vec![Difference {
                path: path.clone(),
                field: Field::Digest,
            }],
            unverified: vec![],
            ..Report::default()
        },
        Report {
            differences: vec![],
            unverified: vec![Difference {
                path,
                field: Field::Xattrs,
            }],
            ..Report::default()
        },
    ];
    for report in reports {
        assert!(matches!(
            install_restore(&root.0, &destination, &test_snapshot(), report),
            Err(Error::Tree {
                phase: "restored data",
                ..
            })
        ));
        assert!(root.0.join("data").exists());
        assert_eq!(fs::read_dir(&destination).unwrap().count(), 0);
    }
}

#[test]
fn cache_resolution_prefers_absolute_explicit_then_xdg_then_home() {
    use std::ffi::OsStr;

    let resolve = |restic: Option<&str>, xdg: Option<&str>, home: Option<&str>| {
        cache::Cache::resolve(
            restic.map(OsStr::new),
            xdg.map(OsStr::new),
            home.map(OsStr::new),
        )
        .path()
        .map(Path::to_path_buf)
    };
    assert_eq!(
        resolve(
            Some("/fixture/explicit"),
            Some("/fixture/xdg"),
            Some("/fixture/account")
        ),
        Some(PathBuf::from("/fixture/explicit"))
    );
    assert_eq!(
        resolve(
            Some("relative-cache"),
            Some("/fixture/xdg"),
            Some("/fixture/account")
        ),
        Some(PathBuf::from("/fixture/xdg/restic"))
    );
    assert_eq!(
        resolve(Some(""), Some("relative-xdg"), Some("/fixture/account")),
        Some(PathBuf::from("/fixture/account/.cache/restic"))
    );
    assert_eq!(resolve(None, None, None), None);
    assert_eq!(resolve(None, Some(""), Some("relative-home")), None);
}

#[test]
fn snapshot_allowlist_fails_closed() {
    let captured = time::parse("2026-01-02T03:04:05.123456789Z").unwrap();
    let id = test_snapshot();
    let host = "dirt-0123456789abcdef0123456789abcdef";
    let tags = "dirt,dirt-layout=2,dirt-v1";
    let snapshot = format!(
        r#"{{
        "time":"2026-01-02T03:04:05.123456789Z",
        "paths":["/data","/meta"],"username":"dirt","hostname":"{host}",
        "tags":["dirt","dirt-layout=2","dirt-v1"],"tree":"{}",
        "program_version":"restic 0.20.0",
        "summary":{{"backup_start":"2026-01-02T03:04:05.123456789Z",
        "backup_end":"2026-01-02T03:04:06Z","files_new":1,"files_changed":0,
        "files_unmodified":0,"dirs_new":2,"dirs_changed":0,"dirs_unmodified":0,
        "data_blobs":1,"tree_blobs":3,"data_added":123,"data_added_packed":99,
        "total_files_processed":1,"total_bytes_processed":3}}
    }}"#,
        id.as_str()
    );
    let verify = |json: &str| {
        let value = json::parse(json.as_bytes()).unwrap();
        allowlist::verify_header(
            &id,
            &value,
            captured,
            tags,
            Some(&NativeWrite {
                host,
                original: None,
            }),
        )
    };
    assert_eq!(verify(&snapshot).unwrap(), id);
    for (from, to, name) in [
        (
            r#""username":"dirt""#,
            r#""username":"fixture""#,
            "username",
        ),
        (host, "dirt-ffffffffffffffffffffffffffffffff", "hostname"),
        ("03:04:05.123456789Z", "03:04:05.123456788Z", "time"),
        (
            r#""paths":["/data","/meta"]"#,
            r#""paths":["/data","/extra"]"#,
            "paths",
        ),
        (r#""dirt-v1"]"#, r#""dirt-v1","extra"]"#, "tags"),
        (
            r#""username":"dirt""#,
            r#""username":"dirt","uid":0,"unknown":"value""#,
            "snapshot",
        ),
        (
            r#""files_new":1"#,
            r#""files_new":"not-a-counter""#,
            "files_new",
        ),
        ("03:04:06Z", "03:04:06+00:00", "backup_end"),
        ("03:04:06Z", "03:04:01Z", "summary timing"),
        ("02T03:04:06Z", "20T03:04:06Z", "summary timing"),
    ] {
        assert!(
            matches!(verify(&snapshot.replacen(from, to, 1)),
            Err(Error::Corruption { field, expected, actual, .. }) if
                field == name && !expected.is_empty() && !actual.is_empty()),
            "{name}"
        );
    }
    assert!(matches!(
        verify(&snapshot.replace("dirt-layout=2", "dirt-layout=1")),
        Err(Error::UnsupportedLayout(_))
    ));
    assert!(json::parse(br#"{"uid":0,"uid":1}"#).is_err());
}

#[test]
fn tree_allowlist_fails_closed() {
    let id = test_snapshot();
    let file = format!(
        r#"{{"name":"README","type":"file","mode":256,
        "mtime":"1970-01-01T00:00:00Z","atime":"1970-01-01T00:00:00Z",
        "ctime":"2026-01-02T03:04:05.123456789Z","uid":0,"gid":0,"user":"dirt",
        "group":"dirt","inode":123,"device_id":321,"size":3,"links":1,"content":["{}"]}}"#,
        id.as_str()
    );
    let verify_node =
        |json: &str| allowlist::node(&id, &json::parse(json.as_bytes()).unwrap(), false, Some(3));
    assert!(verify_node(&file).unwrap().is_none());
    for (from, to, name) in [
        (r#""uid":0"#, r#""uid":42"#, "uid"),
        (r#""size":3"#, r#""size":4"#, "size/links"),
        (r#""links":1"#, r#""links":2"#, "size/links"),
        (r#""mode":256"#, r#""mode":384"#, "mode"),
        (r#""user":"dirt""#, r#""user":"fixture""#, "user"),
        (
            r#""inode":123"#,
            r#""inode":123,"extended_attributes":[]"#,
            "tree node",
        ),
    ] {
        assert!(
            matches!(verify_node(&file.replace(from, to)),
            Err(Error::Corruption { field, .. }) if field == name),
            "{name}"
        );
    }
}

#[test]
fn utc_timestamp_conversion_keeps_nanoseconds_and_checks_calendar() {
    for (text, seconds, nanos) in [
        ("1969-12-31T23:59:59.123456789Z", -1, 123_456_789),
        ("1970-01-01T00:00:00.000000000Z", 0, 0),
        ("2000-02-29T23:59:59.000000001Z", 951_868_799, 1),
        ("2026-01-02T03:04:05.123456789Z", 1_767_323_045, 123_456_789),
    ] {
        let time = Timestamp {
            seconds,
            nanoseconds: nanos,
        };
        assert_eq!(time::parse(text), Some(time));
        assert_eq!(time::format(time).as_deref(), Some(text));
    }
    for text in [
        "1900-02-29T00:00:00Z",
        "2026-01-02T03:04:05.Z",
        "2026-01-02T03:04:05+00:00",
        "2026-01-02T03:04:05.1234567890Z",
        "2026-00-02T03:04:05Z",
    ] {
        assert!(time::parse(text).is_none(), "{text}");
    }
}

#[test]
fn index_atomic_replace_and_loss_reports_track_both_roles() {
    let scratch = Scratch::new(&env::temp_dir()).unwrap();
    let index_path = scratch.0.join("index");
    let first: CaptureId = "00000000-0000-4000-8000-000000000001".parse().unwrap();
    let second: CaptureId = "00000000-0000-4000-8000-000000000002".parse().unwrap();
    let dataset: DatasetId = "00000000-0000-4000-8000-000000000003".parse().unwrap();
    let _lock = index::lock(&index_path).unwrap();
    index::write_ids(&index_path, &[first, second].into()).unwrap();
    let snapshot = |capture, role| Snapshot {
        host: String::new(),
        id: test_snapshot(),
        tags: tags(capture, dataset, role)
            .split(',')
            .map(str::to_owned)
            .collect(),
    };
    let ids = index::read(&index_path).unwrap();
    assert_eq!(ids, [first, second].into());
    assert!(
        matches!(check_published(&ids, &[snapshot(first, "complete"), snapshot(second, "record")]),
        Err(Error::MissingPublished(losses)) if losses == [
            MissingPair { capture: first, complete_missing: false, record_missing: true },
            MissingPair { capture: second, complete_missing: true, record_missing: false }
        ])
    );
    assert!(index::replace(&index_path, |_| Err(io::ErrorKind::WriteZero.into())).is_err());
    assert_eq!(index::read(&index_path).unwrap(), ids);
    index::write_ids(&index_path, &[second].into()).unwrap();
    assert_eq!(index::read(&index_path).unwrap(), [second].into());
}

#[test]
fn opaque_staging_materialization_and_offline_recovery() {
    use std::process::Command;

    let when = Timestamp {
        seconds: -1,
        nanoseconds: 123_456_789,
    };
    let lab = Scratch::new(&env::temp_dir()).unwrap();
    let (source, manifest) = materialization_fixture(&lab.0);
    let blobs = layout::blobs(&manifest).unwrap();
    assert_eq!(blobs.len(), 1);
    let store = lab.0.join("store");
    fs::create_dir(&store).unwrap();
    let data = store.join("data");
    let capture = scan_fixture(&source, &lab.0);
    layout::stage(&capture.spool, &data, &blobs).unwrap();
    layout::neutralize(&data).unwrap();
    let hex = blobs.keys().next().unwrap();
    let blob = layout::blob_path(&data, hex).unwrap();
    assert_eq!(blob.parent().unwrap().file_name().unwrap(), &hex[..2]);
    assert_eq!(fs::metadata(&blob).unwrap().mode() & 0o7777, 0o400);
    assert_eq!(fs::metadata(&blob).unwrap().mtime(), 0);
    assert_eq!(fs::metadata(&blob).unwrap().nlink(), 1);
    assert!(
        dirt_platform::read_xattrs(&blob)
            .unwrap()
            .attributes
            .is_empty()
    );
    assert_eq!(
        fs::metadata(blob.parent().unwrap()).unwrap().mode() & 0o7777,
        0o500
    );
    assert!(layout::blob_path(&data, "not-a-digest").is_none());

    let filesystem = Part::from_sections(
        PartKind::Filesystem,
        [
            (
                "entries",
                dirt_core::encoding::encode_manifest(&manifest).unwrap(),
            ),
            ("future-evidence", "future 1\nunchanged é\n".into()),
        ],
    )
    .unwrap();
    let capture_part = Part::capture(&capture.provenance).unwrap();
    let record = CaptureRecord::try_new(
        "00000000-0000-4000-8000-000000000001".parse().unwrap(),
        "00000000-0000-4000-8000-000000000002".parse().unwrap(),
        when,
        vec![],
        dirt_core::state::full_state_digest(&manifest, HashAlgorithm::Sha256).unwrap(),
        filesystem.digest(HashAlgorithm::Sha256),
    )
    .unwrap()
    .with_capture(capture_part.digest(HashAlgorithm::Sha256));
    let meta = store.join("meta");
    write_record(&meta, &record, &encode_record(&record).unwrap()).unwrap();
    write_bundle(&meta, &filesystem).unwrap();
    write_bundle(&meta, &capture_part).unwrap();
    fs::write(meta.join("README"), README).unwrap();
    let rust_output = lab.0.join("rust");
    let applications =
        materialize::from_manifest(&manifest, |_| Some(blob.clone()), &rust_output).unwrap();
    assert!(applications.metadata_failures.is_empty());
    assert!(applications.denied_devices.is_empty());
    assert_legacy_tree_match(&tree::verify(&rust_output, &manifest, &PlatformXattrs).unwrap());

    let script = write_recovery_script(&lab.0);
    let python_output = lab.0.join("python");
    let recover = |destination: &Path| {
        Command::new("python3")
            .arg(&script)
            .arg("--restored")
            .arg(&store)
            .arg(destination)
            .output()
            .unwrap()
    };
    let output = recover(&python_output);
    assert!(
        output.status.success() && output.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_legacy_tree_match(&tree::verify(&python_output, &manifest, &PlatformXattrs).unwrap());

    prepend_unknown_critical_section(&meta);
    let output = recover(&lab.0.join("failed"));
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("unknown critical section"));
}

fn prepend_unknown_critical_section(meta: &Path) {
    let existing = fs::read_to_string(meta.join("filesystem")).unwrap();
    let body = "future 1\n";
    let changed = existing.replacen(
        "dirt-bundle 1\n",
        &format!(
            "dirt-bundle 1\nsection critical-future {}\n{body}\n",
            body.len()
        ),
        1,
    );
    fs::write(meta.join("filesystem"), changed).unwrap();
}

fn write_recovery_script(root: &Path) -> PathBuf {
    let script = root.join("recover.py");
    let code = README
        .split_once("--- BEGIN PYTHON ---\n")
        .unwrap()
        .1
        .split_once("--- END PYTHON ---")
        .unwrap()
        .0;
    fs::write(&script, code).unwrap();
    script
}

fn scan_fixture(source: &Path, parent: &Path) -> dirt_capture::Scanned {
    dirt_capture::scan(
        &dirt_capture::LinuxLive,
        source,
        parent,
        &dirt_capture::Options::default(),
        &dirt_platform::OsClock,
        &dirt_platform::OsRandom,
        &mut dirt_platform::OsNameResolver::default(),
    )
    .unwrap()
}

#[test]
fn scanner_provenance_round_trips_through_the_local_store() {
    let lab = Scratch::new(&env::temp_dir()).unwrap();
    let source = lab.0.join("source");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("café"), b"captured").unwrap();
    fs::write(source.join("omitted"), b"excluded").unwrap();
    let options = dirt_capture::Options {
        exclusions: dirt_capture::Exclusions::exact([b"omitted"]).unwrap(),
        ..Default::default()
    };
    let scanned = dirt_capture::scan(
        &dirt_capture::LinuxLive,
        &source,
        &lab.0,
        &options,
        &dirt_platform::OsClock,
        &dirt_platform::OsRandom,
        &mut dirt_platform::OsNameResolver::default(),
    )
    .unwrap();
    let (record, filesystem, capture) = scanned
        .metadata(DatasetId::from_bytes([2; 16]), vec![])
        .unwrap();
    let store = dirt_store::Store::new(lab.0.join("local-store"), HashAlgorithm::Sha256);
    store
        .put_capture(&record, &filesystem, Some(&capture))
        .unwrap();
    let stored = store.get_capture(record.id()).unwrap();
    assert_eq!(stored.record, record);
    assert_eq!(stored.filesystem, filesystem);
    assert_eq!(stored.capture, Some(capture));
    assert_eq!(stored.metadata.manifest, scanned.manifest);
    assert_eq!(
        stored.metadata.provenance.as_ref(),
        Some(&scanned.provenance)
    );
    assert_eq!(stored.metadata.manifest.entries().len(), 1);
    assert_eq!(
        scanned.provenance.exclusions,
        options.exclusions.paths().cloned().collect()
    );
    assert_eq!(scanned.provenance.attempts.get(), 1);
    assert_eq!(scanned.provenance.started, record.captured());
}

#[test]
fn spool_blobs_must_exist_and_match_their_digest() {
    let lab = Scratch::new(&env::temp_dir()).unwrap();
    let (source, manifest) = materialization_fixture(&lab.0);
    let capture = scan_fixture(&source, &lab.0);
    let blobs = layout::blobs(&manifest).unwrap();
    let invalid = lab.0.join("incorrect");
    let digest = manifest
        .entries()
        .iter()
        .find_map(|entry| match &entry.kind {
            EntryKind::RegularFile { size, digest } if *size != 0 => Some(digest),
            _ => None,
        })
        .unwrap();
    fs::write(capture.spool.blob_path(digest).unwrap(), b"bad payload!").unwrap();
    assert!(matches!(
        layout::stage(&capture.spool, &invalid, &blobs),
        Err(Error::BlobDigest { .. })
    ));
    fs::remove_file(capture.spool.blob_path(digest).unwrap()).unwrap();
    assert!(matches!(
        layout::stage(&capture.spool, &lab.0.join("missing"), &blobs),
        Err(Error::MissingSpoolBlob(_))
    ));
}

fn materialization_fixture(root: &Path) -> (PathBuf, Manifest) {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt as _};
    let source = root.join("source");
    fs::create_dir(&source).unwrap();
    let folder = source.join("folder");
    fs::create_dir(&folder).unwrap();
    let raw = OsStr::from_bytes(b"raw-\xff");
    let file = source.join(raw);
    fs::write(&file, b"same payload").unwrap();
    fs::hard_link(&file, folder.join("hardlink")).unwrap();
    fs::write(source.join("duplicate"), b"same payload").unwrap();
    fs::write(source.join("empty"), []).unwrap();
    symlink(raw, source.join("symlink")).unwrap();
    let owner = fs::metadata(&file).unwrap();
    let when = Timestamp {
        seconds: -1,
        nanoseconds: 123_456_789,
    };
    let raw_xattr = b"user.raw=/\xff".to_vec();
    let fields = EntryMetadata {
        owner: Some(Ownership {
            uid: owner.uid(),
            gid: owner.gid(),
        }),
        mode: Some(0o400),
        mtime: Some(when),
        xattrs: Some([(raw_xattr.clone(), b"a/b=\0\xff".to_vec())].into()),
        extended: std::collections::BTreeMap::new(),
        hardlink_group: Some(HardlinkGroup(b"same".to_vec())),
    };
    let mut builder = ManifestBuilder::default();
    builder.push(entry(
        b"folder",
        EntryKind::Directory,
        EntryMetadata {
            mtime: Some(when),
            mode: Some(0o500),
            xattrs: Some([(b"user.directory".to_vec(), b"fixture".to_vec())].into()),
            ..EntryMetadata::default()
        },
    ));
    builder.push(Entry {
        path: EntryPath::new(vec![b"folder".to_vec(), b"hardlink".to_vec()]).unwrap(),
        kind: regular(b"same payload"),
        metadata: EntryMetadata {
            owner: fields.owner,
            ..fields.clone()
        },
    });
    builder.push(entry(raw.as_bytes(), regular(b"same payload"), fields));
    builder.push(entry(
        b"duplicate",
        regular(b"same payload"),
        EntryMetadata::default(),
    ));
    builder.push(entry(b"empty", regular(b""), EntryMetadata::default()));
    builder.push(entry(
        b"symlink",
        EntryKind::Symlink {
            target: raw.as_bytes().to_vec(),
        },
        EntryMetadata {
            mtime: Some(when),
            ..EntryMetadata::default()
        },
    ));
    (source, builder.build().unwrap())
}

// Keep both dump streams blocked on pipes while observing their live locks.
// Uses the production namespace wrapper on the same synthetic repository.
#[test]
#[ignore = "requires DIRT_TEST_RESTIC"]
fn concurrent_namespaced_reads_keep_each_others_locks() {
    use std::{
        io::Read as _,
        process::{Child, Command, Stdio},
    };

    struct Reading(Child);
    impl Drop for Reading {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let lab = Scratch::new(&env::temp_dir()).unwrap();
    let restic = PathBuf::from(env::var_os("DIRT_TEST_RESTIC").unwrap());
    let repository = lab.0.join("repository");
    let password = lab.0.join("password");
    fs::write(&password, b"synthetic-lock-test\n").unwrap();
    let cli = Cli {
        program: restic,
        location: repository.clone().into_os_string(),
        password: PasswordSource::File(password.clone()),
        scratch: lab.0.clone(),
        workdir: lab.0.clone(),
        cache: cache::Cache::at(lab.0.join("cache")),
        mount: Mount::default(),
        operation_lock: None,
    };
    cli.run("init", ["--json"]).unwrap();
    let size = 4 * 1024 * 1024;
    fs::write(lab.0.join("buffer"), vec![42; size]).unwrap();
    let backup = cli.run("backup", ["--json", "--", "buffer"]).unwrap();
    let id = restic::message_id(&backup, "summary", "snapshot_id").unwrap();
    let setup_a = Scratch::new(&lab.0).unwrap();
    let setup_b = Scratch::new(&lab.0).unwrap();
    let start = |setup: &Path| {
        namespace::write_accounts(setup).unwrap();
        let mut restic = Command::new(&cli.program);
        restic
            .args(["--no-cache", "--repo"])
            .arg(&repository)
            .arg("--password-file")
            .arg(&password)
            .args(["dump", id.as_str(), "/buffer"]);
        let host = namespace::host_token().unwrap();
        let mut reader = Reading(
            cli.mount
                .command(None, setup, &restic, &host)
                .unwrap()
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let mut head = vec![0; namespace::READY.len() + 1];
        reader
            .0
            .stdout
            .as_mut()
            .unwrap()
            .read_exact(&mut head)
            .unwrap();
        assert!(head.starts_with(namespace::READY) && head.last() == Some(&42));
        (reader, host)
    };
    let (mut first, first_host) = start(&setup_a.0);
    let (mut second, second_host) = start(&setup_b.0);
    assert_ne!(first_host, second_host);
    let locks = || {
        fs::read_dir(repository.join("locks"))
            .unwrap()
            .map(|entry| SnapshotId::parse(entry.unwrap().file_name().to_str().unwrap()).unwrap())
            .collect::<Vec<_>>()
    };
    let active = locks();
    assert_eq!(lock_hosts(&cli, &active), [first_host, second_host].into());
    cli.run("unlock", std::iter::empty::<&str>()).unwrap();
    assert_eq!(locks().len(), 2);
    for (reader, expected_locks) in [(&mut first, 1), (&mut second, 0)] {
        assert_eq!(
            io::copy(reader.0.stdout.as_mut().unwrap(), &mut io::sink()).unwrap(),
            u64::try_from(size - 1).unwrap()
        );
        assert!(reader.0.wait().unwrap().success());
        assert_eq!(locks().len(), expected_locks);
    }
    eprintln!(
        r#"read locks: {{"time":"<UTC run time>","exclusive":false,"hostname":"dirt-<per-run token>","username":"dirt","pid":"<process PID>"}}; two independent locks survived ordinary unlock and each cleared on completion"#
    );
}

fn lock_hosts(cli: &Cli, active: &[SnapshotId]) -> BTreeSet<String> {
    assert_eq!(active.len(), 2);
    let mut hosts = BTreeSet::new();
    for id in active {
        let lock = cli.object("lock", id).unwrap();
        let field = |name| lock.get(name).and_then(json::Value::text).unwrap();
        assert_eq!(field("username"), "dirt");
        assert!(time::parse(field("time")).is_some());
        assert_eq!(
            lock.get("exclusive").and_then(json::Value::boolean),
            Some(false)
        );
        assert!(
            lock.get("pid")
                .and_then(json::Value::unsigned::<u64>)
                .unwrap()
                > 0
        );
        hosts.insert(field("hostname").to_owned());
    }
    hosts
}

fn assert_legacy_tree_match(report: &Report) {
    use tree::{Difference, Field};
    assert!(
        report.tree_checked && report.differences.is_empty(),
        "{report:?}"
    );
    assert_eq!(
        report.unverified,
        [Difference {
            path: EntryPath::root(),
            field: Field::RootMetadata
        }]
    );
}
