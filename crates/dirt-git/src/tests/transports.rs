use std::{
    net::{Ipv4Addr, TcpListener},
    process::{Child, Stdio},
    thread,
    time::{Duration, Instant},
};

use super::*;

mod https;
mod ssh;

const GIT: &str = "/usr/bin/git";
const SERVER_HOST: &str = "dirt-fixture-receive-host";

fn available(requirement: &str, tools: &[&Path]) -> bool {
    if tools.iter().all(|tool| tool.is_file()) {
        return true;
    }
    let strict = std::env::var("DIRT_TEST_REQUIRE").unwrap_or_default();
    assert!(
        !strict.split(',').any(|field| field == requirement),
        "required {requirement} fixture missing one of {tools:?}"
    );
    eprintln!("skipped {requirement} fixture because a required executable is absent");
    false
}

struct Server {
    child: Child,
    log: PathBuf,
}

impl Server {
    fn start(command: &mut Command, log: PathBuf) -> Self {
        let error = fs::File::create(&log).unwrap();
        let child = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(error)
            .spawn()
            .unwrap();
        Self { child, log }
    }

    fn wait_for(&mut self, mut ready: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !ready() {
            assert!(
                self.child.try_wait().unwrap().is_none() && Instant::now() < deadline,
                "fixture server did not become ready: {}",
                fs::read_to_string(&self.log).unwrap()
            );
            thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn executable(path: &Path, code: &str) {
    // Other test threads spawn commands concurrently. Write in a subprocess
    // so their forked children cannot inherit an open writer before exec.
    success(
        Command::new("/bin/sh")
            .args(["-c", r#"printf '%s' "$1" > "$2""#, "write-fixture", code])
            .arg(path)
            .output()
            .unwrap(),
    );
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn starts_fixture_executables_while_other_tests_spawn_commands() {
    let lab = lab();
    let program = lab.0.join("wrapper with spaces");
    let code = format!(
        "#!/bin/sh\n# {}\nprintf '%s' 'fixture'\n",
        "x".repeat(32_768)
    );
    let start = std::sync::Barrier::new(2);
    thread::scope(|scope| {
        // Keep spawning unrelated commands while the executable is written.
        let start_commands = &start;
        let commands = scope.spawn(move || {
            start_commands.wait();
            for _ in 0..128 {
                success(Command::new("/bin/true").output().unwrap());
            }
        });
        start.wait();
        for _ in 0..64 {
            executable(&program, &code);
            assert_eq!(
                success(Command::new(&program).output().unwrap()),
                b"fixture"
            );
        }
        commands.join().unwrap();
    });
}

fn quote(path: &Path) -> String {
    format!("'{}'", path.to_str().unwrap().replace('\'', "'\"'\"'"))
}

fn strict_repository(repo: &Repository) {
    for (key, value) in [
        ("receive.fsckObjects", "true"),
        ("transfer.fsckObjects", "true"),
        ("receive.autogc", "false"),
    ] {
        git(repo, &["config", key, value]);
    }
}

#[test]
fn selects_a_canonical_absolute_git_installation() {
    let lab = lab();
    let root = &lab.0;
    let dir = root.join("private-prefix");
    let alias = root.join("prefix-link");
    fs::create_dir(&dir).unwrap();
    symlink(&dir, &alias).unwrap();
    let helpers = dir.join("helpers");
    fs::create_dir(&helpers).unwrap();
    let program = dir.join("git");
    executable(
        &program,
        &format!(
            r#"#!/bin/sh
if [ "$1" = --exec-path ]; then printf '%s\n' {}; exit 0; fi
if [ "$1" = version ]; then exec {GIT} "$@"; fi
[ "$PATH" = {}:/usr/bin:/bin ] && [ "$GIT_EXEC_PATH" = {} ] || exit 129
exec {GIT} "$@"
"#,
            quote(&helpers),
            quote(&dir),
            quote(&helpers)
        ),
    );
    let repo_path = root.join("source.git");
    let from_alias = alias.join("git");
    let repo = Repository::init_with_git(&repo_path, &from_alias).unwrap();
    let repo = Repository::open_with_git(repo.path(), &from_alias).unwrap();
    assert_eq!(repo.git_program(), program.canonicalize().unwrap());
    let record = publish_fixture(&repo, root, "payload", dataset(), false);

    let target = Repository::init(&root.join("target.git")).unwrap();
    let url = file_remote(target.path());
    assert!(url.binding_with_git(&from_alias).is_ok());
    repo.push(record.dataset(), record.id(), &url, root)
        .unwrap();
    assert_eq!(target.list_records(None).unwrap(), [record]);

    let relative = Path::new("private-prefix/git");
    let rejected = root.join("must-not-exist");
    assert!(matches!(Repository::init_with_git(&rejected, relative),
        Err(Error::RelativeGitPath(path)) if path == relative));
    assert!(!rejected.exists());
    assert!(matches!(Repository::open_with_git(repo.path(), relative),
        Err(Error::RelativeGitPath(path)) if path == relative));
}
