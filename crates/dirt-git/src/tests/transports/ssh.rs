use std::fmt::Write as _;

use super::*;

const DEFAULT_SSHD: &str = "/usr/sbin/sshd";
const CLIENT: &str = "/usr/bin/ssh";
const KEYGEN: &str = "/usr/bin/ssh-keygen";
const AGENT_VARS: &[&str] = &[
    "SSH_AUTH_SOCK",
    "SSH_AGENT_PID",
    "SSH_ASKPASS",
    "SSH_ASKPASS_REQUIRE",
    "GIT_SSH",
];

fn key(path: &Path) {
    success(
        Command::new(KEYGEN)
            .args(["-q", "-t", "ed25519", "-N", "", "-C", "dirt-fixture", "-f"])
            .arg(path)
            .output()
            .unwrap(),
    );
}

fn configuration(root: &Path, port: u16, user: &str) -> PathBuf {
    let cfg = root.join("sshd-config");
    let host = root.join("server-key");
    let authorized = root.join("authorized");
    key(&host);
    key(&root.join("client-key"));
    let public = fs::read_to_string(root.join("client-key.pub")).unwrap();
    fs::write(&authorized, format!("restrict {public}")).unwrap();
    fs::write(&cfg,format!(
        "Port {port}\nListenAddress {}\nHostKey {}\nAuthorizedKeysFile {}\nPidFile {}\nAllowUsers {user}\nStrictModes no\nUsePAM no\nPasswordAuthentication no\nKbdInteractiveAuthentication no\nPermitRootLogin no\nDisableForwarding yes\n",
        Ipv4Addr::LOCALHOST,host.display(),authorized.display(),root.join("pid").display()
    )).unwrap();
    let public = fs::read_to_string(root.join("server-key.pub")).unwrap();
    fs::write(
        root.join("known"),
        format!("[{}]:{port} {public}", Ipv4Addr::LOCALHOST),
    )
    .unwrap();
    cfg
}

fn transport(root: &Path) -> PathBuf {
    let wrapper = root.join("ssh-client");
    let mut code = String::from("#!/bin/sh\n");
    for var in AGENT_VARS {
        writeln!(code, "[ \"${{{var}+set}}\" != set ] || exit 125").unwrap();
    }
    writeln!(
        code,
        "exec {CLIENT} -F /dev/null -o BatchMode=yes -o IdentitiesOnly=yes -o IdentityAgent=none -o StrictHostKeyChecking=yes -o UserKnownHostsFile={} -i {} \"$@\"",
        quote(&root.join("known")), quote(&root.join("client-key"))
    ).unwrap();
    executable(&wrapper, &code);
    wrapper
}

#[test]
fn real_ssh_fixture_client() {
    let Some(root) = std::env::var_os("DIRT_SSH_FIXTURE_ROOT") else {
        return;
    };
    let root = PathBuf::from(root);
    for var in AGENT_VARS {
        assert!(std::env::var_os(var).is_some());
    }
    let source = Repository::init(&root.join("source.git")).unwrap();
    let sink = Repository::init(&root.join("sink.git")).unwrap();
    let record = publish_fixture(&source, &root, "payload", dataset(), false);
    let remote = Remote {
        url: fs::read_to_string(root.join("ssh-url")).unwrap().into(),
        ssh_command: Some(quote(&transport(&root)).into()),
        credential_helper: None,
    };
    let pair = source
        .push(record.dataset(), record.id(), &remote, &root)
        .unwrap();
    assert_eq!(
        sink.fetch(record.dataset(), record.id(), &remote, &root)
            .unwrap(),
        pair
    );
    assert_eq!(sink.list_records(None).unwrap(), [record]);
}

#[test]
#[ignore = "requires an OpenSSH server and client"]
fn real_ssh_transport_with_explicit_identity() {
    let program = std::env::var_os("DIRT_TEST_SSHD")
        .map_or_else(|| PathBuf::from(DEFAULT_SSHD), PathBuf::from);
    if !available("ssh", &[&program, Path::new(CLIENT), Path::new(KEYGEN)]) {
        return;
    }
    let lab = lab();
    let root = &lab.0;
    let target = Repository::init(&root.join("target.git")).unwrap();
    strict_repository(&target);
    let user = success(Command::new("/usr/bin/id").arg("-un").output().unwrap());
    let user = std::str::from_utf8(&user).unwrap().trim();
    let reservation = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = reservation.local_addr().unwrap().port();
    let config = configuration(root, port, user);
    let mut command = Command::new(&program);
    command.args(["-D", "-e", "-f"]).arg(config);
    // An archive extracted in scratch can specify its building blocks explicitly.
    if program != Path::new(DEFAULT_SSHD) {
        let helpers = program
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("lib/openssh");
        for (option, child) in [
            ("SshdSessionPath", "sshd-session"),
            ("SshdAuthPath", "sshd-auth"),
        ] {
            let path = helpers.join(child);
            if path.is_file() {
                command
                    .arg("-o")
                    .arg(format!("{option}={}", path.display()));
            }
        }
    }
    drop(reservation);
    let mut server = Server::start(&mut command, root.join("sshd.log"));
    server.wait_for(|| std::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_ok());
    let url = format!(
        "ssh://{user}@{}:{port}{}",
        Ipv4Addr::LOCALHOST,
        target.path().display()
    );
    fs::write(root.join("ssh-url"), url).unwrap();
    let mut client = Command::new(std::env::current_exe().unwrap());
    client
        .args([
            "--exact",
            "tests::transports::ssh::real_ssh_fixture_client",
            "--nocapture",
        ])
        .env("DIRT_SSH_FIXTURE_ROOT", root);
    for variable in AGENT_VARS {
        client.env(variable, root.join("inherited-agent-fixture"));
    }
    let output = client.output().unwrap();
    assert!(
        output.status.success(),
        "{}\nssh server:\n{}",
        String::from_utf8_lossy(&output.stderr),
        fs::read_to_string(&server.log).unwrap()
    );
    assert_eq!(target.list_records(None).unwrap().len(), 1);
}
