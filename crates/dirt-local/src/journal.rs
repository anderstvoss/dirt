use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fmt::Write as _,
    fs::{self, File, OpenOptions},
    io::{self, Write as _},
    os::unix::ffi::OsStringExt as _,
    path::{Path, PathBuf},
};

use dirt_core::{
    hash::HashAlgorithm,
    identity::{CaptureId, DatasetId, RepositoryId},
    manifest::{EntryPath, Timestamp},
};
use dirt_git::Oid;

mod native;
use dirt_platform::{CaptureStart, durable};
use dirt_restic::{PublicationTokens, SnapshotId};
pub(crate) use native::{PublicationRecovery, RestoreRepository};

use crate::{Error, OperationId, checkpoint};

#[derive(Clone, Debug)]
pub(crate) enum Intent {
    Capture {
        start: CaptureStart,
        source: PathBuf,
    },
    Publish {
        destination: RepositoryId,
        recovery: PublicationRecovery,
    },
    Restore {
        destination: PathBuf,
        repository: RestoreRepository,
        backend: RepositoryId,
        replace_empty: bool,
    },
}

impl Intent {
    pub(super) fn names_repository(&self, id: RepositoryId) -> bool {
        match self {
            Self::Capture { .. } => false,
            Self::Publish {
                destination,
                recovery,
            } => *destination == id || recovery.names_replica(id),
            Self::Restore { backend, .. } => *backend == id,
        }
    }

    pub(super) fn has_replicas(&self) -> bool {
        matches!(self, Self::Publish { recovery, .. } if recovery.has_replicas())
    }

    pub(super) fn binding_for(&self, id: RepositoryId) -> Option<&str> {
        match self {
            Self::Publish {
                destination,
                recovery,
            } if *destination == id => Some(recovery.binding()),
            Self::Restore {
                backend,
                repository,
                ..
            } if *backend == id => Some(repository.as_str()),
            _ => None,
        }
    }

    fn legacy_kind(&self) -> &'static str {
        match self {
            Self::Capture { .. } => "capture",
            Self::Publish {
                recovery: PublicationRecovery::Restic { .. },
                ..
            } => "publish",
            Self::Publish {
                recovery: PublicationRecovery::Git { .. },
                ..
            } => "git-publish",
            Self::Restore {
                repository: RestoreRepository::Git(_),
                ..
            } => "git-restore",
            Self::Restore { .. } => "restore",
        }
    }

    fn identifier(&self) -> String {
        match self {
            Self::Capture { .. } => "-".into(),
            Self::Publish { destination, .. } => destination.to_string(),
            Self::Restore { destination, .. } => hex(destination.as_os_str().as_encoded_bytes()),
        }
    }

    pub(super) fn fields(&self) -> String {
        match self {
            Self::Capture { start, source } => {
                let time = start.captured();
                format!(
                    "{} {} {}",
                    time.seconds,
                    time.nanoseconds,
                    hex(source.as_os_str().as_encoded_bytes())
                )
            }
            Self::Publish {
                recovery: PublicationRecovery::Restic { repository, tokens },
                ..
            } => {
                let (complete, record) = tokens.as_pair();
                format!("{} {complete} {record}", repository.as_str())
            }
            Self::Publish {
                recovery:
                    PublicationRecovery::Git {
                        repository,
                        remotes,
                    },
                ..
            } => {
                let mut fields = repository.clone();
                for (id, binding) in remotes {
                    fields.push(' ');
                    fields.push_str(&id.to_string());
                    fields.push(' ');
                    fields.push_str(binding);
                }
                fields
            }
            Self::Restore {
                repository,
                backend,
                replace_empty,
                ..
            } => {
                format!(
                    "{} {backend} {}",
                    repository.as_str(),
                    u8::from(*replace_empty)
                )
            }
        }
    }

    fn parse(
        kind: &str,
        destination: &str,
        capture: CaptureId,
        details: &[&str],
        legacy: bool,
    ) -> Option<Self> {
        if kind == "git-publish" {
            let (repository, tail) = details.split_first()?;
            SnapshotId::parse(repository.strip_prefix("sha256:")?)?;
            let mut remotes = BTreeMap::new();
            let pairs = tail.chunks_exact(2);
            if !pairs.remainder().is_empty() {
                return None;
            }
            for fields in pairs {
                let [id, binding] = fields else {
                    return None;
                };
                let (_, fingerprint) = binding.split_once(':')?;
                if !(binding.starts_with("direct:") || binding.starts_with("network:")) {
                    return None;
                }
                SnapshotId::parse(fingerprint.strip_prefix("sha256:")?)?;
                if remotes
                    .insert(id.parse().ok()?, (*binding).to_owned())
                    .is_some()
                {
                    return None;
                }
            }
            return Some(Self::Publish {
                destination: destination.parse().ok()?,
                recovery: PublicationRecovery::Git {
                    repository: (*repository).to_owned(),
                    remotes,
                },
            });
        }
        let &[first, second, third] = details else {
            return None;
        };
        match kind {
            "capture" if destination == "-" => {
                let time = Timestamp {
                    seconds: first.parse().ok()?,
                    nanoseconds: second.parse().ok()?,
                };
                (time.nanoseconds < 1_000_000_000).then_some(Self::Capture {
                    start: CaptureStart::recorded(capture, time),
                    source: path(third)?,
                })
            }
            "publish" => Some(Self::Publish {
                destination: destination.parse().ok()?,
                recovery: PublicationRecovery::Restic {
                    repository: SnapshotId::parse(first)?,
                    tokens: PublicationTokens::parse(second, third)?,
                },
            }),
            "restore" | "git-restore" => Some(Self::Restore {
                destination: path(destination)?,
                repository: if kind == "restore" {
                    RestoreRepository::Restic(SnapshotId::parse(first)?)
                } else {
                    if legacy && third != "0" {
                        return None;
                    }
                    SnapshotId::parse(first.strip_prefix("sha256:")?)?;
                    RestoreRepository::Git(first.to_owned())
                },
                backend: second.parse().ok()?,
                replace_empty: match third {
                    "0" => false,
                    "1" => true,
                    _ => return None,
                },
            }),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Phase {
    Intent,
    Acquired,
    Validated,
    StorePublished,
    Complete(SnapshotId),
    GitComplete(Oid),
    GitCaptureRef,
    GitRecord(Oid),
    GitPushed(RepositoryId),
    GitDirect(RepositoryId),
    GitDelete(Oid),
    Verified,
    Record(SnapshotId),
    Indexed,
    Restored,
    Materialized(BTreeSet<EntryPath>),
    Moved,
    RolledBack,
    RestoreAborting,
    Cancelled,
    RejectedBackup,
    Forget(SnapshotId),
    Forgotten,
    Done,
}

impl Phase {
    fn fields(&self) -> (&'static str, std::borrow::Cow<'_, str>) {
        use std::borrow::Cow::Borrowed;
        match self {
            Self::Intent => ("intent", Borrowed("-")),
            Self::Acquired => ("acquired", Borrowed("-")),
            Self::Validated => ("validated", Borrowed("-")),
            Self::StorePublished => ("store-published", Borrowed("-")),
            Self::Complete(id) => ("complete", Borrowed(id.as_str())),
            Self::GitComplete(id) => ("git-complete", Borrowed(id.as_str())),
            Self::GitCaptureRef => ("git-capture-ref", Borrowed("-")),
            Self::GitRecord(id) => ("git-record", Borrowed(id.as_str())),
            Self::GitPushed(id) => ("git-pushed", id.to_string().into()),
            Self::GitDirect(id) => ("git-direct-written", id.to_string().into()),
            Self::GitDelete(id) => ("git-delete", Borrowed(id.as_str())),
            Self::Verified => ("verified", Borrowed("-")),
            Self::Record(id) => ("record", Borrowed(id.as_str())),
            Self::Indexed => ("indexed", Borrowed("-")),
            Self::Restored => ("restored", Borrowed("-")),
            Self::Materialized(paths) if paths.is_empty() => ("materialized", Borrowed("-")),
            Self::Materialized(paths) => {
                let paths = paths
                    .iter()
                    .map(|path| hex(&path.components().join(&b'/')))
                    .collect::<Vec<_>>();
                ("materialized", paths.join(",").into())
            }
            Self::Moved => ("moved", Borrowed("-")),
            Self::RolledBack => ("rolled-back", Borrowed("-")),
            Self::RestoreAborting => ("restore-aborting", Borrowed("-")),
            Self::Cancelled => ("cancelled", Borrowed("-")),
            Self::RejectedBackup => ("rejected-backup", Borrowed("-")),
            Self::Forget(id) => ("forget", Borrowed(id.as_str())),
            Self::Forgotten => ("forgotten", Borrowed("-")),
            Self::Done => ("done", Borrowed("-")),
        }
    }

    fn parse(name: &str, detail: &str) -> Option<Self> {
        Some(match (name, detail) {
            ("intent", "-") => Self::Intent,
            ("acquired", "-") => Self::Acquired,
            ("validated", "-") => Self::Validated,
            ("store-published", "-") => Self::StorePublished,
            ("complete", id) => Self::Complete(SnapshotId::parse(id)?),
            ("git-complete", id) => Self::GitComplete(Oid::parse(id)?),
            ("git-capture-ref", "-") => Self::GitCaptureRef,
            ("git-record", id) => Self::GitRecord(Oid::parse(id)?),
            ("git-pushed", id) => Self::GitPushed(id.parse().ok()?),
            ("git-direct-written", id) => Self::GitDirect(id.parse().ok()?),
            ("git-delete", id) => Self::GitDelete(Oid::parse(id)?),
            ("verified", "-") => Self::Verified,
            ("record", id) => Self::Record(SnapshotId::parse(id)?),
            ("indexed", "-") => Self::Indexed,
            ("restored", "-") => Self::Restored,
            ("materialized", "-") => Self::Materialized(BTreeSet::new()),
            ("materialized", paths) => Self::Materialized(
                paths
                    .split(',')
                    .map(|path| {
                        let bytes = unhex(path)?;
                        EntryPath::new(
                            bytes
                                .split(|byte| *byte == b'/')
                                .map(<[u8]>::to_vec)
                                .collect(),
                        )
                        .ok()
                    })
                    .collect::<Option<_>>()?,
            ),
            ("moved", "-") => Self::Moved,
            ("rolled-back", "-") => Self::RolledBack,
            ("restore-aborting", "-") => Self::RestoreAborting,
            ("cancelled", "-") => Self::Cancelled,
            ("rejected-backup", "-") => Self::RejectedBackup,
            ("forget", id) => Self::Forget(SnapshotId::parse(id)?),
            ("forgotten", "-") => Self::Forgotten,
            ("done", "-") => Self::Done,
            _ => return None,
        })
    }

    pub(crate) fn terminal(&self) -> bool {
        matches!(self, Self::Done | Self::Cancelled | Self::Forgotten)
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Operation {
    pub(crate) id: OperationId,
    pub(crate) capture: CaptureId,
    pub(crate) dataset: DatasetId,
    pub(crate) intent: Intent,
    phases: Vec<Phase>,
}

impl Operation {
    pub(crate) fn new(
        id: OperationId,
        capture: CaptureId,
        dataset: DatasetId,
        intent: Intent,
    ) -> Self {
        Self {
            id,
            capture,
            dataset,
            intent,
            phases: vec![Phase::Intent],
        }
    }

    pub(crate) fn phase(&self) -> &Phase {
        self.phases.last().unwrap_or(&Phase::Intent)
    }

    pub(super) fn denied_devices(&self) -> Option<&BTreeSet<EntryPath>> {
        self.phases.iter().find_map(|phase| match phase {
            Phase::Materialized(paths) => Some(paths),
            _ => None,
        })
    }

    fn transition(&self, next: &Phase) -> bool {
        use Phase::{
            Acquired, Cancelled, Done, Intent, Materialized, Moved, RestoreAborting, Restored,
            RolledBack, StorePublished, Validated,
        };
        match &self.intent {
            self::Intent::Capture { .. } => matches!(
                (self.phase(), next),
                (RolledBack, Intent)
                    | (Intent, Acquired)
                    | (Acquired, Validated)
                    | (Validated, StorePublished)
                    | (StorePublished, Done)
                    | (Intent | Acquired | Validated, RolledBack)
            ),
            self::Intent::Publish {
                recovery: PublicationRecovery::Restic { .. },
                ..
            } => self.restic_transition(next),
            self::Intent::Publish {
                recovery: PublicationRecovery::Git { remotes, .. },
                ..
            } => self.git_transition(next, remotes),
            self::Intent::Restore { .. } => matches!(
                (self.phase(), next),
                (Intent, Restored)
                    | (Restored, Materialized(_))
                    | (Materialized(_), Moved)
                    | (Moved, Done)
                    | (Intent | Restored | Materialized(_), RestoreAborting)
                    | (RestoreAborting, Cancelled)
            ),
        }
    }

    fn encode(&self, sequence: usize, phase: &Phase) -> String {
        self.encode_version(sequence, phase, "3")
    }

    fn encode_version(&self, sequence: usize, phase: &Phase, version: &str) -> String {
        let lifecycle = matches!(
            phase,
            Phase::Intent | Phase::Cancelled | Phase::Forgotten | Phase::Done
        );
        let (phase, details) = phase.fields();
        let (phase, details) =
            if version == "3" && matches!(self.intent, Intent::Publish { .. }) && !lifecycle {
                (
                    "native",
                    hex(format!("{phase} {details}").as_bytes()).into(),
                )
            } else {
                (phase, details)
            };
        let (kind, fields) = match (version, &self.intent) {
            ("3", Intent::Publish { .. }) => ("publish", self.recovery_envelope()),
            (
                "3",
                Intent::Restore {
                    backend,
                    replace_empty,
                    repository,
                    ..
                },
            ) => (
                "restore",
                format!(
                    "{backend} {} {} 1 {}",
                    u8::from(*replace_empty),
                    self.intent.legacy_kind(),
                    hex(repository.as_str().as_bytes())
                ),
            ),
            _ => (self.intent.legacy_kind(), self.intent.fields()),
        };
        let payload = format!(
            "{version} {} {sequence} {kind} {} {} {} {phase} {details} {fields}",
            self.id,
            self.capture,
            self.dataset,
            self.intent.identifier(),
        );
        format!("{} {payload}\n", checksum(payload.as_bytes()))
    }

    fn recovery_envelope(&self) -> String {
        format!(
            "{} 1 {}",
            self.intent.legacy_kind(),
            hex(self.intent.fields().as_bytes())
        )
    }

    fn decode(payload: &str) -> Option<(Self, usize, Phase)> {
        let fields: Vec<_> = payload.split(' ').collect();
        let [
            version,
            id,
            sequence,
            kind,
            capture,
            dataset,
            destination,
            name,
            details,
            extra @ ..,
        ] = fields.as_slice()
        else {
            return None;
        };
        let id = id.parse().ok()?;
        let sequence = sequence.parse().ok()?;
        let capture = capture.parse().ok()?;
        let dataset = dataset.parse().ok()?;
        let intent = match (*version, *kind, extra) {
            ("3", "publish", [adapter_kind @ ("publish" | "git-publish"), "1", payload]) => {
                let payload = String::from_utf8(unhex(payload)?).ok()?;
                let details = payload.split(' ').collect::<Vec<_>>();
                Intent::parse(adapter_kind, destination, capture, &details, false)?
            }
            (
                "3",
                "restore",
                [
                    backend,
                    policy,
                    adapter_kind @ ("restore" | "git-restore"),
                    "1",
                    payload,
                ],
            ) => {
                let binding = String::from_utf8(unhex(payload)?).ok()?;
                Intent::parse(
                    adapter_kind,
                    destination,
                    capture,
                    &[&binding, backend, policy],
                    false,
                )?
            }
            ("3", "capture", _)
            | ("2", "git-publish" | "git-restore", _)
            | ("1", "capture" | "publish" | "restore", _) => {
                Intent::parse(kind, destination, capture, extra, true)?
            }
            _ => return None,
        };
        let phase = if *version == "3" && *kind == "publish" && *name == "native" {
            let data = String::from_utf8(unhex(details)?).ok()?;
            let (native_phase, detail) = data.split_once(' ')?;
            Phase::parse(native_phase, detail)?
        } else {
            Phase::parse(name, details)?
        };
        Some((Self::new(id, capture, dataset, intent), sequence, phase))
    }
}

pub(super) fn unhex(encoded: &str) -> Option<Vec<u8>> {
    let bytes = encoded.as_bytes().chunks_exact(2);
    if !bytes.remainder().is_empty() {
        return None;
    }
    bytes
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
        .collect()
}

fn path(encoded: &str) -> Option<PathBuf> {
    let path = PathBuf::from(OsString::from_vec(unhex(encoded)?));
    (path.is_absolute() && !path.as_os_str().as_encoded_bytes().contains(&0)).then_some(path)
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    let mut output = String::new();
    for byte in bytes {
        // Writing into a String is infallible.
        let _ = write!(output, "{byte:02x}");
    }
    output
}

pub(crate) fn checksum(bytes: &[u8]) -> String {
    let mut hash = HashAlgorithm::Sha256.hasher(1);
    hash.update(bytes);
    hash.finalize().to_string()
}

#[derive(Default)]
pub(crate) struct Log {
    pub(crate) operations: BTreeMap<OperationId, Operation>,
    pub(crate) torn_bytes: usize,
    valid_bytes: usize,
}

impl Log {
    fn decode(bytes: &[u8]) -> Result<Self, Error> {
        let mut log = Self::default();
        let mut lines = bytes.split_inclusive(|byte| *byte == b'\n');
        for (index, line) in lines.by_ref().enumerate() {
            let Some(line) = line.strip_suffix(b"\n") else {
                log.torn_bytes = line.len();
                break;
            };
            let corrupt = || Error::CorruptJournal { line: index + 1 };
            let text = std::str::from_utf8(line).map_err(|_| corrupt())?;
            let (digest, payload) = text.split_once(' ').ok_or_else(corrupt)?;
            if checksum(payload.as_bytes()) != digest {
                return Err(corrupt());
            }
            let (op, sequence, phase) = Operation::decode(payload).ok_or_else(corrupt)?;
            let (version, _) = payload.split_once(' ').ok_or_else(corrupt)?;
            if op
                .encode_version(sequence, &phase, version)
                .as_bytes()
                .strip_suffix(b"\n")
                != Some(line)
            {
                return Err(corrupt());
            }
            if let Some(before) = log.operations.get_mut(&op.id) {
                if before.phases.len() != sequence
                    || !before.transition(&phase)
                    || before.encode(sequence, &phase) != op.encode(sequence, &phase)
                {
                    return Err(corrupt());
                }
                before.phases.push(phase);
            } else if sequence == 0 && phase == Phase::Intent {
                log.operations.insert(op.id, op);
            } else {
                return Err(corrupt());
            }
            log.valid_bytes += line.len() + 1;
        }
        Ok(log)
    }
}

pub(crate) struct Journal<'a> {
    pub(super) root: &'a Path,
    _lock: File,
}

impl<'a> Journal<'a> {
    pub(crate) fn lock(root: &'a Path) -> io::Result<Self> {
        Ok(Self {
            root,
            _lock: durable::lock(&root.join("journal.lock"), true)?,
        })
    }

    pub(crate) fn read(&self) -> Result<Log, Error> {
        match fs::read(self.root.join("journal")) {
            Ok(bytes) => Log::decode(&bytes),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Log::default()),
            Err(error) => Err(error.into()),
        }
    }

    pub(crate) fn repair(&self, log: &Log) -> Result<(), Error> {
        if log.torn_bytes != 0 {
            let file = OpenOptions::new()
                .write(true)
                .open(self.root.join("journal"))?;
            file.set_len(log.valid_bytes as u64)?;
            durable::sync_data(&file)?;
        } else if log.valid_bytes != 0 {
            // An interrupted writer may have emitted a complete line before
            // its sync. Make surviving intent durable before replaying it.
            durable::sync_data(
                &OpenOptions::new()
                    .write(true)
                    .open(self.root.join("journal"))?,
            )?;
        }
        discard_replacement(self.root, "journal")?;
        durable::sync_dir(self.root)?;
        Ok(())
    }

    pub(crate) fn begin(&self, operation: &Operation) -> Result<(), Error> {
        let log = self.read()?;
        if log.operations.contains_key(&operation.id) {
            return Err(Error::InvalidTransition(operation.id));
        }
        self.append(&log, operation, 0, &Phase::Intent)
    }

    pub(crate) fn advance(&self, operation: &mut Operation, phase: Phase) -> Result<(), Error> {
        let log = self.read()?;
        let current = log
            .operations
            .get(&operation.id)
            .ok_or(Error::UnknownOperation(operation.id))?;
        if current.phases != operation.phases
            || current.encode(0, &Phase::Intent) != operation.encode(0, &Phase::Intent)
            || !current.transition(&phase)
        {
            return Err(Error::InvalidTransition(operation.id));
        }
        self.append(&log, current, current.phases.len(), &phase)?;
        operation.phases.push(phase);
        Ok(())
    }

    fn append(
        &self,
        log: &Log,
        operation: &Operation,
        sequence: usize,
        phase: &Phase,
    ) -> Result<(), Error> {
        if log.torn_bytes != 0 {
            return Err(Error::TornJournal);
        }
        let path = self.root.join("journal");
        let mut file = match durable::private_file(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                OpenOptions::new().append(true).open(&path)?
            }
            Err(error) => return Err(error.into()),
        };
        let line = operation.encode(sequence, phase);
        #[cfg(test)]
        if crate::armed("journal-torn") {
            file.write_all(&line.as_bytes()[..line.len() / 2])?;
            std::process::abort();
        }
        file.write_all(line.as_bytes())?;
        checkpoint("journal-write");
        durable::sync_data(&file)?;
        checkpoint("journal-sync");
        durable::sync_dir(self.root)?;
        checkpoint(phase.fields().0);
        Ok(())
    }

    pub(crate) fn compact(&self) -> Result<(), Error> {
        let log = self.read()?;
        if log.torn_bytes != 0 {
            return Err(Error::TornJournal);
        }
        replace(self.root, "journal", "compact", |file| {
            for op in log.operations.values().filter(|op| !op.phase().terminal()) {
                for (sequence, phase) in op.phases.iter().enumerate() {
                    file.write_all(op.encode(sequence, phase).as_bytes())?;
                }
            }
            Ok(())
        })
    }
}

pub(crate) fn replace(
    root: &Path,
    name: &str,
    purpose: &'static str,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> Result<(), Error> {
    let temporary = root.join(format!(".{name}.new"));
    discard_replacement(root, name)?;
    let mut file = durable::private_file(&temporary)?;
    write(&mut file)?;
    checkpoint(&format!("{purpose}-write"));
    durable::sync(&file)?;
    checkpoint(&format!("{purpose}-sync"));
    fs::rename(temporary, root.join(name))?;
    checkpoint(&format!("{purpose}-rename"));
    durable::sync_dir(root)?;
    Ok(())
}

pub(crate) fn discard_replacement(root: &Path, name: &str) -> io::Result<()> {
    match fs::remove_file(root.join(format!(".{name}.new"))) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restore_journal_preserves_v1_and_validates_v2() {
        const IDS: &str = "00000000-0000-4000-8000-000000000001 0";
        const CAPTURE_AND_DATASET: &str =
            "00000000-0000-4000-8000-000000000002 00000000-0000-4000-8000-000000000003";
        const REPO: &str = "00000000-0000-4000-8000-000000000004";
        let hash = "a".repeat(64);
        // Literal v1 payload, including a legacy empty-target restore.
        let restic = format!(
            "1 {IDS} restore {CAPTURE_AND_DATASET} 2f746172676574 intent - {hash} {REPO} 1"
        );
        let git = format!(
            "2 {IDS} git-restore {CAPTURE_AND_DATASET} 2f746172676574 intent - sha256:{hash} {REPO} 0"
        );

        for payload in [&restic, &git] {
            let (op, sequence, phase) = Operation::decode(payload).unwrap();
            assert_eq!(phase, Phase::Intent);
            assert_eq!(sequence, 0);
            assert!(op.transition(&Phase::Restored));
            assert_eq!(
                op.encode_version(sequence, &phase, payload.split_once(' ').unwrap().0),
                format!("{} {payload}\n", checksum(payload.as_bytes()))
            );
        }
        assert!(Operation::decode(&git.replacen("2 ", "1 ", 1)).is_none());
        assert!(Operation::decode(&restic.replacen("1 ", "2 ", 1)).is_none());
        assert!(Operation::decode(&format!("{}1", git.strip_suffix('0').unwrap())).is_none());
    }

    #[test]
    fn mixed_journal_advances_and_compacts_an_in_flight_v2_publication() {
        let directory = std::env::temp_dir().join(format!(
            "dirt-journal-migration-{}",
            dirt_platform::new_capture_id(&dirt_platform::OsRandom).unwrap()
        ));
        durable::private_dir(&directory).unwrap();
        let result = mixed_journal(&directory);
        durable::remove_stage(&directory).unwrap();
        result.unwrap();
    }

    fn mixed_journal(directory: &Path) -> Result<(), Error> {
        const CAPTURE: &str = "00000000-0000-4000-8000-000000000002";
        const DATASET: &str = "00000000-0000-4000-8000-000000000003";
        const REPO: &str = "00000000-0000-4000-8000-000000000004";
        let terminal = "00000000-0000-4000-8000-000000000005";
        let pending = "00000000-0000-4000-8000-000000000006";
        let binding = "a".repeat(64);
        let object = "b".repeat(40);
        let mut fixture = String::new();
        let mut v1 = |sequence, phase| {
            let text = format!(
                "1 {terminal} {sequence} capture {CAPTURE} {DATASET} - {phase} - 1000 0 2f736f75726365"
            );
            writeln!(fixture, "{} {text}", checksum(text.as_bytes())).unwrap();
        };
        for (sequence, phase) in ["intent", "acquired", "validated", "store-published", "done"]
            .into_iter()
            .enumerate()
        {
            v1(sequence, phase);
        }
        for (sequence, phase, detail) in [
            (0, "intent", "-"),
            (1, "git-complete", object.as_str()),
            (2, "git-capture-ref", "-"),
        ] {
            let text = format!(
                "2 {pending} {sequence} git-publish {CAPTURE} {DATASET} {REPO} {phase} {detail} sha256:{binding}"
            );
            writeln!(fixture, "{} {text}", checksum(text.as_bytes())).unwrap();
        }
        let path = directory.join("journal");
        fs::write(&path, fixture)?;
        let journal = Journal::lock(directory)?;
        let pending = pending.parse().unwrap();
        let log = journal.read()?;
        assert_eq!(log.operations.len(), 2);
        let mut operation = log.operations[&pending].clone();
        assert_eq!(operation.phase(), &Phase::GitCaptureRef);
        journal.advance(&mut operation, Phase::Verified)?;
        let mixed = fs::read_to_string(&path)?;
        assert_eq!(mixed.lines().last().unwrap().split(' ').nth(1), Some("3"));
        assert_eq!(
            journal.read()?.operations[&pending].phase(),
            &Phase::Verified
        );

        journal.compact()?;
        let compact = fs::read_to_string(&path)?;
        assert_eq!(compact.lines().count(), 4);
        assert!(
            compact
                .lines()
                .all(|line| line.split(' ').nth(1) == Some("3"))
        );
        let log = journal.read()?;
        assert_eq!(log.operations.len(), 1);
        assert_eq!(log.operations[&pending].phase(), &Phase::Verified);
        assert_eq!(
            log.operations[&pending].git_complete().unwrap().as_str(),
            object
        );
        Ok(())
    }
}
