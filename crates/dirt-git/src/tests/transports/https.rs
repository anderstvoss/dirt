use super::*;

const PYTHON: &str = "/usr/bin/python3";
const OPENSSL: &str = "/usr/bin/openssl";
const UNSHARE: &str = "/usr/bin/unshare";

fn serve(root: &Path) -> (Server, u16) {
    let port = root.join("https-port");
    let fixture = root.join("smart_https.py");
    fs::write(&fixture, include_str!("../smart_https.py")).unwrap();
    let mut server = Server::start(
        Command::new(UNSHARE)
            .args([
                "--user",
                "--map-root-user",
                "--uts",
                "/bin/sh",
                "-c",
                r#"hostname "$1" && shift && exec "$@""#,
                "dirt-https",
                SERVER_HOST,
                PYTHON,
            ])
            .arg(fixture)
            .arg(root),
        root.join("https-server.log"),
    );
    let mut bound = None;
    server.wait_for(|| {
        bound = fs::read_to_string(&port)
            .ok()
            .and_then(|port| port.parse().ok());
        bound.is_some()
    });
    (server, bound.unwrap())
}

fn transport_credentials(root: &Path) -> (PathBuf, PathBuf) {
    let certificate = root.join("certificate");
    success(
        Command::new(OPENSSL)
            .args([
                "req",
                "-x509",
                "-newkey",
                "rsa:2048",
                "-nodes",
                "-days",
                "1",
                "-subj",
                "/CN=dirt-fixture",
                "-addext",
            ])
            .arg(format!("subjectAltName=IP:{}", Ipv4Addr::LOCALHOST))
            .arg("-keyout")
            .arg(root.join("tls-key"))
            .arg("-out")
            .arg(&certificate)
            .output()
            .unwrap(),
    );
    let git = root.join("git-fixture");
    executable(
        &git,
        &format!(
            "#!/bin/sh\nGIT_SSL_CAINFO={} exec {GIT} \"$@\"\n",
            quote(&certificate)
        ),
    );
    let token = root.join("fixture-token");
    fs::write(
        &token,
        dirt_platform::new_capture_id(&dirt_platform::OsRandom)
            .unwrap()
            .to_string(),
    )
    .unwrap();
    let helper = root.join("https-helper");
    executable(
        &helper,
        &format!(
            r#"#!/bin/sh
[ "$1" = get ] || exit 0
printf '%s\n' 'username=fixture' "password=$(cat {})"
"#,
            quote(&token)
        ),
    );
    (git, helper)
}

fn install_receive_fault(repo: &Repository) {
    let hooks = repo.path().join("hooks");
    fs::create_dir(&hooks).unwrap();
    executable(
        &hooks.join("reference-transaction"),
        r#"#!/usr/bin/python3
import os
from pathlib import Path
import signal
import sys

root = Path(os.environ["DIRT_RECEIVE_FAULT_DIR"])
if sys.argv[1] == "prepared" and (root / "interrupt-receive").is_file():
    list(sys.stdin)
    receiver = os.getppid()
    (root / "interrupted-receiver").write_text(str(receiver), encoding="ascii")
    os.kill(receiver, signal.SIGKILL)
"#,
    );
}

fn verify_interrupted_receive(
    root: &Path,
    source: &Repository,
    target: &Repository,
    remote: &Remote,
) {
    let record = publish_fixture(source, root, "interrupted", dataset(), false);
    let client = success(Command::new("/usr/bin/hostname").output().unwrap());
    let client = client.strip_suffix(b"\n").unwrap();
    assert_ne!(client, SERVER_HOST.as_bytes());
    let reference = source
        .capture_refs(record.dataset(), record.id())
        .unwrap()
        .complete
        .unwrap();
    fs::write(root.join("interrupt-receive"), b"").unwrap();
    assert!(matches!(
        source.push(record.dataset(), record.id(), remote, root),
        Err(Error::Process("push", _))
    ));
    let pair = target.capture_refs(record.dataset(), record.id()).unwrap();
    assert!(pair.complete.is_none() && pair.record.is_none());
    let pid = fs::read_to_string(root.join("interrupted-receiver"))
        .unwrap()
        .parse::<u32>()
        .unwrap();
    let packs = target.path().join("objects/pack");
    let files: Vec<_> = fs::read_dir(&packs)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    let keep: Vec<_> = files
        .iter()
        .filter(|path| path.extension().is_some_and(|kind| kind == "keep"))
        .collect();
    assert_eq!(keep.len(), 1);
    assert_eq!(
        fs::read_to_string(keep[0]).unwrap(),
        format!("receive-pack {pid} on {SERVER_HOST}\n")
    );
    assert!(
        files
            .iter()
            .any(|path| path.extension().is_some_and(|kind| kind == "idx"))
    );
    assert!(
        files
            .iter()
            .any(|path| path.extension().is_some_and(|kind| kind == "pack"))
    );
    assert!(all_objects(target).contains(reference.as_str()));
    assert!(
        !fs::read(keep[0])
            .unwrap()
            .windows(client.len())
            .any(|bytes| bytes == client)
    );
    let token = fs::read(root.join("fixture-token")).unwrap();
    scan_bytes(
        target.path(),
        &[client, &token, root.as_os_str().as_encoded_bytes()],
    );
}

#[test]
#[ignore = "requires OpenSSL and private user and UTS namespaces"]
fn real_https_authentication_and_interrupted_receive() {
    if !available(
        "https",
        &[Path::new(OPENSSL), Path::new(PYTHON), Path::new(UNSHARE)],
    ) {
        return;
    }
    let lab = lab();
    let root = &lab.0;
    let (program, helper) = transport_credentials(root);
    let source = Repository::init_with_git(&root.join("source.git"), &program).unwrap();
    let target = Repository::init(&root.join("repo.git")).unwrap();
    let sink = Repository::init_with_git(&root.join("sink.git"), &program).unwrap();
    strict_repository(&target);
    git(&target, &["config", "http.receivePack", "true"]);
    git(&target, &["config", "receive.unpackLimit", "1"]);
    install_receive_fault(&target);
    let (_server, port) = serve(root);
    let url = format!("https://{}:{port}/repo.git", Ipv4Addr::LOCALHOST);
    let mut remote = Remote {
        url: url.into(),
        ssh_command: None,
        credential_helper: None,
    };
    let record = publish_fixture(&source, root, "payload", dataset(), false);
    assert!(matches!(
        source.push(record.dataset(), record.id(), &remote, root),
        Err(Error::Process("push", _))
    ));
    remote.credential_helper = Some(format!("!{}", quote(&helper)).into());
    let pair = source
        .push(record.dataset(), record.id(), &remote, root)
        .unwrap();
    assert_eq!(
        sink.fetch(record.dataset(), record.id(), &remote, root)
            .unwrap(),
        pair
    );
    assert_eq!(target.list_records(None).unwrap(), [record]);
    verify_interrupted_receive(root, &source, &target, &remote);
}
