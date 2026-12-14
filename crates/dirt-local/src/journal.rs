use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fmt::Write as _,
    fs::{self, File, OpenOptions},
    io::{self, Write as _},
    os::unix::ffi::OsStringExt as _,
    path::{Path, PathBuf},
};

use dirt_backend::{Checkpoint, RecoveryPayload, SealDigest};
use dirt_core::{
    hash::HashAlgorithm,
    identity::{CaptureId, DatasetId, RepositoryId},
    manifest::{EntryPath, Timestamp},
};
use dirt_platform::{CaptureStart, durable};

use crate::{Error, OperationId, checkpoint};

#[derive(Clone, Debug)]
pub(crate) enum Intent {
    Capture {
        start: CaptureStart,
        source: PathBuf,
    },
    Publish {
        destination: RepositoryId,
        recovery: RecoveryPayload,
        seal: Option<SealDigest>,
    },
    Restore {
        destination: PathBuf,
        repository: RecoveryPayload,
        backend: RepositoryId,
        replace_empty: bool,
    },
}

impl Intent {
    fn identifier(&self) -> String {
        match self {
            Self::Capture { .. } => "-".into(),
            Self::Publish { destination, .. } => destination.to_string(),
            Self::Restore { destination, .. } => hex(destination.as_os_str().as_encoded_bytes()),
        }
    }
}

// These names are the on-disk v1–v3 framing aliases. Native grammar is
// deliberately left to the adapter identified by the envelope.
fn wire_kind(adapter: &str, restore: bool) -> &str {
    match (adapter, restore) {
        ("git", true) => "git-restore",
        ("git", false) => "git-publish",
        ("restic", true) => "restore",
        ("restic", false) => "publish",
        _ => adapter,
    }
}

fn adapter_kind(wire: &str) -> &str {
    match wire {
        "git-restore" | "git-publish" => "git",
        "restore" | "publish" => "restic",
        _ => wire.strip_prefix("adapter-").unwrap_or(wire),
    }
}

fn envelope(payload: &RecoveryPayload, restore: bool) -> String {
    let tag = match payload.adapter() {
        "git" | "restic" => wire_kind(payload.adapter(), restore).to_owned(),
        adapter => format!("adapter-{adapter}"),
    };
    format!(
        "{tag} {} {}",
        payload.version(),
        hex(payload.text().as_bytes())
    )
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RootReplacement {
    pub(super) original: (u64, u64),
    pub(super) staged: (u64, u64),
    pub(super) manifest: String,
}

impl RootReplacement {
    fn encode(&self) -> String {
        format!(
            "{},{},{},{},{}",
            self.original.0,
            self.original.1,
            self.staged.0,
            self.staged.1,
            hex(self.manifest.as_bytes())
        )
    }

    fn decode(encoded: &str) -> Option<Self> {
        let fields: Vec<_> = encoded.split(',').collect();
        let [old_dev, old_ino, new_dev, new_ino, bytes] = fields.as_slice() else {
            return None;
        };
        let manifest = String::from_utf8(unhex(bytes)?).ok()?;
        let decoded = dirt_core::encoding::decode_manifest(&manifest).ok()?;
        let root = decoded.root()?;
        if !decoded.entries().is_empty()
            || root.metadata.mode.is_none()
            || root.metadata.owner.is_none()
            || root.metadata.mtime.is_none()
            || root.metadata.xattrs.is_none()
            || !root.metadata.extended.is_empty()
        {
            return None;
        }
        Some(Self {
            original: (old_dev.parse().ok()?, old_ino.parse().ok()?),
            staged: (new_dev.parse().ok()?, new_ino.parse().ok()?),
            manifest,
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Phase {
    Intent,
    Acquiring(String),
    AcquisitionReported(String),
    Acquired,
    Validated,
    Sealed(SealDigest),
    PublicationBound(SealDigest),
    CaptureCancelling,
    CaptureDiscarding,
    StorePublished,
    Native(Checkpoint),
    Restored,
    RestoreSealed(SealDigest),
    Materialized(BTreeSet<EntryPath>, Option<RootReplacement>),
    Moved,
    RolledBack,
    RestoreAborting,
    Cancelled,
    Forgotten,
    Done,
}

impl Phase {
    fn fields(&self) -> (&str, std::borrow::Cow<'_, str>) {
        use std::borrow::Cow::Borrowed;
        match self {
            Self::Intent => ("intent", Borrowed("-")),
            Self::Acquiring(context) => ("acquiring", hex(context.as_bytes()).into()),
            Self::AcquisitionReported(report) => {
                ("acquisition-reported", hex(report.as_bytes()).into())
            }
            Self::Sealed(digest) => ("sealed", digest.to_string().into()),
            Self::PublicationBound(digest) => ("publication-bound", digest.to_string().into()),
            Self::CaptureCancelling => ("capture-cancelling", Borrowed("-")),
            Self::CaptureDiscarding => ("capture-discarding", Borrowed("-")),
            Self::Acquired => ("acquired", Borrowed("-")),
            Self::Validated => ("validated", Borrowed("-")),
            Self::StorePublished => ("store-published", Borrowed("-")),
            Self::Native(point) => (point.name(), Borrowed(point.detail())),
            Self::RestoreSealed(digest) => ("restore-sealed", digest.to_string().into()),
            Self::Restored => ("restored", Borrowed("-")),
            Self::Materialized(paths, root) => {
                let paths = if paths.is_empty() {
                    "-".into()
                } else {
                    paths
                        .iter()
                        .map(|path| hex(&path.components().join(&b'/')))
                        .collect::<Vec<_>>()
                        .join(",")
                };
                let detail = root.as_ref().map_or_else(
                    || paths.clone(),
                    |root| format!("{paths}/{}", root.encode()),
                );
                ("materialized", detail.into())
            }
            Self::Moved => ("moved", Borrowed("-")),
            Self::RolledBack => ("rolled-back", Borrowed("-")),
            Self::RestoreAborting => ("restore-aborting", Borrowed("-")),
            Self::Cancelled => ("cancelled", Borrowed("-")),
            Self::Forgotten => ("forgotten", Borrowed("-")),
            Self::Done => ("done", Borrowed("-")),
        }
    }

    fn parse(name: &str, detail: &str) -> Option<Self> {
        Some(match (name, detail) {
            ("intent", "-") => Self::Intent,
            ("acquiring", context) => Self::Acquiring(String::from_utf8(unhex(context)?).ok()?),
            ("acquisition-reported", report) => {
                Self::AcquisitionReported(String::from_utf8(unhex(report)?).ok()?)
            }
            ("sealed", digest) => Self::Sealed(digest.parse().ok()?),
            ("publication-bound", digest) => Self::PublicationBound(digest.parse().ok()?),
            ("capture-cancelling", "-") => Self::CaptureCancelling,
            ("capture-discarding", "-") => Self::CaptureDiscarding,
            ("acquired", "-") => Self::Acquired,
            ("validated", "-") => Self::Validated,
            ("store-published", "-") => Self::StorePublished,
            ("restore-sealed", digest) => Self::RestoreSealed(digest.parse().ok()?),
            ("restored", "-") => Self::Restored,
            ("materialized", detail) => {
                let (paths, root) = match detail.split_once('/') {
                    Some((paths, root)) => (paths, Some(RootReplacement::decode(root)?)),
                    None => (detail, None),
                };
                let denied = if paths == "-" {
                    BTreeSet::new()
                } else {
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
                        .collect::<Option<_>>()?
                };
                Self::Materialized(denied, root)
            }
            ("moved", "-") => Self::Moved,
            ("rolled-back", "-") => Self::RolledBack,
            ("restore-aborting", "-") => Self::RestoreAborting,
            ("cancelled", "-") => Self::Cancelled,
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

    pub(super) fn seal(&self) -> Option<&SealDigest> {
        if let Intent::Publish {
            seal: Some(seal), ..
        } = &self.intent
        {
            return Some(seal);
        }
        self.phases.iter().find_map(|phase| match phase {
            Phase::Sealed(seal) | Phase::PublicationBound(seal) | Phase::RestoreSealed(seal) => {
                Some(seal)
            }
            _ => None,
        })
    }

    pub(super) fn retained(&self) -> bool {
        !self.phase().terminal()
            || (matches!(self.intent, Intent::Publish { .. }) && self.phase() == &Phase::Done)
            || (matches!(self.intent, Intent::Capture { .. }) && self.seal().is_some())
    }

    pub(super) fn denied_devices(&self) -> Option<&BTreeSet<EntryPath>> {
        self.phases.iter().find_map(|phase| match phase {
            Phase::Materialized(paths, _) => Some(paths),
            _ => None,
        })
    }

    pub(super) fn root_replacement(&self) -> Option<&RootReplacement> {
        self.phases.iter().find_map(|phase| match phase {
            Phase::Materialized(_, root) => root.as_ref(),
            _ => None,
        })
    }

    pub(super) fn native_checkpoints(&self) -> Vec<Checkpoint> {
        self.phases
            .iter()
            .filter_map(|phase| match phase {
                Phase::Native(point) => Some(point.clone()),
                _ => None,
            })
            .collect()
    }

    fn transition(&self, next: &Phase) -> bool {
        use Phase::{
            Acquired, Acquiring, AcquisitionReported, Cancelled, CaptureCancelling,
            CaptureDiscarding, Done, Intent, Materialized, Moved, PublicationBound,
            RestoreAborting, RestoreSealed, Restored, RolledBack, Sealed, StorePublished,
            Validated,
        };
        match &self.intent {
            self::Intent::Capture { .. } => matches!(
                (self.phase(), next),
                (RolledBack, Intent)
                    | (Intent, Acquired | Acquiring(_))
                    | (Acquiring(_), AcquisitionReported(_))
                    | (AcquisitionReported(_), Acquired)
                    | (Acquired, Validated | Sealed(_))
                    | (Validated | Sealed(_), StorePublished)
                    | (StorePublished, Done)
                    | (
                        Intent | Acquiring(_) | AcquisitionReported(_) | Acquired | Validated,
                        RolledBack
                    )
                    | (
                        Intent
                            | Acquiring(_)
                            | AcquisitionReported(_)
                            | Acquired
                            | RolledBack
                            | Validated
                            | Sealed(_)
                            | StorePublished
                            | Done,
                        CaptureCancelling
                    )
                    | (CaptureCancelling, CaptureDiscarding)
                    | (CaptureDiscarding, Cancelled)
            ),
            self::Intent::Publish { .. } => {
                !self.phase().terminal()
                    && (matches!(next, Phase::Native(_) | Done | Cancelled | Phase::Forgotten)
                        || (matches!(next, PublicationBound(_)) && self.seal().is_none()))
            }
            self::Intent::Restore { .. } => matches!(
                (self.phase(), next),
                (Intent, Restored | RestoreSealed(_))
                    | (Restored | RestoreSealed(_), Materialized(..))
                    | (Materialized(..), Moved)
                    | (Moved, Done)
                    | (
                        Intent | Restored | RestoreSealed(_) | Materialized(..),
                        RestoreAborting
                    )
                    | (RestoreAborting, Cancelled)
            ),
        }
    }

    fn encode(&self, sequence: usize, phase: &Phase) -> String {
        self.encode_version(sequence, phase, "4")
    }

    fn encode_version(&self, sequence: usize, phase: &Phase, version: &str) -> String {
        let (name, detail) = phase.fields();
        let (name, detail) = if matches!(version, "3" | "4") && matches!(phase, Phase::Native(_)) {
            ("native", hex(format!("{name} {detail}").as_bytes()).into())
        } else {
            (name, detail)
        };
        let (kind, fields) = match &self.intent {
            Intent::Capture { start, source } => {
                let time = start.captured();
                (
                    "capture",
                    format!(
                        "{} {} {}",
                        time.seconds,
                        time.nanoseconds,
                        hex(source.as_os_str().as_encoded_bytes())
                    ),
                )
            }
            Intent::Publish { recovery, seal, .. } if version == "4" => {
                let seal = seal
                    .as_ref()
                    .map_or_else(|| "-".into(), ToString::to_string);
                ("publish", format!("{seal} {}", envelope(recovery, false)))
            }
            Intent::Publish { recovery, .. } if version == "3" => {
                ("publish", envelope(recovery, false))
            }
            Intent::Publish { recovery, .. } => (
                wire_kind(recovery.adapter(), false),
                recovery.text().to_owned(),
            ),
            Intent::Restore {
                backend,
                replace_empty,
                repository,
                ..
            } if matches!(version, "3" | "4") => (
                "restore",
                format!(
                    "{backend} {} {}",
                    u8::from(*replace_empty),
                    envelope(repository, true)
                ),
            ),
            Intent::Restore {
                backend,
                replace_empty,
                repository,
                ..
            } => (
                wire_kind(repository.adapter(), true),
                format!(
                    "{} {backend} {}",
                    repository.text(),
                    u8::from(*replace_empty)
                ),
            ),
        };
        let payload = format!(
            "{version} {} {sequence} {kind} {} {} {} {name} {detail} {fields}",
            self.id,
            self.capture,
            self.dataset,
            self.intent.identifier(),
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
        let decode_envelope = |tag: &str, version: &str, text: &str| {
            let text = String::from_utf8(unhex(text)?).ok()?;
            RecoveryPayload::parse(adapter_kind(tag), version.parse().ok()?, &text)
        };
        let restore = |binding, backend: &str, policy| {
            Some(Intent::Restore {
                destination: path(destination)?,
                repository: binding,
                backend: backend.parse().ok()?,
                replace_empty: match policy {
                    "0" => false,
                    "1" => true,
                    _ => return None,
                },
            })
        };
        let intent = match (*version, *kind, extra) {
            ("4" | "3" | "1", "capture", [seconds, nanos, source]) if *destination == "-" => {
                let time = Timestamp {
                    seconds: seconds.parse().ok()?,
                    nanoseconds: nanos.parse().ok()?,
                };
                if time.nanoseconds >= 1_000_000_000 {
                    return None;
                }
                Intent::Capture {
                    start: CaptureStart::recorded(capture, time),
                    source: path(source)?,
                }
            }
            ("4", "publish", [seal, tag, version, text]) => Intent::Publish {
                destination: destination.parse().ok()?,
                recovery: decode_envelope(tag, version, text)?,
                seal: if *seal == "-" {
                    None
                } else {
                    Some(seal.parse().ok()?)
                },
            },
            ("3", "publish", [tag, version, text]) => Intent::Publish {
                seal: None,
                destination: destination.parse().ok()?,
                recovery: decode_envelope(tag, version, text)?,
            },
            ("3" | "4", "restore", [backend, policy, tag, version, text]) => {
                restore(decode_envelope(tag, version, text)?, backend, policy)?
            }
            ("1", "publish", _) | ("2", "git-publish", _) => Intent::Publish {
                seal: None,
                destination: destination.parse().ok()?,
                recovery: RecoveryPayload::parse(adapter_kind(kind), 1, &extra.join(" "))?,
            },
            ("1", "restore", [binding, backend, policy])
            | ("2", "git-restore", [binding, backend, policy @ "0"]) => restore(
                RecoveryPayload::parse(adapter_kind(kind), 1, binding)?,
                backend,
                policy,
            )?,
            _ => return None,
        };
        let phase = decode_phase(&intent, version, name, details)?;
        Some((Self::new(id, capture, dataset, intent), sequence, phase))
    }
}

fn decode_phase(intent: &Intent, version: &str, name: &str, detail: &str) -> Option<Phase> {
    Some(match (intent, version, name, detail) {
        (Intent::Publish { .. }, "3" | "4", "native", data) => {
            let data = String::from_utf8(unhex(data)?).ok()?;
            let (name, detail) = data.split_once(' ')?;
            Phase::Native(Checkpoint::parse(name, detail)?)
        }
        (
            _,
            "1" | "2" | "3",
            "acquiring"
            | "acquisition-reported"
            | "sealed"
            | "publication-bound"
            | "restore-sealed"
            | "capture-cancelling"
            | "capture-discarding",
            _,
        ) => return None,
        (Intent::Publish { .. }, _, "intent" | "cancelled" | "forgotten" | "done", _) => {
            Phase::parse(name, detail)?
        }
        (Intent::Publish { .. }, "1" | "2", _, _) => {
            Phase::Native(Checkpoint::parse(name, detail)?)
        }
        _ => Phase::parse(name, detail)?,
    })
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
        if crate::armed("journal-torn")
            || (matches!(phase, Phase::Sealed(_)) && crate::armed("sealed-journal-torn"))
        {
            file.write_all(&line.as_bytes()[..line.len() / 2])?;
            std::process::abort();
        }
        file.write_all(line.as_bytes())?;
        checkpoint("journal-write");
        if matches!(phase, Phase::Sealed(_)) {
            checkpoint("sealed-journal-write");
        }
        durable::sync_data(&file)?;
        checkpoint("journal-sync");
        if matches!(phase, Phase::Sealed(_)) {
            checkpoint("sealed-journal-sync");
        }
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
            for op in log.operations.values().filter(|op| op.retained()) {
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
    purpose: &str,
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
    fn mixed_journal_advances_and_compacts_v1_and_v2_publications() {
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
        let restic = "00000000-0000-4000-8000-000000000007";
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
        let tokens = format!("dirt-{} dirt-{}", "a".repeat(32), "b".repeat(32));
        let snapshot = "c".repeat(64);
        for (sequence, phase, detail) in [(0, "intent", "-"), (1, "complete", snapshot.as_str())] {
            let text = format!(
                "1 {restic} {sequence} publish {CAPTURE} {DATASET} {REPO} {phase} {detail} {binding} {tokens}"
            );
            writeln!(fixture, "{} {text}", checksum(text.as_bytes())).unwrap();
        }
        let path = directory.join("journal");
        fs::write(&path, fixture)?;
        let journal = Journal::lock(directory)?;
        let pending = pending.parse().unwrap();
        let log = journal.read()?;
        assert_eq!(log.operations.len(), 3);
        let restic = restic.parse().unwrap();
        let mut restic_op = log.operations[&restic].clone();
        journal.advance(
            &mut restic_op,
            Phase::Native(Checkpoint::parse("verified", "-").unwrap()),
        )?;
        let mut operation = log.operations[&pending].clone();
        assert_eq!(
            operation.phase(),
            &Phase::Native(Checkpoint::parse("git-capture-ref", "-").unwrap())
        );
        journal.advance(
            &mut operation,
            Phase::Native(Checkpoint::parse("verified", "-").unwrap()),
        )?;
        let mixed = fs::read_to_string(&path)?;
        assert_eq!(mixed.lines().last().unwrap().split(' ').nth(1), Some("4"));
        assert_eq!(
            journal.read()?.operations[&pending].phase(),
            &Phase::Native(Checkpoint::parse("verified", "-").unwrap())
        );

        journal.compact()?;
        let compact = fs::read_to_string(&path)?;
        assert_eq!(compact.lines().count(), 7);
        assert!(
            compact
                .lines()
                .all(|line| line.split(' ').nth(1) == Some("4"))
        );
        let log = journal.read()?;
        assert_eq!(log.operations.len(), 2);
        assert_eq!(
            log.operations[&restic].native_checkpoints()[0].detail(),
            snapshot
        );
        let Intent::Publish { recovery, .. } = &log.operations[&restic].intent else {
            panic!("expected Restic publish")
        };
        assert_eq!(recovery.adapter(), "restic");
        assert_eq!(recovery.text(), format!("{binding} {tokens}"));
        assert_eq!(
            log.operations[&pending].phase(),
            &Phase::Native(Checkpoint::parse("verified", "-").unwrap())
        );
        assert_eq!(
            log.operations[&pending].native_checkpoints()[0].detail(),
            object
        );
        Ok(())
    }
}
