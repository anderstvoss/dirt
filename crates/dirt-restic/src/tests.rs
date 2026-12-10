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
    assert!(
        tree::verify(root, &manifest, &UnsupportedXattrs)
            .unwrap()
            .is_match()
    );
}

#[test]
fn mount_commands_select_identity_and_private_propagation() {
    let backup = std::process::Command::new("restic");
    let mount = Mount::default();
    let stage = Path::new("fixture-stage");
    let accounts = Path::new("fixture-accounts");
    let root = mount.command(stage, accounts, &backup, Identity { uid: 0, gid: 0 });
    let user = mount.command(
        stage,
        accounts,
        &backup,
        Identity {
            uid: 1000,
            gid: 1000,
        },
    );
    let args = |command: &std::process::Command| {
        command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(root.get_program(), "unshare");
    assert_eq!(&args(&root)[..3], ["--mount", "--propagation", "private"]);
    assert_eq!(
        &args(&user)[..6],
        [
            "--user",
            "--map-current-user",
            "--keep-caps",
            "--mount",
            "--propagation",
            "private",
        ]
    );
    assert!(args(&root).ends_with(&[
        "fixture-stage".into(),
        "/srv".into(),
        "root".into(),
        "fixture-accounts".into(),
        "restic".into()
    ]));
    assert!(args(&user).ends_with(&[
        "fixture-stage".into(),
        "/srv".into(),
        "user".into(),
        "fixture-accounts".into(),
        "restic".into()
    ]));
    for command in [&root, &user] {
        let environment = command
            .get_envs()
            .collect::<std::collections::BTreeMap<_, _>>();
        for (name, value) in [
            ("USER", "dirt"),
            ("LOGNAME", "dirt"),
            ("HOME", "/nonexistent"),
            ("TZ", "UTC"),
        ] {
            assert_eq!(
                environment
                    .get(std::ffi::OsStr::new(name))
                    .copied()
                    .flatten(),
                Some(std::ffi::OsStr::new(value))
            );
        }
        assert!(
            args(command)
                .iter()
                .any(|arg| arg.contains(r#""$accounts/passwd" /etc/passwd"#))
        );
        assert!(
            args(command)
                .iter()
                .any(|arg| arg.contains(r#""$accounts/group" /etc/group"#))
        );
    }
}

#[test]
fn shadowed_repositories_passwords_and_scratch_are_refused() {
    let lab = Scratch::new(&env::temp_dir()).unwrap();
    let target = lab.0.join("mount");
    fs::create_dir(&target).unwrap();
    let alias = lab.0.join("alias");
    symlink(&target, &alias).unwrap();
    let mut cli = Cli {
        program: lab.0.join("restic"),
        location: lab.0.join("repository").into_os_string(),
        password: PasswordSource::File(lab.0.join("password")),
        workdir: lab.0.clone(),
        cache: None,
        mount: Mount::default(),
    };
    assert!(cli.check_shadowed(&lab.0, &target).is_ok());
    for location in [
        target.join("repository").into_os_string(),
        alias.join("missing").join("repository").into_os_string(),
        format!("local:{}/repository", target.display()).into(),
    ] {
        let previous = std::mem::replace(&mut cli.location, location);
        assert!(matches!(
            cli.check_shadowed(&lab.0, &target),
            Err(Error::Shadowed(ShadowedPath::Repository))
        ));
        cli.location = previous;
    }
    for password in [
        PasswordSource::File(target.join("password")),
        PasswordSource::Command(format!("cat '{}/password'", alias.display()).into()),
    ] {
        let previous = std::mem::replace(&mut cli.password, password);
        assert!(matches!(
            cli.check_shadowed(&lab.0, &target),
            Err(Error::Shadowed(ShadowedPath::Password))
        ));
        cli.password = previous;
    }
    assert!(matches!(
        cli.check_shadowed(&alias.join("scratch"), &target),
        Err(Error::Shadowed(ShadowedPath::Scratch))
    ));
    cli.cache = Some(alias.join("cache"));
    assert!(matches!(
        cli.check_shadowed(&lab.0, &target),
        Err(Error::Shadowed(ShadowedPath::Cache))
    ));
    for target in ["/etc/passwd", "/etc/group"] {
        cli.cache = Some(Path::new(target).join("cache"));
        assert!(matches!(
            cli.check_backup_paths(&lab.0),
            Err(Error::Shadowed(ShadowedPath::Cache))
        ));
    }
    assert!(namespace::check_mount(&target).is_ok());
    fs::write(target.join("could-be-a-command-dependency"), []).unwrap();
    assert!(matches!(
        namespace::check_mount(&target),
        Err(Error::Shadowed(ShadowedPath::MountContents))
    ));
}

#[test]
fn visible_path_is_an_explicit_opt_in() {
    let root = Scratch::new(&env::temp_dir()).unwrap();
    let make_repo = || {
        Repository::new(
            &root.0.join("restic"),
            Location::Local(root.0.join("repository")),
            PasswordSource::File(root.0.join("password")),
            &root.0,
        )
        .unwrap()
    };
    assert!(
        !make_repo()
            .cli
            .mount
            .allows_fallback(&Error::NamespaceUnavailable)
    );
    let opted_in = make_repo().allow_visible_backup_identity(true);
    assert!(
        opted_in
            .cli
            .mount
            .allows_fallback(&Error::NamespaceUnavailable)
    );
    assert!(
        !opted_in
            .cli
            .mount
            .allows_fallback(&Error::Shadowed(ShadowedPath::Scratch))
    );
}

fn test_snapshot() -> SnapshotId {
    SnapshotId::parse(&"a".repeat(64)).unwrap()
}

#[test]
fn install_restore_returns_an_ownership_only_report() {
    let root = Scratch::new(&env::temp_dir()).unwrap();
    let destination = root.0.join("destination");
    fs::create_dir(root.0.join("data")).unwrap();
    fs::write(root.0.join("data/fixture"), b"fixture").unwrap();
    let mut report = Report::default();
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
fn non_root_mapping_rejects_foreign_owner_or_group() {
    let path = EntryPath::new(vec![b"fixture".to_vec()]).unwrap();
    for owner in [
        Ownership {
            uid: 123,
            gid: 1000,
        },
        Ownership {
            uid: 1000,
            gid: 123,
        },
    ] {
        assert!(matches!(
            check_mapped(
                &path,
                owner,
                Identity {
                    uid: 1000,
                    gid: 1000
                }
            ),
            Err(Error::UnmappedOwnership { .. })
        ));
        assert!(check_mapped(&path, owner, Identity { uid: 0, gid: 0 }).is_ok());
    }
}

#[test]
fn restic_json_ownership_matches_raw_collisions_by_inode() {
    let root = Scratch::new(&env::temp_dir()).unwrap();
    let mut builder = ManifestBuilder::default();
    let mut records = Vec::new();
    for name in [b"raw-\xff".as_slice(), "raw-�".as_bytes()] {
        let item = entry(name, regular(b"fixture"), EntryMetadata::default());
        fs::write(root.0.join(std::ffi::OsStr::from_bytes(name)), b"fixture").unwrap();
        let (owner, inode) = owner(&root.0, &item.path).unwrap();
        records.push((snapshot_name(&item.path), inode, owner));
        builder.push(item);
    }
    let manifest = builder.build().unwrap();
    assert_eq!(records[0].0, records[1].0);
    assert!(
        compare_snapshot_owners(&root.0, &manifest, records.clone())
            .unwrap()
            .is_match()
    );
    records[0].2.uid ^= 1;
    let report = compare_snapshot_owners(&root.0, &manifest, records).unwrap();
    assert_eq!(report.differences.len(), 1);
    assert_eq!(
        report.differences[0].path.components(),
        &[b"raw-\xff".to_vec()]
    );
    assert!(matches!(
        report.differences[0].field,
        Field::Ownership { .. }
    ));
}

#[test]
fn generated_account_files_preserve_process_ids() {
    let scratch = Scratch::new(&env::temp_dir()).unwrap();
    for (identity, passwd, group) in [
        (
            Identity { uid: 0, gid: 0 },
            "dirt:x:0:0:dirt:/nonexistent:/bin/false\n",
            "dirt:x:0:\n",
        ),
        (
            Identity {
                uid: 1234,
                gid: 4321,
            },
            "dirt:x:1234:4321:dirt:/nonexistent:/bin/false\n",
            "dirt:x:4321:\n",
        ),
    ] {
        identity.write_accounts(&scratch.0).unwrap();
        assert_eq!(
            fs::read_to_string(scratch.0.join("passwd")).unwrap(),
            passwd
        );
        assert_eq!(fs::read_to_string(scratch.0.join("group")).unwrap(), group);
    }
}

#[test]
fn backup_metadata_refuses_unexpected_identity_or_offset() {
    let make = |extra: &str, path: &str, user: &str, host: &str, times: &str| {
        let json = format!(
            r#"{{"id":"{}","paths":["{path}"],"username":"{user}","hostname":"{host}","time":"{times}","summary":{{"backup_start":"{times}","backup_end":"{times}"}}{extra}}}"#,
            test_snapshot().as_str()
        );
        Snapshot::from_metadata(json::parse(json.as_bytes()).unwrap()).unwrap()
    };
    let target = Path::new("/srv");
    let root = Identity { uid: 0, gid: 0 };
    let utc = "2026-01-01T00:00:00Z";
    make("", "/srv", "dirt", "dirt", utc)
        .verify_backup_metadata(target, root, true)
        .unwrap();
    for snapshot in [
        make("", "/srv", "fixture-user", "dirt", utc),
        make("", "/srv", "dirt", "fixture-host", utc),
        make("", "/srv", "dirt", "dirt", "2026-01-01T00:00:00-05:00"),
        make(r#","uid":12"#, "/srv", "dirt", "dirt", utc),
        make(r#","gid":12"#, "/srv", "dirt", "dirt", utc),
        make(
            r#","excludes":["fixture-pattern"]"#,
            "/srv",
            "dirt",
            "dirt",
            utc,
        ),
    ] {
        assert!(matches!(
            snapshot.verify_backup_metadata(target, root, true),
            Err(Error::SnapshotMetadata(_))
        ));
    }
    assert!(matches!(
        make("", "/fixture", "dirt", "dirt", utc).verify_backup_metadata(target, root, true),
        Err(Error::SnapshotPaths(_))
    ));
    make("", "/fixture", "fixture-user", "dirt", utc)
        .verify_backup_metadata(Path::new("/fixture"), root, false)
        .unwrap();
}

#[test]
fn cache_resolution_prefers_absolute_explicit_then_xdg_then_home() {
    use std::ffi::OsStr;

    let resolve = |restic: Option<&str>, xdg: Option<&str>, home: Option<&str>| {
        restic::resolve_cache_dir(
            restic.map(OsStr::new),
            xdg.map(OsStr::new),
            home.map(OsStr::new),
        )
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
