use std::{
    collections::BTreeSet,
    ffi::OsString,
    io::{Seek, SeekFrom, Write},
    os::unix::{
        ffi::OsStringExt,
        fs::{MetadataExt, PermissionsExt, symlink},
    },
    process::{Command, Output},
};

use dirt_backend::verify_tree::{PlatformXattrs, verify};
use dirt_capture::{LinuxLive, Options, Scanned};
use dirt_core::manifest::Timestamp;

use super::*;

fn git(repo: &Repository, args: &[&str]) -> Vec<u8> {
    repo.git
        .command(None)
        .args(args)
        .output()
        .map(success)
        .unwrap()
}

fn success(output: Output) -> Vec<u8> {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

fn fixture(root: &Path, name: &str, complex: bool) -> PathBuf {
    let source = root.join(name);
    fs::create_dir(&source).unwrap();
    fs::create_dir(source.join(".git")).unwrap();
    fs::write(
        source.join(".git/config"),
        format!("synthetic payload {name}\r\n"),
    )
    .unwrap();
    if complex {
        fs::create_dir(source.join("empty")).unwrap();
        let opaque = source.join(OsString::from_vec(b"raw-\xff".to_vec()));
        fs::write(&opaque, b"opaque\0\r\n").unwrap();
        dirt_platform::set_xattr(&opaque, b"user.dirt-test", b"raw\xff").unwrap();
        fs::hard_link(&opaque, source.join("hardlink")).unwrap();
        symlink(
            b".git/config"
                .iter()
                .map(|&b| char::from(b))
                .collect::<String>(),
            source.join("link"),
        )
        .unwrap();
        let sparse = source.join("sparse");
        let mut file = fs::File::create(&sparse).unwrap();
        file.seek(SeekFrom::Start(16 * 1024 * 1024)).unwrap();
        file.write_all(b"small extent").unwrap();
    }
    source
}

fn scan(source: &Path, temp: &Path, time: i64) -> Scanned {
    struct FixedClock(i64);
    impl dirt_platform::Clock for FixedClock {
        fn now(&self) -> Timestamp {
            Timestamp {
                seconds: self.0,
                nanoseconds: 123_456_789,
            }
        }
    }
    dirt_capture::scan(
        &LinuxLive,
        source,
        temp,
        &Options::default(),
        &FixedClock(time),
        &dirt_platform::OsRandom,
        &mut dirt_platform::OsNameResolver::default(),
    )
    .unwrap()
}

fn lab() -> Scratch {
    Scratch::new(&std::env::temp_dir()).unwrap()
}

fn dataset() -> DatasetId {
    dirt_platform::new_dataset_id(&dirt_platform::OsRandom).unwrap()
}

fn publish_fixture(
    repo: &Repository,
    root: &Path,
    name: &str,
    d: DatasetId,
    complex: bool,
) -> CaptureRecord {
    let source = fixture(root, name, complex);
    let scanned = scan(&source, root, 1_700_000_000);
    let (record, fs, capture) = scanned.metadata(d, vec![]).unwrap();
    repo.publish(&scanned.spool, (&record, &fs, Some(&capture)), root)
        .unwrap();
    record
}

fn all_objects(repo: &Repository) -> BTreeSet<String> {
    String::from_utf8(git(
        repo,
        &[
            "cat-file",
            "--batch-all-objects",
            "--batch-check=%(objectname)",
        ],
    ))
    .unwrap()
    .lines()
    .map(str::to_owned)
    .collect()
}

fn reachable(repo: &Repository, record: &CaptureRecord) -> BTreeSet<String> {
    let pair = repo
        .pair(refs::Key(record.dataset(), record.id()))
        .unwrap()
        .required()
        .unwrap();
    String::from_utf8(git(
        repo,
        &[
            "rev-list",
            "--objects",
            "--no-object-names",
            pair.complete.as_str(),
            pair.record.as_str(),
        ],
    ))
    .unwrap()
    .lines()
    .map(str::to_owned)
    .collect()
}

fn file_remote(path: &Path) -> Remote {
    let url = format!("file://{}", path.to_str().unwrap().replace(' ', "%20"));
    Remote {
        url: url.into(),
        ssh_command: None,
        credential_helper: None,
    }
}

#[test]
fn direct_transfer_and_independent_recovery() {
    let lab = lab();
    let root = &lab.0;
    let source = Repository::init(&root.join("source.git")).unwrap();
    let target = Repository::init(&root.join("direct store.git")).unwrap();
    let receiver = Repository::init(&root.join("receiver.git")).unwrap();
    let first = publish_fixture(&source, root, "first", dataset(), true);
    let second = publish_fixture(&source, root, "second", dataset(), false);
    let remote = file_remote(target.path());
    // A receive hook would deny publication if the file URL reached receive-pack.
    let hooks = target.path().join("hooks");
    fs::create_dir(&hooks).unwrap();
    let hook = hooks.join("pre-receive");
    fs::write(&hook, b"#!/bin/sh\nexit 1\n").unwrap();
    fs::set_permissions(hook, fs::Permissions::from_mode(0o755)).unwrap();
    for record in [&first, &second] {
        let pair = source
            .push(record.dataset(), record.id(), &remote, root)
            .unwrap();
        assert_eq!(
            source
                .push(record.dataset(), record.id(), &remote, root)
                .unwrap(),
            pair
        );
        assert_eq!(
            target.list_records(Some(record.dataset())).unwrap(),
            vec![record.clone()]
        );
    }

    let transfer = root.join("transfer");
    fs::create_dir(&transfer).unwrap();
    let start = std::time::Instant::now();
    let mut peak = allocated_tree(receiver.path()) + allocated_tree(&transfer);
    let initial = peak;
    let pair = target
        .copy_to(
            refs::Key(first.dataset(), first.id()),
            &receiver,
            &transfer,
            &mut |_| {
                peak = peak.max(allocated_tree(receiver.path()) + allocated_tree(&transfer));
                Ok(())
            },
        )
        .unwrap();
    let elapsed = start.elapsed();
    let wanted = reachable(&target, &first);
    let other = reachable(&target, &second);
    let exclusive = other.difference(&wanted).collect::<BTreeSet<_>>();
    assert!(!exclusive.is_empty());
    assert_eq!(all_objects(&receiver), wanted);
    let object_bytes = directory_size(&receiver.path().join("objects"));
    let logical_bytes: u64 = wanted
        .iter()
        .map(|oid| {
            let size = git(&receiver, &["cat-file", "-s", oid]);
            std::str::from_utf8(&size)
                .unwrap()
                .trim()
                .parse::<u64>()
                .unwrap()
        })
        .sum();
    eprintln!(
        "direct selective fetch: {} objects, {} excluded, {logical_bytes} logical object bytes, {} apparent object bytes, {} peak allocated bytes above empty receiver, {elapsed:?}",
        wanted.len(),
        exclusive.len(),
        object_bytes,
        peak - initial,
    );

    let output = root.join("restored");
    let result = receiver
        .restore_capture(first.dataset(), first.id(), &output)
        .unwrap();
    assert!(result.is_match(), "{result:?}");
    let original_sparse = fs::metadata(output.join("sparse")).unwrap();
    assert!(original_sparse.blocks() * 512 < original_sparse.len() / 2);

    recover_without_dirt(root, &receiver, &first, &pair);
    for repo in [&source, &target, &receiver] {
        verify_privacy(repo, root);
    }
}

fn recover_without_dirt(
    root: &Path,
    receiver: &Repository,
    first: &CaptureRecord,
    pair: &Locators,
) {
    let readme = git(
        receiver,
        &[
            "cat-file",
            "blob",
            &format!("{}:meta/README", pair.complete.as_str()),
        ],
    );
    let readme = String::from_utf8(readme).unwrap();
    let script = readme
        .split_once("--- BEGIN PYTHON ---\n")
        .unwrap()
        .1
        .split_once("--- END PYTHON ---")
        .unwrap()
        .0;
    let script_path = root.join("recover.py");
    fs::write(&script_path, script).unwrap();
    let tree = root.join("archived");
    fs::create_dir(&tree).unwrap();
    let archive = root.join("capture.tar");
    fs::write(
        &archive,
        git(
            receiver,
            &[
                "archive",
                "--format=tar",
                &refs::Key(first.dataset(), first.id()).name(refs::Role::Complete),
            ],
        ),
    )
    .unwrap();
    success(
        Command::new("tar")
            .arg("-xf")
            .arg(archive)
            .arg("-C")
            .arg(&tree)
            .output()
            .unwrap(),
    );
    let python_out = root.join("python-output");
    success(
        Command::new("python3")
            .arg(script_path)
            .arg("--restored")
            .arg(tree)
            .arg(&python_out)
            .output()
            .unwrap(),
    );
    let (_, parts) = receiver
        .verify_complete(
            refs::Key(first.dataset(), first.id()),
            &pair.complete,
            &root.join("verified"),
            None,
        )
        .unwrap();
    assert!(
        verify(&python_out, &parts.metadata.manifest, &PlatformXattrs)
            .unwrap()
            .is_match()
    );
}

fn verify_privacy(repo: &Repository, root: &Path) {
    assert!(!repo.path().join("FETCH_HEAD").exists());
    assert!(!repo.path().join("logs").exists());
    let banned = &[
        root.as_os_str().as_encoded_bytes(),
        b"dirt-synthetic-receiver".as_slice(),
        b"receive-pack ".as_slice(),
        b"fetch-pack ".as_slice(),
    ];
    test_support::scan_store(repo, banned).unwrap();
}

fn allocated_tree(root: &Path) -> u64 {
    let metadata = root.symlink_metadata().unwrap();
    let mut bytes = metadata.blocks() * 512;
    if metadata.is_dir() {
        for entry in fs::read_dir(root).unwrap() {
            bytes += allocated_tree(&entry.unwrap().path());
        }
    }
    bytes
}

fn directory_size(root: &Path) -> u64 {
    fs::read_dir(root)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            let metadata = entry.metadata().unwrap();
            if metadata.is_dir() {
                directory_size(&entry.path())
            } else {
                metadata.len()
            }
        })
        .sum()
}

#[test]
fn unsupported_time_writes_nothing() {
    let lab = lab();
    let root = &lab.0;
    let repo = Repository::init(&root.join("store.git")).unwrap();
    let scanned = scan(&fixture(root, "source", false), root, -1);
    let (record, filesystem, capture) = scanned.metadata(dataset(), vec![]).unwrap();
    assert!(matches!(
        repo.publish(&scanned.spool, (&record, &filesystem, Some(&capture)), root),
        Err(Error::UnsupportedTimestamp(-1))
    ));
    assert!(all_objects(&repo).is_empty());
    assert!(repo.inventory().unwrap().is_empty());
}

#[test]
fn ssh_transport_with_local_git_service() {
    let lab = lab();
    let root = &lab.0;
    let source = Repository::init(&root.join("source.git")).unwrap();
    let target = Repository::init(&root.join("target.git")).unwrap();
    let receiver = Repository::init(&root.join("sink.git")).unwrap();
    let record = publish_fixture(&source, root, "source", dataset(), false);
    git(&target, &["config", "receive.fsckObjects", "true"]);
    git(&target, &["config", "transfer.fsckObjects", "true"]);
    let wrapper = root.join("ssh-fixture");
    fs::write(
        &wrapper,
        b"#!/bin/sh\nwhile [ \"$#\" -gt 1 ]; do shift; done\nexec /bin/sh -c \"$1\"\n",
    )
    .unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    let remote = Remote {
        url: format!("ssh://synthetic@host.invalid{}", target.path().display()).into(),
        ssh_command: Some(wrapper.into_os_string()),
        credential_helper: None,
    };
    let pair = source
        .push(record.dataset(), record.id(), &remote, root)
        .unwrap();
    assert_eq!(
        source
            .push(record.dataset(), record.id(), &remote, root)
            .unwrap(),
        pair
    );
    assert_eq!(
        receiver
            .fetch(record.dataset(), record.id(), &remote, root)
            .unwrap(),
        pair
    );
}

#[test]
fn catalog_reads_markers_even_if_complete_data_is_gone() {
    let lab = lab();
    let repo = Repository::init(&lab.0.join("store.git")).unwrap();
    let record = publish_fixture(&repo, &lab.0, "fixture", dataset(), false);
    let key = refs::Key(record.dataset(), record.id());
    let pair = repo.pair(key).unwrap().required().unwrap();
    let path = repo.path().join("refs/heads/foreign");
    git(
        &repo,
        &["update-ref", "refs/heads/foreign", pair.record.as_str()],
    );
    let original = fs::read(&path).unwrap();

    let mut objects = reachable(&repo, &record);
    objects.remove(pair.record.as_str());
    let blob = objects
        .iter()
        .find(|oid| {
            git(&repo, &["cat-file", "-t", oid]) == b"blob\n"
                && git(&repo, &["cat-file", "blob", oid]) == b"synthetic payload fixture\r\n"
        })
        .unwrap();
    fs::remove_file(
        repo.path()
            .join("objects")
            .join(&blob[..2])
            .join(&blob[2..]),
    )
    .unwrap();
    assert_eq!(repo.list_records(None).unwrap(), vec![record.clone()]);
    assert_eq!(
        repo.rebuild_catalog(record.dataset())
            .unwrap()
            .record(record.id()),
        Some(&record)
    );
    assert!(matches!(
        repo.restore_capture(record.dataset(), record.id(), &lab.0.join("unrestorable")),
        Err(Error::Corruption(_))
    ));

    assert!(matches!(
        repo.delete_unpublished(record.dataset(), record.id(), &pair.complete),
        Err(Error::Conflict)
    ));
    repo.delete_capture(record.dataset(), record.id(), &pair)
        .unwrap();
    assert!(repo.list_records(None).unwrap().is_empty());
    assert_eq!(fs::read(path).unwrap(), original);
}

#[test]
fn native_refs_and_commit_metadata_fail_closed() {
    let lab = lab();
    let repo = Repository::init(&lab.0.join("store.git")).unwrap();
    let record = publish_fixture(&repo, &lab.0, "fixture", dataset(), false);
    let key = refs::Key(record.dataset(), record.id());
    let pair = repo.pair(key).unwrap().required().unwrap();
    let marker_ref = key.name(refs::Role::Record);
    let raw = git(
        &repo,
        &["rev-parse", &format!("{}^{{tree}}", pair.record.as_str())],
    );
    let tree = Oid::line(&raw).unwrap();

    let bad = repo.commit(&record, "altered message\n", &tree).unwrap();
    git(
        &repo,
        &[
            "update-ref",
            &marker_ref,
            bad.as_str(),
            pair.record.as_str(),
        ],
    );
    assert!(matches!(
        repo.list_records(None),
        Err(Error::Corruption("commit message differs from record"))
    ));
    git(
        &repo,
        &[
            "update-ref",
            &marker_ref,
            pair.record.as_str(),
            bad.as_str(),
        ],
    );
    let standard_tree = repo
        .git
        .run(
            "commit-tree",
            &[tree.as_str(), "-p", pair.record.as_str()],
            Some(objects::encoded(&record).unwrap().as_bytes()),
            None,
        )
        .unwrap();
    let bad_parent = Oid::line(&standard_tree).unwrap();
    git(
        &repo,
        &[
            "update-ref",
            &marker_ref,
            bad_parent.as_str(),
            pair.record.as_str(),
        ],
    );
    assert!(matches!(
        repo.list_records(None),
        Err(Error::Corruption(
            "unexpected commit headers, identity or time"
        ))
    ));

    git(
        &repo,
        &["update-ref", "refs/dirt/unexpected", pair.complete.as_str()],
    );
    assert!(matches!(
        Repository::open(repo.path()),
        Err(Error::Corruption("unexpected ref in refs/dirt"))
    ));
}

#[test]
fn account_fixture_child() {
    let Some(root) = std::env::var_os("DIRT_GIT_ACCOUNT_FIXTURE") else {
        return;
    };
    let root = PathBuf::from(root);
    let role = std::env::var("USER").unwrap();
    let uid = success(Command::new("/usr/bin/id").arg("-u").output().unwrap());
    let primary = root.join("capture.git");
    let target = root.join("target.git");
    if role == "dirt-synthetic-capturer" {
        assert_eq!(uid, b"1501\n");
        let repo = Repository::open(&primary).unwrap();
        let record = publish_fixture(&repo, &root, "payload", dataset(), false);
        repo.push(record.dataset(), record.id(), &file_remote(&target), &root)
            .unwrap();
    } else {
        assert_eq!(role, "dirt-synthetic-restorer");
        assert_ne!(uid, b"1501\n");
        let repo = Repository::open(&target).unwrap();
        let records = repo.list_records(None).unwrap();
        let [record] = records.as_slice() else {
            panic!("expected one published marker")
        };
        let output = root.join("restored");
        let report = repo
            .restore_capture(record.dataset(), record.id(), &output)
            .unwrap();
        assert!(report.can_install(), "{report:?}");
        assert_eq!(
            fs::read(output.join(".git/config")).unwrap(),
            b"synthetic payload payload\r\n"
        );
    }
}

#[test]
#[ignore = "requires unprivileged user and UTS namespaces"]
fn captures_and_restores_under_distinct_namespace_accounts() {
    if !test_support::uts_available() {
        let strict = std::env::var("DIRT_TEST_REQUIRE").unwrap_or_default();
        assert!(
            !strict.split(',').any(|item| item == "userns"),
            "required user namespaces unavailable"
        );
        eprintln!("skipped account fixture because private namespaces are unavailable");
        return;
    }
    let lab = lab();
    let root = &lab.0;
    let primary = Repository::init(&root.join("capture.git")).unwrap();
    let target = Repository::init(&root.join("target.git")).unwrap();
    let test = std::env::current_exe().unwrap();
    let mut capture = Command::new("/usr/bin/unshare");
    capture
        .args(["--user", "--map-user=1501", "--map-group=1501"])
        .arg(&test)
        .args(["--exact", "tests::account_fixture_child", "--nocapture"])
        .env("USER", "dirt-synthetic-capturer")
        .env("LOGNAME", "dirt-synthetic-capturer")
        .env("DIRT_GIT_ACCOUNT_FIXTURE", root);
    success(
        test_support::in_uts(&capture, "dirt-synthetic-capture-host")
            .output()
            .unwrap(),
    );
    success(
        Command::new(&test)
            .args(["--exact", "tests::account_fixture_child", "--nocapture"])
            .env("USER", "dirt-synthetic-restorer")
            .env("LOGNAME", "dirt-synthetic-restorer")
            .env("DIRT_GIT_ACCOUNT_FIXTURE", root)
            .output()
            .unwrap(),
    );
    let restore_host = success(Command::new("/usr/bin/hostname").output().unwrap());
    let restore_host = restore_host.strip_suffix(b"\n").unwrap();
    let banned = &[
        root.as_os_str().as_encoded_bytes(),
        b"dirt-synthetic-capturer",
        b"dirt-synthetic-restorer",
        b"dirt-synthetic-capture-host",
        restore_host,
        b"receive-pack ",
        b"fetch-pack ",
    ];
    for repo in [&primary, &target] {
        test_support::scan_store(repo, banned).unwrap();
    }
}

#[test]
fn fifo_round_trips_through_git_and_recovery_script() {
    let lab = lab();
    let root = &lab.0;
    let repo = Repository::init(&root.join("store.git")).unwrap();
    let source = fixture(root, "fifo-source", false);
    let fifo = source.join("pipe");
    success(Command::new("mkfifo").arg(&fifo).output().unwrap());
    dirt_platform::set_mode(&fifo, 0o640).unwrap();
    dirt_platform::set_mtime(
        &fifo,
        Timestamp {
            seconds: 1_700_000_000,
            nanoseconds: 987_654_321,
        },
    )
    .unwrap();
    let scanned = scan(&source, root, 1_700_000_000);
    let (record, filesystem, capture) = scanned.metadata(dataset(), vec![]).unwrap();
    let pair = repo
        .publish(&scanned.spool, (&record, &filesystem, Some(&capture)), root)
        .unwrap();
    let output = root.join("restored");
    let report = repo
        .restore_capture(record.dataset(), record.id(), &output)
        .unwrap();
    assert!(report.is_match(), "{report:?}");
    let restored = scan(&output, root, 1_700_000_000);
    assert_eq!(scanned.manifest, restored.manifest);
    recover_without_dirt(root, &repo, &record, &pair);
}

mod transports;

#[test]
fn privacy_scan_detects_decoded_loose_and_packed_objects_and_delimited_side_files() {
    let lab = lab();
    let repo = Repository::init(&lab.0.join("store.git")).unwrap();
    let identity = b"dirt-synthetic-privacy-needle";
    let oid = Oid::line(
        &repo
            .git
            .run(
                "hash-object",
                &["-w", "--no-filters", "--stdin"],
                Some(b"root vm\0dirt-synthetic-privacy-needle\n"),
                None,
            )
            .unwrap(),
    )
    .unwrap();
    let oid = oid.as_str();
    test_support::scan_store(&repo, &[b"vm", b"root"]).unwrap();
    let assert_object_leak = || {
        let error = test_support::scan_store(&repo, &[identity]).unwrap_err();
        assert!(
            error.to_string().contains(&format!("Git blob {oid}")),
            "{error}"
        );
    };
    assert_object_leak();

    let pack = repo.path().join("objects/pack");
    let keep = pack.join(format!("pack-{oid}.keep"));
    fs::write(&keep, b"vm-fixture root.example\n").unwrap();
    test_support::scan_store(&repo, &[b"vm", b"root"]).unwrap();
    for needle in [b"vm".as_slice(), b"root".as_slice()] {
        fs::write(&keep, [b"synthetic on ".as_slice(), needle, b"\n"].concat()).unwrap();
        let error = test_support::scan_store(&repo, &[needle]).unwrap_err();
        assert!(error.to_string().contains(".keep"), "{error}");
    }
    fs::remove_file(keep).unwrap();
    let side_file = pack.join("fixture.rev");
    fs::write(&side_file, b"synthetic on vm\n").unwrap();
    let error = test_support::scan_store(&repo, &[b"vm"]).unwrap_err();
    assert!(error.to_string().contains("fixture.rev"), "{error}");
    fs::remove_file(side_file).unwrap();

    let basename = pack.join("pack");
    let object_input = format!("{oid}\n");
    let packed = Oid::line(
        &repo
            .git
            .run(
                "pack-objects",
                &[basename.to_str().unwrap()],
                Some(object_input.as_bytes()),
                None,
            )
            .unwrap(),
    )
    .unwrap();
    assert!(pack.join(format!("pack-{}.pack", packed.as_str())).exists());
    fs::remove_file(repo.path().join("objects").join(&oid[..2]).join(&oid[2..])).unwrap();
    assert_object_leak();
    test_support::scan_store(&repo, &[b"vm", b"root"]).unwrap();
}
