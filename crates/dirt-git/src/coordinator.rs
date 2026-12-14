use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs, io,
    os::unix::fs::MetadataExt as _,
    path::Path,
};

use dirt_backend::verify_tree::Report;
use dirt_backend::{
    BackendError, CancellationState, Capability, CaptureKey, Checkpoint, ErrorKind, NativeLocator,
    PairPresence, Pending, Publication, PublicationJournal, PublicationRecovery, PublicationStatus,
    RecoveryMode, RecoveryPayload, RepositoryBackend, Result, Scope, SealedCapture,
    VerifiedCapture,
};
use dirt_core::{
    graph::CaptureRecord,
    hash::HashAlgorithm,
    identity::{CaptureId, DatasetId, RepositoryId},
    manifest::EntryPath,
};
use dirt_platform::durable;

use crate::{Error, Locators, Oid, PublicationEvent, Remote, Repository};

/// An opened bare Git repository with optional explicitly supplied legacy
/// transfer targets. The coordinator controls which operations may use them.
pub struct GitDestination<'a> {
    pub repository: &'a Repository,
    pub remotes: BTreeMap<RepositoryId, Remote>,
}

impl From<Error> for BackendError {
    fn from(error: Error) -> Self {
        let kind = match &error {
            Error::Io(error) => match error.kind() {
                io::ErrorKind::NotFound => ErrorKind::NotFound,
                io::ErrorKind::PermissionDenied => ErrorKind::Unauthorized,
                io::ErrorKind::WouldBlock => ErrorKind::Busy,
                _ => ErrorKind::NativeFailure,
            },
            Error::Missing => ErrorKind::NotFound,
            Error::StaleLock(_) => ErrorKind::Busy,
            Error::DestinationOccupied => ErrorKind::Unauthorized,
            Error::UnsupportedVersion(_)
            | Error::UnsupportedRepository
            | Error::UnsupportedTimestamp(_) => ErrorKind::Unsupported,
            Error::Conflict
            | Error::Protocol(_)
            | Error::Corruption(_)
            | Error::Layout(_)
            | Error::RestoreDifference(_)
            | Error::Process("cat-file", _) => ErrorKind::Integrity,
            _ => ErrorKind::NativeFailure,
        };
        Self::new(kind, error.to_string())
            .with_fidelity_report(error.fidelity_report())
            .with_source(error)
    }
}

fn integrity() -> BackendError {
    BackendError::new(
        ErrorKind::Integrity,
        "invalid Git recovery payload, checkpoint or index",
    )
}

fn binding_changed() -> BackendError {
    BackendError::new(ErrorKind::Unauthorized, "Git repository binding changed")
}

fn forbidden() -> BackendError {
    BackendError::new(
        ErrorKind::Unauthorized,
        "Git orphan is not owned by this operation",
    )
}

fn locator(id: &Oid) -> Result<NativeLocator> {
    NativeLocator::parse(id.as_str()).ok_or_else(integrity)
}

fn checksum(bytes: &[u8]) -> String {
    let mut hash = HashAlgorithm::Sha256.hasher(1);
    hash.update(bytes);
    hash.finalize().to_string()
}

fn valid_binding(binding: &str) -> bool {
    binding.strip_prefix("sha256:").is_some_and(|hash| {
        hash.len() == 64
            && hash
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

fn parse_restore_binding(payload: &RecoveryPayload) -> Result<&str> {
    if payload.adapter() != "git" || payload.version() != 1 || !valid_binding(payload.text()) {
        return Err(integrity());
    }
    Ok(payload.text())
}

fn decode(payload: &RecoveryPayload) -> Result<(String, BTreeMap<RepositoryId, String>)> {
    if payload.adapter() != "git" || payload.version() != 1 {
        return Err(integrity());
    }
    let fields: Vec<_> = payload.text().split(' ').collect();
    let Some((binding, tail)) = fields.split_first() else {
        return Err(integrity());
    };
    if !valid_binding(binding) {
        return Err(integrity());
    }
    let mut pairs = tail.chunks_exact(2);
    if !pairs.remainder().is_empty() {
        return Err(integrity());
    }
    let mut remotes = BTreeMap::new();
    for pair in &mut pairs {
        let [id, binding] = pair else {
            return Err(integrity());
        };
        let id: RepositoryId = id.parse().map_err(|_| integrity())?;
        let (kind, digest) = binding.split_once(':').ok_or_else(integrity)?;
        if !matches!(kind, "direct" | "network")
            || !valid_binding(digest)
            || remotes
                .last_key_value()
                .is_some_and(|(previous, _)| *previous >= id)
        {
            return Err(integrity());
        }
        remotes.insert(id, (*binding).to_owned());
    }
    Ok(((*binding).to_owned(), remotes))
}

fn object(points: &[Checkpoint], name: &str) -> Option<Oid> {
    points
        .iter()
        .find(|point| point.name() == name)
        .and_then(|point| Oid::parse(point.detail()))
}

fn last(points: &[Checkpoint]) -> &str {
    points.last().map_or("intent", Checkpoint::name)
}

fn pushed(points: &[Checkpoint], remote: RepositoryId) -> bool {
    points.iter().any(|point| {
        matches!(point.name(), "git-direct-written" | "git-pushed")
            && point.detail().parse::<RepositoryId>() == Ok(remote)
    })
}

fn validate(points: &[Checkpoint], remotes: &BTreeMap<RepositoryId, String>) -> Result<()> {
    for (sequence, point) in points.iter().enumerate() {
        let before = &points[..sequence];
        let valid = match (last(before), point.name()) {
            ("intent", "git-complete") | ("verified", "git-record") => {
                Oid::parse(point.detail()).is_some()
            }
            ("git-complete", "git-capture-ref") | ("git-capture-ref", "verified") => {
                point.detail() == "-"
            }
            (
                "git-record" | "git-direct-written" | "git-pushed",
                "git-direct-written" | "git-pushed",
            ) => {
                let id = point
                    .detail()
                    .parse::<RepositoryId>()
                    .map_err(|_| integrity())?;
                let prefix = if point.name() == "git-direct-written" {
                    "direct:"
                } else {
                    "network:"
                };
                remotes.keys().find(|remote| !pushed(before, **remote)) == Some(&id)
                    && remotes
                        .get(&id)
                        .is_some_and(|binding| binding.starts_with(prefix))
            }
            ("git-record" | "git-direct-written" | "git-pushed", "indexed") => {
                point.detail() == "-" && remotes.keys().all(|id| pushed(before, *id))
            }
            ("intent" | "git-complete" | "git-capture-ref" | "verified", "git-delete") => {
                Oid::parse(point.detail()).is_some_and(|id| {
                    object(before, "git-complete").is_none_or(|complete| complete == id)
                })
            }
            _ => false,
        };
        if !valid {
            return Err(integrity());
        }
    }
    Ok(())
}

fn progress(journal: &mut dyn PublicationJournal, event: PublicationEvent<'_>) -> Result<()> {
    match event {
        PublicationEvent::Boundary(point) => journal.boundary(point),
        PublicationEvent::Complete(id) if last(journal.checkpoints()) == "intent" => {
            journal.boundary("git-native-complete");
            journal.record("git-complete", id.as_str())?;
        }
        PublicationEvent::CaptureRef if last(journal.checkpoints()) == "git-complete" => {
            journal.record("git-capture-ref", "-")?;
        }
        PublicationEvent::Verified if last(journal.checkpoints()) == "git-capture-ref" => {
            journal.record("verified", "-")?;
        }
        PublicationEvent::RecordRef(id) if last(journal.checkpoints()) == "verified" => {
            journal.record("git-record", id.as_str())?;
        }
        PublicationEvent::RecordRef(id)
            if object(journal.checkpoints(), "git-record").as_ref() != Some(id) =>
        {
            return Err(integrity());
        }
        _ => {}
    }
    Ok(())
}

fn read_index(path: &Path) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

impl GitDestination<'_> {
    /// Returns the repository fingerprint used by the installation registry.
    #[must_use]
    pub fn repository_binding(&self) -> String {
        let (device, inode) = self.repository.identity();
        checksum(format!("git {device} {inode}").as_bytes())
    }

    fn check_publication(&self, payload: &RecoveryPayload, history: &[Checkpoint]) -> Result<()> {
        let (_, remotes) = decode(payload)?;
        validate(history, &remotes)?;
        if *payload != self.prepare_publish()? {
            return Err(binding_changed());
        }
        Ok(())
    }

    fn check_restore(&self, payload: &RecoveryPayload) -> Result<()> {
        if parse_restore_binding(payload)? != self.fingerprint()? {
            return Err(binding_changed());
        }
        Ok(())
    }
}

impl RepositoryBackend for GitDestination<'_> {
    fn kind(&self) -> &'static str {
        "git"
    }
    fn locator(&self) -> &OsStr {
        self.repository.path().as_os_str()
    }

    fn fingerprint(&self) -> Result<String> {
        let metadata = fs::symlink_metadata(self.repository.path())?;
        if !metadata.is_dir() || (metadata.dev(), metadata.ino()) != self.repository.identity() {
            return Err(binding_changed());
        }
        Ok(self.repository_binding())
    }

    fn capabilities(&self) -> BTreeSet<Capability> {
        use Capability::{
            CleanupOrphans, DirectTransfer, Inventory, ListRecords, Publish, Recover,
            ReportOrphans, Restore, Verify,
        };
        BTreeSet::from([
            Publish,
            Verify,
            Restore,
            ListRecords,
            Inventory,
            Recover,
            ReportOrphans,
            CleanupOrphans,
            DirectTransfer,
        ])
    }

    fn prepare_publish(&self) -> Result<RecoveryPayload> {
        use std::fmt::Write as _;
        let mut fields = self.fingerprint()?;
        for (id, remote) in &self.remotes {
            let kind = if remote.is_direct()? {
                "direct"
            } else {
                "network"
            };
            let fingerprint = checksum(
                remote
                    .binding_with_git(self.repository.git_program())?
                    .as_encoded_bytes(),
            );
            let _ = write!(fields, " {id} {kind}:{fingerprint}");
        }
        RecoveryPayload::parse(self.kind(), 1, &fields).ok_or_else(integrity)
    }

    fn publication_bindings(
        &self,
        payload: &RecoveryPayload,
    ) -> Result<(String, BTreeMap<RepositoryId, String>)> {
        decode(payload)
    }

    fn publish(
        &self,
        scope: Scope<'_>,
        payload: &RecoveryPayload,
        capture: &SealedCapture,
        journal: &mut dyn PublicationJournal,
    ) -> Result<Publication> {
        capture.verify()?;
        self.check_publication(payload, journal.checkpoints())?;
        let dataset = capture.record.dataset();
        let id = capture.record.id();
        let known = object(journal.checkpoints(), "git-complete");
        let pair = self.repository.publish_transaction(
            &capture.spool,
            (
                &capture.record,
                &capture.filesystem,
                capture.capture.as_ref(),
            ),
            scope.work,
            known.as_ref(),
            |event| progress(journal, event).map_err(io::Error::other),
        )?;
        for (&remote_id, remote) in &self.remotes {
            journal.boundary("git-before-remote");
            let confirmed =
                self.repository
                    .push_transaction(dataset, id, remote, scope.work, |point| {
                        journal.boundary(point);
                        Ok(())
                    })?;
            if confirmed != pair {
                return Err(integrity());
            }
            journal.boundary("git-after-remote");
            if !pushed(journal.checkpoints(), remote_id) {
                let label = if remote.is_direct()? {
                    "git-direct-written"
                } else {
                    "git-pushed"
                };
                journal.record(label, &remote_id.to_string())?;
                journal.boundary(&format!("{label}-{remote_id}"));
            }
        }
        let index = scope.state.join("git-published");
        let filename = id.to_string();
        let expected = format!(
            "{dataset} {} {} {}\n",
            checksum(payload.text().as_bytes()),
            pair.complete.as_str(),
            pair.record.as_str()
        );
        if last(journal.checkpoints()) == "indexed" {
            if read_index(&index.join(filename))?.as_deref() != Some(&expected) {
                return Err(integrity());
            }
        } else {
            match durable::private_dir(&index) {
                Ok(()) => {}
                Err(error)
                    if error.kind() == io::ErrorKind::AlreadyExists
                        && fs::symlink_metadata(&index)?.is_dir() => {}
                Err(error) => return Err(error.into()),
            }
            durable::sync_dir(scope.state)?;
            journal.replace_state(&index, &filename, "git-index", expected.as_bytes())?;
            journal.record("indexed", "-")?;
        }
        Ok(Publication {
            complete: locator(&pair.complete)?,
            record: locator(&pair.record)?,
        })
    }

    fn recover(
        &self,
        scope: Scope<'_>,
        pending: Pending<'_>,
        capture: &mut dyn FnMut() -> Result<SealedCapture>,
        mode: RecoveryMode,
        journal: &mut dyn PublicationJournal,
    ) -> Result<PublicationRecovery> {
        self.check_publication(pending.payload, pending.checkpoints)?;
        if let Some(oid) = object(pending.checkpoints, "git-delete") {
            self.cleanup(scope, pending, &locator(&oid)?, journal)?;
            return Ok(PublicationRecovery::OrphanRemoved(locator(&oid)?));
        }
        if mode == RecoveryMode::ReportOrphans
            && object(pending.checkpoints, "git-record").is_none()
        {
            let refs = self
                .repository
                .capture_refs(pending.key.dataset, pending.key.capture)?;
            if refs.record.is_none() {
                return match refs.complete {
                    Some(oid) => Ok(PublicationRecovery::Orphan(locator(&oid)?)),
                    None => Ok(PublicationRecovery::Pending),
                };
            }
        }
        self.publish(scope, pending.payload, &capture()?, journal)?;
        Ok(PublicationRecovery::Completed)
    }

    fn cancellation_state(
        &self,
        _scope: Scope<'_>,
        key: CaptureKey,
        pending: Option<Pending<'_>>,
    ) -> Result<CancellationState> {
        let mut presence = PairPresence {
            complete: false,
            record: false,
        };
        for ((native, role), _) in self.repository.inventory()? {
            if native.1 == key.capture {
                match role {
                    crate::refs::Role::Complete => presence.complete = true,
                    crate::refs::Role::Record => presence.record = true,
                }
            }
        }
        let mut orphan = None;
        if !presence.record
            && let Some(pending) = pending
        {
            self.check_publication(pending.payload, pending.checkpoints)?;
            let refs = self.repository.capture_refs(key.dataset, key.capture)?;
            let owned = object(pending.checkpoints, "git-complete");
            if let Some(oid) = refs.complete {
                if owned.as_ref() != Some(&oid) {
                    return Err(forbidden());
                }
                orphan = Some(locator(&oid)?);
            } else if let Some(oid) = object(pending.checkpoints, "git-delete") {
                orphan = Some(locator(&oid)?);
            }
        }
        Ok(CancellationState { presence, orphan })
    }

    fn cleanup(
        &self,
        _scope: Scope<'_>,
        pending: Pending<'_>,
        native: &NativeLocator,
        journal: &mut dyn PublicationJournal,
    ) -> Result<()> {
        self.check_publication(pending.payload, pending.checkpoints)?;
        let oid = Oid::parse(native.as_str()).ok_or_else(forbidden)?;
        if object(pending.checkpoints, "git-complete").is_some_and(|owned| owned != oid) {
            return Err(forbidden());
        }
        let key = pending.key;
        let state = self.repository.capture_refs(key.dataset, key.capture)?;
        if state.record.is_some() {
            return Err(forbidden());
        }
        if let Some(previous) = object(pending.checkpoints, "git-delete") {
            if previous != oid {
                return Err(forbidden());
            }
        } else {
            if state.complete.as_ref() != Some(&oid) {
                return Err(forbidden());
            }
            journal.record("git-delete", oid.as_str())?;
        }
        if state.complete.is_some() {
            self.repository
                .delete_unpublished(key.dataset, key.capture, &oid)?;
        }
        journal.boundary("git-native-delete");
        Ok(())
    }

    fn status(
        &self,
        scope: Scope<'_>,
        capture: CaptureId,
        pending: Option<Pending<'_>>,
    ) -> Result<PublicationStatus> {
        let (dataset, expected) = if let Some(pending) = pending {
            self.check_publication(pending.payload, pending.checkpoints)?;
            (pending.key.dataset, None)
        } else {
            let path = scope.state.join("git-published").join(capture.to_string());
            let Some(text) = read_index(&path)? else {
                return Ok(PublicationStatus::Failed);
            };
            let fields: Vec<_> = text.trim_end_matches('\n').split(' ').collect();
            let [dataset, binding, complete, record] = fields.as_slice() else {
                return Err(integrity());
            };
            if *binding != checksum(self.prepare_publish()?.text().as_bytes()) {
                return Err(binding_changed());
            }
            let dataset = dataset.parse().map_err(|_| integrity())?;
            (
                dataset,
                Some(Locators {
                    complete: Oid::parse(complete).ok_or_else(integrity)?,
                    record: Oid::parse(record).ok_or_else(integrity)?,
                }),
            )
        };
        let refs = self.repository.capture_refs(dataset, capture)?;
        Ok(
            if expected.is_some_and(|pair| {
                refs.complete.as_ref() == Some(&pair.complete)
                    && refs.record.as_ref() == Some(&pair.record)
            }) {
                PublicationStatus::Available
            } else if refs.complete.is_some() || refs.record.is_some() {
                PublicationStatus::Partial
            } else {
                PublicationStatus::Failed
            },
        )
    }

    fn records(&self, dataset: Option<DatasetId>) -> Result<Vec<CaptureRecord>> {
        Ok(self.repository.list_records(dataset)?)
    }

    fn presence(&self, key: CaptureKey) -> Result<PairPresence> {
        let refs = self.repository.capture_refs(key.dataset, key.capture)?;
        Ok(PairPresence {
            complete: refs.complete.is_some(),
            record: refs.record.is_some(),
        })
    }

    fn prepare_restore(&self, key: CaptureKey) -> Result<RecoveryPayload> {
        let presence = self.presence(key)?;
        if presence.complete && presence.record {
            self.repository
                .check_restore_compatibility(crate::refs::Key(key.dataset, key.capture))?;
        }
        self.prepare_verification()
    }

    fn retrieve(
        &self,
        _scope: Scope<'_>,
        binding: &RecoveryPayload,
        key: CaptureKey,
        native: &Path,
    ) -> Result<VerifiedCapture> {
        self.check_restore(binding)?;
        Ok(self
            .repository
            .retrieve_restore(key.dataset, key.capture, native)?)
    }

    fn verify_installed(
        &self,
        scope: Scope<'_>,
        binding: &RecoveryPayload,
        key: CaptureKey,
        destination: &Path,
        denied: &BTreeSet<EntryPath>,
    ) -> Result<Report> {
        self.check_restore(binding)?;
        Ok(self.repository.verify_restore_with_denied_devices(
            key.dataset,
            key.capture,
            destination,
            &scope.work.join("native"),
            denied,
        )?)
    }

    fn restore_fingerprint(&self, payload: &RecoveryPayload) -> Result<String> {
        Ok(parse_restore_binding(payload)?.to_owned())
    }
}
