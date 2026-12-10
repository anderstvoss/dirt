use dirt_core::{manifest::Ownership, observations::ObservationTable};

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LookupFailure {
    UnsupportedPlatform,
    Command(std::io::ErrorKind),
    Exit(Option<i32>),
    InvalidOutput,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Lookup {
    Found(Vec<u8>),
    NotFound,
    Failed(LookupFailure),
}

pub trait NameResolver {
    fn user(&mut self, uid: u32) -> Lookup;
    fn group(&mut self, gid: u32) -> Lookup;
    fn supported(&self) -> bool {
        true
    }
}

pub type NameTable = ObservationTable<u32, Vec<u8>>;

/// Builds the two unhashed account tables for the numeric owners in a capture.
#[must_use]
pub fn owner_names(
    resolver: &mut dyn NameResolver,
    owners: impl IntoIterator<Item = Ownership>,
) -> (NameTable, NameTable) {
    use std::collections::BTreeSet;
    if !resolver.supported() {
        return (ObservationTable::Unsupported, ObservationTable::Unsupported);
    }
    let (users, groups): (BTreeSet<_>, BTreeSet<_>) = owners
        .into_iter()
        .map(|owner| (owner.uid, owner.gid))
        .unzip();
    let users = users
        .into_iter()
        .filter_map(|id| match resolver.user(id) {
            Lookup::Found(name) => Some((id, name)),
            _ => None,
        })
        .collect();
    let groups = groups
        .into_iter()
        .filter_map(|id| match resolver.group(id) {
            Lookup::Found(name) => Some((id, name)),
            _ => None,
        })
        .collect();
    (
        ObservationTable::Supported(users),
        ObservationTable::Supported(groups),
    )
}

#[cfg(target_os = "linux")]
mod linux {
    use super::{Lookup, LookupFailure, NameResolver};
    use std::{
        collections::BTreeMap,
        ffi::OsStr,
        fs, io,
        path::Path,
        process::{Command, Stdio},
    };

    #[derive(Clone, Copy)]
    enum Database {
        Passwd,
        Group,
    }

    impl Database {
        fn arg(self) -> &'static str {
            match self {
                Self::Passwd => "passwd",
                Self::Group => "group",
            }
        }
        fn parse(self, line: &[u8]) -> Option<(u32, Vec<u8>)> {
            let mut columns = line.split(|b| *b == b':');
            let name = columns.next()?;
            columns.next()?;
            let id = decimal(columns.next()?)?;
            let tail: Vec<_> = columns.collect();
            let valid_tail = match self {
                Self::Passwd => tail.len() == 4 && decimal(tail[0]).is_some(),
                Self::Group => tail.len() == 1,
            };
            (!name.is_empty() && !name.contains(&0) && !line.contains(&0) && valid_tail)
                .then(|| (id, name.to_vec()))
        }
    }

    fn decimal(bytes: &[u8]) -> Option<u32> {
        if bytes.is_empty() || !bytes.iter().all(u8::is_ascii_digit) {
            return None;
        }
        std::str::from_utf8(bytes).ok()?.parse().ok()
    }

    #[derive(Clone, Debug, Default, Eq, PartialEq)]
    pub struct ParseCounts {
        pub malformed: usize,
        pub read_error: Option<io::ErrorKind>,
    }

    struct Accounts {
        database: Database,
        ids: BTreeMap<u32, Lookup>,
        counts: ParseCounts,
    }

    impl Accounts {
        fn read(database: Database, path: &Path) -> Self {
            let mut accounts = Self {
                database,
                ids: BTreeMap::new(),
                counts: ParseCounts::default(),
            };
            let bytes = match fs::read(path) {
                Ok(bytes) => bytes,
                Err(error) => {
                    accounts.counts.read_error = Some(error.kind());
                    return accounts;
                }
            };
            for line in bytes.split(|b| *b == b'\n') {
                if line.trim_ascii().is_empty() || line.trim_ascii_start().starts_with(b"#") {
                    continue;
                }
                if let Some((id, name)) = database.parse(line) {
                    accounts.ids.entry(id).or_insert(Lookup::Found(name));
                } else {
                    accounts.counts.malformed += 1;
                }
            }
            accounts
        }

        fn lookup(&mut self, id: u32, program: &OsStr) -> Lookup {
            self.ids
                .entry(id)
                .or_insert_with(|| fallback(self.database, id, program))
                .clone()
        }
    }

    fn fallback(database: Database, id: u32, program: &OsStr) -> Lookup {
        let output = Command::new(program)
            .arg(database.arg())
            .arg(id.to_string())
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output();
        match output {
            Ok(output) if output.status.success() => {
                match database.parse(output.stdout.trim_ascii_end()) {
                    Some((actual, name))
                        if actual == id && !output.stdout.trim_ascii_end().contains(&b'\n') =>
                    {
                        Lookup::Found(name)
                    }
                    _ => Lookup::Failed(LookupFailure::InvalidOutput),
                }
            }
            Ok(output) if output.status.code() == Some(2) => Lookup::NotFound,
            Ok(output) => Lookup::Failed(LookupFailure::Exit(output.status.code())),
            Err(error) => Lookup::Failed(LookupFailure::Command(error.kind())),
        }
    }

    pub struct LinuxNameResolver {
        users: Accounts,
        groups: Accounts,
        getent: std::ffi::OsString,
    }

    impl Default for LinuxNameResolver {
        fn default() -> Self {
            Self::new(Path::new("/etc/passwd"), Path::new("/etc/group"), "getent")
        }
    }

    impl LinuxNameResolver {
        /// Loads the local databases and specifies a trusted getent executable.
        #[must_use]
        pub fn new(passwd: &Path, group: &Path, getent: impl Into<std::ffi::OsString>) -> Self {
            Self {
                users: Accounts::read(Database::Passwd, passwd),
                groups: Accounts::read(Database::Group, group),
                getent: getent.into(),
            }
        }

        #[must_use]
        pub fn counts(&self) -> (&ParseCounts, &ParseCounts) {
            (&self.users.counts, &self.groups.counts)
        }
    }

    impl NameResolver for LinuxNameResolver {
        fn user(&mut self, uid: u32) -> Lookup {
            self.users.lookup(uid, &self.getent)
        }
        fn group(&mut self, gid: u32) -> Lookup {
            self.groups.lookup(gid, &self.getent)
        }
    }
}

#[cfg(target_os = "linux")]
pub use linux::{LinuxNameResolver, ParseCounts};

/// The native account resolver for the current platform.
#[cfg(target_os = "linux")]
pub type OsNameResolver = LinuxNameResolver;

#[cfg(not(target_os = "linux"))]
#[derive(Default)]
pub struct OsNameResolver;

#[cfg(not(target_os = "linux"))]
impl NameResolver for OsNameResolver {
    fn user(&mut self, _: u32) -> Lookup {
        Lookup::Failed(LookupFailure::UnsupportedPlatform)
    }
    fn group(&mut self, _: u32) -> Lookup {
        Lookup::Failed(LookupFailure::UnsupportedPlatform)
    }
    fn supported(&self) -> bool {
        false
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::{fs, os::unix::fs::PermissionsExt as _};

    use super::*;
    use crate::tests::Lab;

    #[test]
    fn file_names_fallback_and_negative_results_are_cached() {
        let lab = Lab::new();
        let passwd = lab.0.join("passwd");
        let group = lab.0.join("group");
        let getent = lab.0.join("getent");
        fs::write(&passwd, b"  # comment\n\nlocal-\xff:x:30:40:Fixture:/:/bin/false\nmalformed\ninvalid:x:50:no:Fixture:/:/bin/false\n").unwrap();
        fs::write(&group, b"\nlocal-group:x:40:\ninvalid:x:no:\n").unwrap();
        fs::write(
            &getent,
            br#"#!/bin/sh
printf '%s %s\n' "$1" "$2" >> "$0.calls"
case "$1:$2" in
    passwd:31) echo 'remote-user:x:31:41:Fixture:/:/bin/false';;
    group:41) echo 'remote-group:x:41:';;
    passwd:32|group:42) exit 2;;
    passwd:33) exit 12;;
    *) echo 'bad response';;
esac
"#,
        )
        .unwrap();
        fs::set_permissions(&getent, fs::Permissions::from_mode(0o700)).unwrap();
        let mut resolver = LinuxNameResolver::new(&passwd, &group, &getent);
        fs::remove_file(&passwd).unwrap();
        assert_eq!(resolver.counts().0.malformed, 2);
        assert_eq!(resolver.counts().1.malformed, 1);
        for _ in 0..2 {
            assert_eq!(resolver.user(30), Lookup::Found(b"local-\xff".to_vec()));
            assert_eq!(resolver.group(40), Lookup::Found(b"local-group".to_vec()));
            assert_eq!(resolver.user(31), Lookup::Found(b"remote-user".to_vec()));
            assert_eq!(resolver.group(41), Lookup::Found(b"remote-group".to_vec()));
            assert_eq!(resolver.user(32), Lookup::NotFound);
            assert_eq!(resolver.group(42), Lookup::NotFound);
            assert_eq!(
                resolver.user(33),
                Lookup::Failed(LookupFailure::Exit(Some(12)))
            );
            assert_eq!(
                resolver.user(34),
                Lookup::Failed(LookupFailure::InvalidOutput)
            );
        }
        assert_eq!(
            fs::read_to_string(lab.0.join("getent.calls")).unwrap(),
            "passwd 31\ngroup 41\npasswd 32\ngroup 42\npasswd 33\npasswd 34\n"
        );
        let owner = Ownership { uid: 30, gid: 40 };
        let (users, groups) = owner_names(
            &mut resolver,
            [owner, owner, Ownership { uid: 32, gid: 42 }],
        );
        assert_eq!(
            users,
            ObservationTable::Supported([(30, b"local-\xff".to_vec())].into())
        );
        assert_eq!(
            groups,
            ObservationTable::Supported([(40, b"local-group".to_vec())].into())
        );
        let mut missing = LinuxNameResolver::new(&passwd, &group, lab.0.join("missing-getent"));
        assert_eq!(
            missing.counts().0.read_error,
            Some(std::io::ErrorKind::NotFound)
        );
        assert_eq!(
            missing.user(99),
            Lookup::Failed(LookupFailure::Command(std::io::ErrorKind::NotFound))
        );
    }
}
