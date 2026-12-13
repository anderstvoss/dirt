use super::*;

fn entry(id: RepositoryId, repo: &dirt_git::Repository) -> Registration {
    Registration {
        id,
        backend: "git".into(),
        locator: repo.path().as_os_str().to_owned(),
        endpoint: EndpointKind::Local,
        executor: ExecutorKind::Direct,
        label: Some("Tree café".into()),
        capabilities: BTreeSet::from([
            Capability::Publish,
            Capability::Verify,
            Capability::Restore,
            Capability::ListRecords,
            Capability::Inventory,
            Capability::Recover,
        ]),
        fingerprint: GitDestination {
            repository: repo,
            remotes: BTreeMap::new(),
        }
        .repository_binding(),
    }
}

fn registered_lab(lab: &Lab, repo: &dirt_git::Repository) -> Local<'static> {
    let (local, _) = lab.open();
    local
        .register_repository(entry(destination(), repo))
        .unwrap();
    local
}

pub(super) fn child(lab: &Lab, label: &str) {
    let (local, _) = lab.open();
    if label == "rename" {
        local
            .relabel_repository(destination(), Some("Renamed".into()))
            .unwrap();
        return;
    }
    let (byte, directory) = match label {
        "first" => (1, "first.git"),
        "second" => (2, "second.git"),
        _ => panic!("unknown child registration"),
    };
    let repo = dirt_git::Repository::open(&lab.0.join(directory)).unwrap();
    local
        .register_repository(entry(RepositoryId::from_random_bytes([byte; 16]), &repo))
        .unwrap();
}

#[test]
fn registration_round_trips_canonically_and_refuses_corruption() {
    let lab = Lab::new();
    let repo = dirt_git::Repository::init(&lab.0.join("first.git")).unwrap();
    let local = registered_lab(&lab, &repo);
    let expected = entry(destination(), &repo);
    assert_eq!(
        lab.open().0.repositories().unwrap(),
        std::slice::from_ref(&expected)
    );
    let path = lab.0.join("state/repositories");
    let bytes = fs::read(&path).unwrap();
    let text = std::str::from_utf8(&bytes).unwrap();
    assert!(text.starts_with("dirt-repository-registry 1\n"));
    assert!(text.contains("publish,verify,restore,list-records,inventory,recover"));
    assert!(text.contains("5472656520636166c3a9"));
    assert!(matches!(
        local.register_repository(expected),
        Err(Error::RepositoryAlreadyRegistered(id)) if id == destination()
    ));

    let mut corrupt = bytes.clone();
    corrupt[0] = b'X';
    for invalid in [&bytes[..bytes.len() - 1], &corrupt, b"\xff".as_slice()] {
        fs::write(&path, invalid).unwrap();
        assert!(matches!(local.repositories(), Err(Error::CorruptRegistry)));
    }
    fs::write(&path, &bytes).unwrap();

    let mut credentials = entry(RepositoryId::from_random_bytes([3; 16]), &repo);
    credentials.locator = "https://user:synthetic@repo.example.test/tree".into();
    credentials.endpoint = EndpointKind::Network;
    credentials.executor = ExecutorKind::NativeNetwork;
    assert!(matches!(
        local.register_repository(credentials),
        Err(Error::InvalidRegistration(_))
    ));
    assert_eq!(fs::read(path).unwrap(), bytes);
}

#[test]
fn registry_replacement_recovers_both_sides_of_rename() {
    for (point, expected) in [
        ("registry-write", "Tree café"),
        ("registry-sync", "Tree café"),
        ("registry-rename", "Renamed"),
    ] {
        let lab = Lab::new();
        let repo = dirt_git::Repository::init(&lab.0.join("first.git")).unwrap();
        registered_lab(&lab, &repo);
        lab.crash("registry:rename", point);
        let (reopened, _) = lab.open();
        let entries = reopened.repositories().unwrap();
        assert_eq!(entries[0].label.as_deref(), Some(expected));
        assert!(!lab.0.join("state/.repositories.new").exists());
    }
}

#[test]
fn concurrent_registration_preserves_both_process_updates() {
    let lab = Lab::new();
    for name in ["first.git", "second.git"] {
        dirt_git::Repository::init(&lab.0.join(name)).unwrap();
    }
    let mut first = lab.spawn("registry:first", "");
    let mut second = lab.spawn("registry:second", "");
    assert!(first.wait().unwrap().success());
    assert!(second.wait().unwrap().success());
    let entries = lab.open().0.repositories().unwrap();
    assert_eq!(
        entries.iter().map(|entry| entry.id).collect::<Vec<_>>(),
        [RepositoryId::from_random_bytes([1; 16]), destination()]
    );
}

fn bindings(repo: &dirt_git::Repository) -> TestBindings<'_> {
    TestBindings::from([(
        destination(),
        Box::new(GitDestination {
            repository: repo,
            remotes: BTreeMap::new(),
        }) as Box<dyn RepositoryBackend>,
    )])
}

#[test]
fn registration_rejects_a_replacement_at_the_same_locator() {
    let lab = Lab::new();
    let path = lab.0.join("first.git");
    let repo = dirt_git::Repository::init(&path).unwrap();
    registered_lab(&lab, &repo);
    fs::rename(&path, lab.0.join("original.git")).unwrap();
    let replacement = dirt_git::Repository::init(&path).unwrap();
    for repository in [&repo, &replacement] {
        assert!(matches!(
            Local::open(&lab.0.join("state"), bindings(repository), ORPHANS),
            Err(Error::DestinationBinding(id)) if id == destination()
        ));
    }
}

#[test]
fn unregister_waits_for_pending_publication_and_preserves_native_data() {
    let lab = Lab::new();
    let repo = dirt_git::Repository::init(&lab.0.join("main.git")).unwrap();
    let local = registered_lab(&lab, &repo);
    let (bound, _) = Local::open(&lab.0.join("state"), bindings(&repo), ORPHANS).unwrap();
    let record = lab.capture(&local);
    let operation = Operation::new(
        OperationId(new_capture_id(&OsRandom).unwrap()),
        record.id(),
        record.dataset(),
        Intent::Publish {
            seal: None,
            destination: destination(),
            recovery: bound
                .repository_backend(destination())
                .unwrap()
                .prepare_publish()
                .unwrap(),
        },
    );
    bound.begin_transfer(&operation).unwrap();
    assert!(matches!(local.unregister_repository(destination()),
        Err(Error::PendingOperation(id)) if id == operation.id));
    assert!(matches!(
        bound.recover(RESUME).unwrap().operations[0].action,
        RecoveryAction::PublicationCompleted
    ));
    assert_eq!(
        bound
            .repository_presence(destination(), record.dataset(), record.id())
            .unwrap(),
        PairPresence {
            complete: true,
            record: true
        },
    );
    bound
        .verify_repository_capture(destination(), record.dataset(), record.id())
        .unwrap();
    assert_eq!(
        bound
            .repository_records(destination(), Some(record.dataset()))
            .unwrap(),
        std::slice::from_ref(&record)
    );
    let target = lab.0.join("empty");
    fs::create_dir(&target).unwrap();
    assert!(matches!(
        bound.restore_from_repository(record.dataset(), record.id(), destination(), &target, RestorePolicy::NoReplace, &OsRandom),
        Err(Error::DestinationOccupied(path)) if path == target
    ));
    assert!(
        bound
            .restore_from_repository(
                record.dataset(),
                record.id(),
                destination(),
                &target,
                RestorePolicy::ReplaceEmpty,
                &OsRandom,
            )
            .unwrap()
            .is_match()
    );
    assert_eq!(fs::read(target.join("file")).unwrap(), PAYLOAD);
    local.unregister_repository(destination()).unwrap();
    assert!(local.repositories().unwrap().is_empty());
    assert_eq!(
        repo.list_records(Some(record.dataset())).unwrap(),
        std::slice::from_ref(&record)
    );
    assert!(matches!(
        bound.publish_to(record.id(), destination(), &OsRandom),
        Err(Error::RepositoryNotRegistered(id)) if id == destination()
    ));
}
