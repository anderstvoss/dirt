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
use dirt_platform::{CaptureStart, durable};
use dirt_restic::{PublicationTokens, SnapshotId};

use crate::{Error, OperationId, checkpoint};

#[derive(Clone, Debug)]
pub(crate) enum Intent {
    Capture {
        start: CaptureStart,
        source: PathBuf,
    },
    Publish {
        destination: RepositoryId,
        repository: SnapshotId,
        tokens: PublicationTokens,
    },
    GitPublish {
        destination: RepositoryId,
        repository: String,
        remotes: BTreeMap<RepositoryId, String>,
    },
    Restore {
        destination: PathBuf,
        repository: RestoreRepository,
        backend: RepositoryId,
        replace_empty: bool,
    },
}

#[derive(Clone, Debug)]
pub(super) enum RestoreRepository {
    Restic(SnapshotId),
    Git(String),
}

impl RestoreRepository {
    fn as_str(&self) -> &str {
        match self {
            Self::Restic(id) => id.as_str(),
            Self::Git(binding) => binding,
        }
    }
}

impl Intent {
    fn kind(&self) -> &'static str {
        match self {
            Self::Capture { .. } => "capture",
            Self::Publish { .. } => "publish",
            Self::GitPublish { .. } => "git-publish",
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
            Self::Publish { destination, .. } | Self::GitPublish { destination, .. } => {
                destination.to_string()
            }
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
                repository, tokens, ..
            } => {
                let (complete, record) = tokens.as_pair();
                format!("{} {complete} {record}", repository.as_str())
            }
            Self::GitPublish {
                repository,
                remotes,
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

    fn parse(kind: &str, destination: &str, capture: CaptureId, details: &[&str]) -> Option<Self> {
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
            return Some(Self::GitPublish {
                destination: destination.parse().ok()?,
                repository: (*repository).to_owned(),
                remotes,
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
                repository: SnapshotId::parse(first)?,
                tokens: PublicationTokens::parse(second, third)?,
            }),
            "restore" | "git-restore" => Some(Self::Restore {
                destination: path(destination)?,
                repository: if kind == "restore" {
                    RestoreRepository::Restic(SnapshotId::parse(first)?)
                } else {
                    if third != "0" {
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

    pub(crate) fn snapshots(&self) -> (Option<&SnapshotId>, Option<&SnapshotId>) {
        let complete = self.phases.iter().find_map(|phase| match phase {
            Phase::Complete(id) => Some(id),
            _ => None,
        });
        let record = self.phases.iter().find_map(|phase| match phase {
            Phase::Record(id) => Some(id),
            _ => None,
        });
        (complete, record)
    }

    pub(super) fn git_complete(&self) -> Option<&Oid> {
        self.phases.iter().find_map(|phase| match phase {
            Phase::GitComplete(id) => Some(id),
            _ => None,
        })
    }

    pub(super) fn git_record(&self) -> Option<&Oid> {
        self.phases.iter().find_map(|phase| match phase {
            Phase::GitRecord(id) => Some(id),
            _ => None,
        })
    }

    pub(super) fn pushed(&self, id: RepositoryId) -> bool {
        self.phases.contains(&Phase::GitPushed(id)) || self.phases.contains(&Phase::GitDirect(id))
    }

    fn git_transition(&self, next: &Phase, remotes: &BTreeMap<RepositoryId, String>) -> bool {
        use Phase::{
            Done, Forgotten, GitCaptureRef, GitComplete, GitDelete, GitDirect, GitPushed,
            GitRecord, Indexed, Intent, Verified,
        };
        match (self.phase(), next) {
            (Intent, GitComplete(_))
            | (GitComplete(_), GitCaptureRef)
            | (GitCaptureRef, Verified)
            | (Verified, GitRecord(_))
            | (Indexed, Done)
            | (GitDelete(_), Forgotten) => true,
            (GitRecord(_) | GitDirect(_) | GitPushed(_), GitDirect(id) | GitPushed(id)) => {
                let kind = if matches!(next, GitDirect(_)) {
                    "direct:"
                } else {
                    "network:"
                };
                remotes.keys().find(|remote| !self.pushed(**remote)) == Some(id)
                    && remotes
                        .get(id)
                        .is_some_and(|binding| binding.starts_with(kind))
            }
            (GitRecord(_) | GitDirect(_) | GitPushed(_), Indexed) => {
                remotes.keys().all(|id| self.pushed(*id))
            }
            (Intent | GitComplete(_) | GitCaptureRef | Verified, GitDelete(id)) => {
                self.git_complete().is_none_or(|complete| complete == id)
            }
            _ => false,
        }
    }

    fn transition(&self, next: &Phase) -> bool {
        use Phase::{
            Acquired, Cancelled, Complete, Done, Forget, Forgotten, Indexed, Intent, Materialized,
            Moved, Record, RejectedBackup, RestoreAborting, Restored, RolledBack, StorePublished,
            Validated, Verified,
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
            self::Intent::Publish { .. } => matches!(
                (self.phase(), next),
                (Intent, Complete(_))
                    | (Complete(_), Verified)
                    | (Verified, Record(_))
                    | (Record(_), Indexed)
                    | (Indexed, Done)
                    | (Intent | Verified, RejectedBackup)
                    | (RejectedBackup, Cancelled)
                    | (Intent | Complete(_) | Verified | RejectedBackup, Forget(_))
                    | (Forget(_), Forgotten)
            ),
            self::Intent::GitPublish { remotes, .. } => self.git_transition(next, remotes),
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
        let (phase, details) = phase.fields();
        let payload = format!(
            "{} {} {sequence} {} {} {} {} {phase} {details} {}",
            if matches!(self.intent.kind(), "git-publish" | "git-restore") {
                "2"
            } else {
                "1"
            },
            self.id,
            self.intent.kind(),
            self.capture,
            self.dataset,
            self.intent.identifier(),
            self.intent.fields()
        );
        format!("{} {payload}\n", checksum(payload.as_bytes()))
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
        if !matches!(
            (*version, *kind),
            ("2", "git-publish" | "git-restore") | ("1", "capture" | "publish" | "restore")
        ) {
            return None;
        }
        let intent = Intent::parse(kind, destination, capture, extra)?;
        let phase = Phase::parse(name, details)?;
        Some((Self::new(id, capture, dataset, intent), sequence, phase))
    }
}

fn unhex(encoded: &str) -> Option<Vec<u8>> {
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
            if op.encode(sequence, &phase).as_bytes().strip_suffix(b"\n") != Some(line) {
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
    root: &'a Path,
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
        if current.phases != operation.phases || !current.transition(&phase) {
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
                op.encode(sequence, &phase),
                format!("{} {payload}\n", checksum(payload.as_bytes()))
            );
        }
        assert!(Operation::decode(&git.replacen("2 ", "1 ", 1)).is_none());
        assert!(Operation::decode(&restic.replacen("1 ", "2 ", 1)).is_none());
        assert!(Operation::decode(&format!("{}1", git.strip_suffix('0').unwrap())).is_none());
    }
}
