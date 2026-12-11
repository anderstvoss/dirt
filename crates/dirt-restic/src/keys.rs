use std::{ffi::OsStr, io::Write as _, path::Path};

use crate::{
    Error, PasswordSource, SnapshotId, index,
    json::Value,
    namespace,
    restic::{self, Cli},
};

/// The installation key and any other repository keys with non-neutral labels.
#[derive(Debug)]
pub struct KeyReport {
    pub installation_key: SnapshotId,
    pub non_neutral_keys: Vec<SnapshotId>,
}

struct Key {
    id: SnapshotId,
    user: String,
    host: String,
    current: bool,
}

fn list(
    cli: &Cli,
    password: &PasswordSource,
    hint: Option<&SnapshotId>,
) -> Result<Vec<Key>, Error> {
    let mut args = vec!["list", "--json"];
    if let Some(hint) = hint {
        args.extend(["--key-hint", hint.as_str()]);
    }
    let output = cli.invoke("key", args, password, None)?;
    let Value::Array(keys) = restic::json(&output, "key list JSON")? else {
        return Err(Error::Protocol("key list array"));
    };
    keys.into_iter()
        .map(|key| {
            let field = |name| {
                key.get(name)
                    .and_then(Value::text)
                    .ok_or(Error::Protocol("key field"))
            };
            let id = SnapshotId::parse(field("id")?).ok_or(Error::Protocol("key ID"))?;
            Ok(Key {
                id,
                user: field("userName")?.to_owned(),
                host: field("hostName")?.to_owned(),
                current: key.get("current").and_then(Value::boolean).unwrap_or(false),
            })
        })
        .collect()
}

pub(crate) fn warnings(cli: &Cli) -> Result<Vec<SnapshotId>, Error> {
    Ok(non_neutral(list(cli, &cli.password, None)?))
}

fn non_neutral(keys: Vec<Key>) -> Vec<SnapshotId> {
    keys.into_iter()
        .filter(|key| key.user != "dirt" || key.host != "dirt")
        .map(|key| key.id)
        .collect()
}

pub(crate) fn install(
    cli: &Cli,
    new_password: &Path,
    key_id: &Path,
    initialize: bool,
) -> Result<KeyReport, Error> {
    let _lock = index::lock(key_id)?;
    if key_id.try_exists()? {
        return Err(Error::Protocol("installation key ID file already exists"));
    }
    let initial = if initialize {
        let host = namespace::host_token()?;
        cli.invoke_at("init", ["--json"], &cli.password, None, &host)?;
        let mut owned = list(cli, &cli.password, None)?
            .into_iter()
            .filter(|key| key.user == "dirt" && key.host == host);
        let initial = owned
            .next()
            .filter(|_| owned.next().is_none())
            .ok_or(Error::Protocol("cannot identify the key created by init"))?;
        Some(initial.id)
    } else {
        None
    };
    let args = [
        "add",
        "--user",
        "dirt",
        "--host",
        "dirt",
        "--new-password-file",
    ]
    .map(OsStr::new);
    let output = cli.run("key", args.into_iter().chain([new_password.as_os_str()]))?;
    let output = std::str::from_utf8(&output).map_err(|_| Error::Protocol("key add response"))?;
    let key = output
        .lines()
        .find_map(|line| {
            line.strip_prefix("saved new key with ID ")
                .and_then(SnapshotId::parse)
        })
        .ok_or(Error::Protocol("key add ID"))?;
    let password = PasswordSource::File(new_password.to_owned());
    let keys = list(cli, &password, Some(&key))?;
    if !keys.iter().any(|entry| {
        entry.id == key && entry.user == "dirt" && entry.host == "dirt" && entry.current
    }) {
        return Err(Error::Protocol("new key labels"));
    }
    // Record the ID before removing the bootstrap key. If cleanup fails, the
    // verified installation ID is still available and bootstrap still works.
    index::replace(key_id, |file| writeln!(file, "{}", key.as_str()))?;
    if let Some(initial) = initial {
        cli.invoke(
            "key",
            ["remove", "--key-hint", key.as_str(), initial.as_str()],
            &password,
            None,
        )?;
    }
    Ok(KeyReport {
        installation_key: key,
        non_neutral_keys: non_neutral(list(cli, &password, None)?),
    })
}
