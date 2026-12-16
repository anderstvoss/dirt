//! Samples the allocated regular-file bytes simultaneously visible in the
//! fixture's storage roles. This module is compiled only into the test binary.
use std::{
    collections::HashSet,
    ffi::OsStr,
    os::{
        fd::AsRawFd as _,
        unix::{fs::symlink, net::UnixListener},
    },
    sync::{Condvar, Mutex},
    time::{Duration, Instant},
};

use super::*;

const MIB: u64 = 1024 * 1024;
const PAYLOAD_BYTES: u64 = 256 * MIB;
const SPARSE_BYTES: u64 = 64 * MIB;
const PERIOD: Duration = Duration::from_millis(25);

enum Role {
    Catalog,
    Scratch,
    Readback,
    Payload,
    Native,
    Cache,
}

#[derive(Default)]
struct Sample {
    bytes: [u64; 6],
    seen: HashSet<(u64, u64)>,
}

fn absent(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

impl Sample {
    fn at(root: &Path) -> io::Result<Self> {
        let mut sample = Self::default();
        sample.walk(root, root, None)?;
        Ok(sample)
    }

    fn walk(&mut self, root: &Path, path: &Path, inherited: Option<usize>) -> io::Result<()> {
        let role = Self::role(root, path).or(inherited);
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if absent(&error) => return Ok(()),
            Err(error) => return Err(error),
        };
        if metadata.is_dir() {
            let children = match fs::read_dir(path) {
                Ok(children) => children,
                Err(error) if absent(&error) => return Ok(()),
                Err(error) => return Err(error),
            };
            for entry in children {
                let entry = entry?;
                if path == root
                    && matches!(entry.file_name().as_encoded_bytes(), b"source" | b"output")
                {
                    continue;
                }
                self.walk(root, &entry.path(), role)?;
            }
        } else if metadata.is_file()
            && let Some(role) = role
            && self.seen.insert((metadata.dev(), metadata.ino()))
        {
            self.bytes[role] += 512 * metadata.blocks();
        }
        Ok(())
    }

    fn role(root: &Path, path: &Path) -> Option<usize> {
        let relative = path.strip_prefix(root).ok()?;
        let names: Vec<_> = relative.iter().map(OsStr::as_encoded_bytes).collect();
        let role = match names.as_slice() {
            [b"state", b"catalog" | b".catalog.new" | b"store"] => Role::Catalog,
            [b"state", b"store", b"captures", _, b"payload"] => Role::Payload,
            [b"state", b"work"] => Role::Scratch,
            [stage] if stage.starts_with(b".dirt-stage-") => Role::Scratch,
            [stage, b"native"] if stage.starts_with(b".dirt-stage-") => Role::Readback,
            [
                b"state",
                b"work",
                _,
                stage,
                b"before-ref" | b"readback" | b"source" | b"target",
            ] if stage.starts_with(b".dirt-git-") => Role::Readback,
            [b"state", b"work", _, stage]
                if stage.starts_with(b".dirt-restic-") && path.join("native").is_dir() =>
            {
                Role::Readback
            }
            [b"main.git" | b"remote-a.git" | b"repo"] => Role::Native,
            [b"cache"] => Role::Cache,
            _ => return None,
        };
        Some(role as usize)
    }
}

#[derive(Default)]
struct Peaks {
    bytes: [u64; 6],
    combined_scratch: u64,
    samples: u64,
}

impl Peaks {
    fn observe(&mut self, root: &Path) -> io::Result<()> {
        let bytes = Sample::at(root)?.bytes;
        for (peak, value) in self.bytes.iter_mut().zip(bytes) {
            *peak = (*peak).max(value);
        }
        self.combined_scratch = self
            .combined_scratch
            .max(bytes[Role::Scratch as usize] + bytes[Role::Readback as usize]);
        self.samples += 1;
        Ok(())
    }

    #[allow(clippy::cast_precision_loss)]
    fn print(&self, name: &str, time: Duration) {
        let mib = |count: u64| count as f64 / MIB as f64;
        let [catalog, scratch, readback, payload, native, cache] = self.bytes.map(mib);
        println!(
            "| {name} | {catalog:.2} | {scratch:.2} | {readback:.2} | {:.2} | {payload:.2} | {native:.2} | {cache:.2} | {:.1} | {} |",
            mib(self.combined_scratch),
            time.as_secs_f64(),
            self.samples
        );
        let payload_budget = if env::var_os("DIRT_TEST_PEAK_SPARSE").is_some() {
            PAYLOAD_BYTES + SPARSE_BYTES
        } else {
            PAYLOAD_BYTES
        };
        // Git can hold the outbound tree and two extractions of the complete
        // tree at once. Allow additional space for metadata and native temporaries.
        assert!(
            self.combined_scratch <= 3 * payload_budget + 32 * MIB,
            "{name}"
        );
    }
}

fn measure<T>(root: &Path, name: &str, work: impl FnOnce() -> T) -> T {
    let mut peaks = Peaks::default();
    let complete = (Mutex::new(false), Condvar::new());
    let started = Instant::now();
    let result = std::thread::scope(|scope| {
        peaks.observe(root).unwrap();
        let monitor = scope.spawn(|| {
            loop {
                let (done, _) = complete
                    .1
                    .wait_timeout_while(complete.0.lock().unwrap(), PERIOD, |done| !*done)
                    .unwrap();
                if *done {
                    break;
                }
                drop(done);
                peaks.observe(root).unwrap();
            }
        });
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work));
        *complete.0.lock().unwrap() = true;
        complete.1.notify_all();
        monitor.join().unwrap();
        match result {
            Ok(result) => result,
            Err(error) => std::panic::resume_unwind(error),
        }
    });
    peaks.observe(root).unwrap();
    peaks.print(name, started.elapsed());
    result
}

fn fixture_bytes(rng: &mut u64, path: &Path, size: u64) {
    let mut file = File::create(path).unwrap();
    let mut remaining = size;
    let mut buffer = vec![0; 64 * 1024];
    while remaining != 0 {
        let n = usize::try_from(remaining.min(buffer.len() as u64)).unwrap();
        for chunk in buffer[..n].chunks_exact_mut(8) {
            *rng ^= *rng << 13;
            *rng ^= *rng >> 7;
            *rng ^= *rng << 17;
            chunk.copy_from_slice(&rng.to_le_bytes());
        }
        file.write_all(&buffer[..n]).unwrap();
        remaining -= n as u64;
    }
}

fn fixture_tree(lab: &Lab) {
    let source = lab.0.join("source");
    fs::remove_file(source.join("file")).unwrap();
    let mut seed = 0x045c_2c0e_6d02_89ad;
    for i in 0..16 {
        let group = source.join(format!("group-{i}"));
        fs::create_dir(&group).unwrap();
        for j in 0..32 {
            fixture_bytes(&mut seed, &group.join(format!("small-{j}")), 16 * 1024);
        }
    }
    for i in 0..4 {
        fixture_bytes(&mut seed, &source.join(format!("large-{i}")), 62 * MIB);
    }
    if env::var_os("DIRT_TEST_PEAK_SPARSE").is_some() {
        use std::os::unix::fs::FileExt as _;
        let file = File::create(source.join("sparse")).unwrap();
        file.set_len(SPARSE_BYTES).unwrap();
        file.write_all_at(&[0x5a; 4096], 4 * MIB).unwrap();
        file.write_all_at(&[0x6b; 4096], 48 * MIB).unwrap();
        file.sync_all().unwrap();
    }
    fs::hard_link(source.join("large-0"), source.join("hardlink-0")).unwrap();
    fs::hard_link(source.join("large-0"), source.join("hardlink-1")).unwrap();
    symlink("large-0", source.join("symlink")).unwrap();
    successful(Command::new("/usr/bin/mkfifo").arg(source.join("fifo")));
    let source_fd = File::open(&source).unwrap();
    let socket_path = format!("/proc/self/fd/{}/socket", source_fd.as_raw_fd());
    drop(UnixListener::bind(socket_path).unwrap());
    for (name, kind, major, minor) in [
        ("char-device", "c", "1", "3"),
        ("block-device", "b", "7", "0"),
    ] {
        let output = Command::new("/usr/bin/mknod")
            .env("LC_ALL", "C")
            .arg(source.join(name))
            .args([kind, major, minor])
            .output()
            .unwrap();
        if !output.status.success() {
            assert!(
                String::from_utf8_lossy(&output.stderr).contains("Operation not permitted"),
                "{output:?}"
            );
            println!("device fixture {name}: CAP_MKNOD unavailable");
        }
    }
}

fn open_git<'a>(lab: &Lab, repo: &'a dirt_git::Repository) -> Local<'a> {
    let (local, _) = Local::open(
        &lab.0.join("state"),
        TestBindings::from([(
            destination(),
            Box::new(GitDestination {
                repository: repo,
                remotes: git_remotes(lab).into_iter().take(1).collect(),
            }) as Box<dyn RepositoryBackend>,
        )]),
        ORPHANS,
    )
    .unwrap();
    local
}

pub(super) fn child(lab: &Lab) {
    let repo = dirt_git::Repository::open(&lab.0.join("main.git")).unwrap();
    let local = open_git(lab, &repo);
    let capture = fs::read_to_string(lab.0.join("capture-id"))
        .unwrap()
        .parse()
        .unwrap();
    local.publish_to(capture, destination(), &OsRandom).unwrap();
}

fn exercise(local: &Local<'_>, lab: &Lab, backend: &str, point: &str, child: &str, replay: bool) {
    fixture_tree(lab);
    let record = if backend == "Git" && !replay {
        measure(&lab.0, "Capture to local store", || lab.capture(local))
    } else {
        lab.capture(local)
    };
    if replay {
        fs::write(lab.0.join("capture-id"), record.id().to_string()).unwrap();
        lab.crash(child, point);
        let report = measure(
            &lab.0,
            &format!("{backend} interrupted publish replay"),
            || recover_after_inherited_lock(local, RESUME),
        );
        assert!(
            matches!(report.operations.as_slice(), [entry] if matches!(entry.action, RecoveryAction::PublicationCompleted))
        );
    } else {
        measure(&lab.0, &format!("{backend} publish"), || {
            local
                .publish_to(record.id(), destination(), &OsRandom)
                .unwrap();
        });
        let report = measure(&lab.0, &format!("{backend} restore"), || {
            local
                .restore_from_repository(
                    dataset(),
                    record.id(),
                    destination(),
                    &lab.0.join("output"),
                    RestorePolicy::NoReplace,
                    &OsRandom,
                )
                .unwrap()
        });
        assert!(report.matches_except_denied_devices());
    }
    assert_eq!(
        local
            .publication_status(record.id(), destination())
            .unwrap(),
        PublicationStatus::Available
    );
    lab.assert_work_empty();
}

#[test]
#[ignore = "manual ext4 workload, excluded from required hosted shards"]
fn peak_storage_roles() {
    if env::var_os("DIRT_TEST_RESTIC").is_none() {
        require_or_skip("restic", "peak measurement requires DIRT_TEST_RESTIC");
        return;
    }
    if !Command::new("unshare")
        .args(["--user", "--map-root-user", "--mount", "--uts", "true"])
        .status()
        .unwrap()
        .success()
    {
        require_or_skip(
            "userns",
            "peak measurement requires private Linux namespaces",
        );
        return;
    }
    let scratch = env::temp_dir();
    let fs_type = successful(
        Command::new("findmnt")
            .args(["-no", "FSTYPE", "-T"])
            .arg(scratch),
    );
    if fs_type.trim() != "ext4" {
        require_or_skip("ext4", "peak measurement requires ext4 scratch");
        return;
    }
    println!(
        "| Operation | Catalog MiB | Scratch MiB | Readback MiB | Combined scratch peak MiB | Local payload MiB | Native repo MiB | Cache MiB | Seconds | Samples |"
    );
    println!("| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |");
    for replay in [false, true] {
        let lab = Lab::new();
        let repo = dirt_git::Repository::init(&lab.0.join("main.git")).unwrap();
        dirt_git::Repository::init(&lab.0.join("remote-a.git")).unwrap();
        let local = open_git(&lab, &repo);
        exercise(
            &local,
            &lab,
            "Git",
            "git-direct-after-capture-ref",
            "peak-git",
            replay,
        );
    }
    for replay in [false, true] {
        let lab = Lab::new();
        let repo = lab.new_restic();
        let (local, _) = lab.with_restic(&repo, ORPHANS);
        exercise(&local, &lab, "Restic", "native-complete", "publish", replay);
    }
}
