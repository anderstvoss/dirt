use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{OsStr, OsString},
    fmt::Write as _,
    fs,
    io::{self, Write as _},
    os::unix::ffi::OsStringExt as _,
    path::Path,
};

use dirt_core::identity::RepositoryId;

use crate::{
    Error, Local,
    journal::{self, Journal},
};

const NAME: &str = "repositories";
const HEADER: &str = "dirt-repository-registry 1\n";

macro_rules! registry_tokens {
    ($name:ident { $($variant:ident => $token:literal),+ $(,)? }) => {
        #[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
        pub enum $name { $($variant),+ }

        impl $name {
            fn token(self) -> &'static str {
                match self { $(Self::$variant => $token),+ }
            }

            fn parse(token: &str) -> Option<Self> {
                match token { $($token => Some(Self::$variant)),+, _ => None }
            }
        }
    };
}

registry_tokens!(BackendKind { Git => "git", Restic => "restic" });
registry_tokens!(EndpointKind { Local => "local", Mounted => "mounted", Network => "network" });
registry_tokens!(ExecutorKind { Direct => "direct", NativeNetwork => "native-network" });
registry_tokens!(Capability {
    Publish => "publish",
    Verify => "verify",
    Restore => "restore",
    ListRecords => "list-records",
    Inventory => "inventory",
    Recover => "recover",
    ReportOrphans => "report-orphans",
    CleanupOrphans => "cleanup-orphans",
    DirectTransfer => "direct-transfer",
});

/// A caller-declared repository. Credentials and executable configuration
/// belong to the separately supplied handle.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Registration {
    pub id: RepositoryId,
    pub backend: BackendKind,
    pub locator: OsString,
    pub endpoint: EndpointKind,
    pub executor: ExecutorKind,
    pub label: Option<String>,
    pub capabilities: BTreeSet<Capability>,
    pub fingerprint: String,
}

impl Registration {
    fn valid(&self) -> bool {
        let fingerprint = match self.backend {
            BackendKind::Git => self.fingerprint.strip_prefix("sha256:"),
            BackendKind::Restic => Some(self.fingerprint.as_str()),
        };
        fingerprint.is_some_and(digest)
            && self.label.as_deref().is_none_or(clean_text)
            && valid_locator(&self.locator, self.endpoint, self.executor)
    }
}

fn digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn clean_text(text: &str) -> bool {
    !text.is_empty() && text.chars().all(|ch| !ch.is_control() && ch != '\u{feff}')
}

fn valid_locator(locator: &OsStr, endpoint: EndpointKind, executor: ExecutorKind) -> bool {
    match (endpoint, executor) {
        (EndpointKind::Local | EndpointKind::Mounted, ExecutorKind::Direct) => {
            Path::new(locator).is_absolute() && !locator.as_encoded_bytes().contains(&0)
        }
        (EndpointKind::Network, ExecutorKind::NativeNetwork) => {
            let Some(locator) = locator.to_str().filter(|text| clean_text(text)) else {
                return false;
            };
            let url = locator
                .strip_prefix("rest:")
                .or_else(|| locator.strip_prefix("s3:"))
                .unwrap_or(locator);
            let Some((scheme, address)) = url.split_once("://") else {
                return false;
            };
            let Some((host, path)) = address.split_once('/') else {
                return false;
            };
            matches!(scheme, "https" | "http" | "ssh" | "sftp")
                && !host.is_empty()
                && !path.is_empty()
                && host
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b".-:[]".contains(&byte))
                && !path.contains(['@', '?', '#', '%', '\\'])
                && !path.chars().any(char::is_whitespace)
        }
        _ => false,
    }
}

type Entries = BTreeMap<RepositoryId, Registration>;

fn encode(entries: &Entries) -> String {
    let mut body = HEADER.to_owned();
    for entry in entries.values() {
        let label = entry.label.as_deref().unwrap_or("");
        let capabilities = entry
            .capabilities
            .iter()
            .map(|cap| cap.token())
            .collect::<Vec<_>>();
        let capabilities = if capabilities.is_empty() {
            "-".into()
        } else {
            capabilities.join(",")
        };
        let _ = writeln!(
            body,
            "{} {} {} {} {} {} {} {}",
            entry.id,
            entry.backend.token(),
            entry.endpoint.token(),
            entry.executor.token(),
            entry.fingerprint,
            capabilities,
            journal::hex(entry.locator.as_encoded_bytes()),
            if label.is_empty() {
                "-".into()
            } else {
                journal::hex(label.as_bytes())
            },
        );
    }
    let checksum = journal::checksum(body.as_bytes());
    let _ = writeln!(body, "{checksum}");
    body
}

fn decode(raw: &str) -> Option<Entries> {
    let mut rows = raw.strip_prefix(HEADER)?.strip_suffix('\n')?.split('\n');
    rows.next_back()?;
    let mut entries = Entries::new();
    for row in rows {
        let fields: Vec<_> = row.split(' ').collect();
        let [
            id,
            backend,
            endpoint,
            executor,
            fingerprint,
            capabilities,
            locator,
            label,
        ] = fields.as_slice()
        else {
            return None;
        };
        let text = |hex: &str| String::from_utf8(journal::unhex(hex)?).ok();
        let entry = Registration {
            id: id.parse().ok()?,
            backend: BackendKind::parse(backend)?,
            locator: OsString::from_vec(journal::unhex(locator)?),
            endpoint: EndpointKind::parse(endpoint)?,
            executor: ExecutorKind::parse(executor)?,
            label: if *label == "-" {
                None
            } else {
                Some(text(label)?)
            },
            capabilities: if *capabilities == "-" {
                BTreeSet::new()
            } else {
                capabilities
                    .split(',')
                    .map(Capability::parse)
                    .collect::<Option<_>>()?
            },
            fingerprint: (*fingerprint).to_owned(),
        };
        if !entry.valid() || entries.insert(entry.id, entry).is_some() {
            return None;
        }
    }
    (encode(&entries) == raw).then_some(entries)
}

impl Journal<'_> {
    pub(super) fn registry(&self) -> Result<Option<Entries>, Error> {
        match fs::read(self.root.join(NAME)) {
            Ok(bytes) => Ok(Some(
                std::str::from_utf8(&bytes)
                    .ok()
                    .and_then(decode)
                    .ok_or(Error::CorruptRegistry)?,
            )),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    fn replace_registry(&self, entries: &Entries) -> Result<(), Error> {
        self.repair_registry()?;
        let content = encode(entries);
        journal::replace(self.root, NAME, "registry", |file| {
            file.write_all(content.as_bytes())
        })
    }

    pub(super) fn repair_registry(&self) -> Result<(), Error> {
        journal::discard_replacement(self.root, NAME)?;
        Ok(())
    }
}

impl Local<'_> {
    /// Lists registrations in logical repository ID order.
    ///
    /// # Errors
    /// Returns an I/O or registry corruption error.
    pub fn repositories(&self) -> Result<Vec<Registration>, Error> {
        Ok(Journal::lock(&self.root)?
            .registry()?
            .unwrap_or_default()
            .into_values()
            .collect())
    }

    /// Persists a new logical repository declaration.
    ///
    /// # Errors
    /// Returns an error for an invalid declaration, duplicate ID, or state failure.
    pub fn register_repository(&self, entry: Registration) -> Result<(), Error> {
        if !entry.valid() {
            return Err(Error::InvalidRegistration(entry.id));
        }
        let journal = Journal::lock(&self.root)?;
        let mut entries = journal.registry()?.unwrap_or_default();
        let id = entry.id;
        if entries.contains_key(&id) {
            return Err(Error::RepositoryAlreadyRegistered(id));
        }
        let log = journal.read()?;
        if log.torn_bytes != 0 {
            return Err(Error::TornJournal);
        }
        if log
            .operations
            .values()
            .filter(|op| !op.phase().terminal())
            .any(|op| {
                op.intent
                    .binding_for(id)
                    .is_some_and(|binding| binding != entry.fingerprint)
            })
        {
            return Err(Error::DestinationBinding(id));
        }
        entries.insert(id, entry);
        journal.replace_registry(&entries)
    }

    /// Updates a display label while preserving identity and the binding.
    ///
    /// # Errors
    /// Returns an error if the label or state is invalid, or the ID is unknown.
    pub fn relabel_repository(&self, id: RepositoryId, label: Option<String>) -> Result<(), Error> {
        let journal = Journal::lock(&self.root)?;
        let mut entries = journal.registry()?.unwrap_or_default();
        let entry = entries
            .get_mut(&id)
            .ok_or(Error::RepositoryNotRegistered(id))?;
        entry.label = label;
        if !entry.valid() {
            return Err(Error::InvalidRegistration(id));
        }
        journal.replace_registry(&entries)
    }

    /// Removes the registration. A journal operation using this repository must
    /// reach a terminal phase before it can be unregistered.
    ///
    /// # Errors
    /// Returns an error for a pending operation, unknown ID or invalid state.
    pub fn unregister_repository(&self, id: RepositoryId) -> Result<(), Error> {
        let journal = Journal::lock(&self.root)?;
        let mut entries = journal.registry()?.unwrap_or_default();
        if !entries.contains_key(&id) {
            return Err(Error::RepositoryNotRegistered(id));
        }
        let log = journal.read()?;
        if log.torn_bytes != 0 {
            return Err(Error::TornJournal);
        }
        if let Some(pending) = log
            .operations
            .values()
            .find(|op| !op.phase().terminal() && op.intent.names_repository(id))
        {
            return Err(Error::PendingOperation(pending.id));
        }
        entries.remove(&id);
        journal.replace_registry(&entries)
    }

    pub(super) fn check_registration(
        &self,
        journal: &Journal<'_>,
        id: RepositoryId,
        capability: Option<Capability>,
    ) -> Result<(), Error> {
        let Some(entries) = journal.registry()? else {
            return Ok(());
        };
        let entry = entries.get(&id).ok_or(Error::RepositoryNotRegistered(id))?;
        if let Some(capability) = capability
            && !entry.capabilities.contains(&capability)
        {
            return Err(Error::RepositoryCapability(id, capability));
        }
        self.repository_backend(id)?.validate_registration(entry)
    }
}
