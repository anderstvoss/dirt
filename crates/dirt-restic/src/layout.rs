use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

#[cfg(test)]
pub(crate) use dirt_capture::level2::blob_path;
pub(crate) use dirt_capture::level2::{Blobs, blobs, expected_meta};

pub(crate) fn stage(
    spool: &dirt_capture::PayloadSpool,
    data: &Path,
    blobs: &Blobs<'_>,
) -> Result<(), Error> {
    Ok(dirt_capture::level2::stage(spool, data, blobs)?)
}
use dirt_core::manifest::Timestamp;

use crate::{Error, SnapshotId, allowlist, json::Value, restic::Cli};

pub(crate) const EPOCH: Timestamp = Timestamp {
    seconds: 0,
    nanoseconds: 0,
};

pub(crate) fn neutralize(path: &Path) -> Result<(), Error> {
    let directory = fs::symlink_metadata(path)?.is_dir();
    if directory {
        for entry in fs::read_dir(path)? {
            neutralize(&entry?.path())?;
        }
    }
    let failures = dirt_platform::apply_xattrs(path, &BTreeMap::new())?;
    if !failures.is_empty() {
        return Err(Error::StagingMetadata(failures));
    }
    dirt_platform::set_mode(path, if directory { 0o500 } else { 0o400 })?;
    dirt_platform::set_mtime(path, EPOCH)?;
    Ok(())
}

fn entries<'a>(
    id: &SnapshotId,
    tree: &'a Value,
    area: &str,
    expected: impl Iterator<Item = &'a str>,
) -> Result<BTreeMap<&'a str, &'a Value>, Error> {
    let nodes = allowlist::nodes(id, tree)?;
    let names: BTreeMap<_, _> = nodes
        .iter()
        .filter_map(|node| {
            node.get("name")
                .and_then(Value::text)
                .map(|name| (name, node))
        })
        .collect();
    let keys: BTreeSet<_> = names.keys().copied().collect();
    let expected: BTreeSet<_> = expected.collect();
    if names.len() != nodes.len() || keys != expected {
        return Err(allowlist::bad(
            id,
            area,
            &format!("{expected:?}"),
            &format!("{keys:?} ({} nodes)", nodes.len()),
        ));
    }
    Ok(names)
}

fn subtree(cli: &Cli, id: &SnapshotId, node: &Value) -> Result<Value, Error> {
    let tree = allowlist::node(id, node, true, None)?.ok_or(Error::Protocol("subtree"))?;
    cli.object("blob", &tree)
}

pub(crate) fn verify_tree(
    cli: &Cli,
    id: &SnapshotId,
    tree: &SnapshotId,
    blobs: &Blobs<'_>,
    meta: &BTreeSet<String>,
) -> Result<(), Error> {
    let root = cli.object("blob", tree)?;
    let nodes = entries(id, &root, "root names", ["data", "meta"].into_iter())?;
    let data = subtree(
        cli,
        id,
        nodes.get("data").ok_or(Error::Protocol("data root"))?,
    )?;
    let metadata = subtree(
        cli,
        id,
        nodes.get("meta").ok_or(Error::Protocol("metadata root"))?,
    )?;
    for (_, value) in entries(
        id,
        &metadata,
        "metadata names",
        meta.iter().map(String::as_str),
    )? {
        allowlist::node(id, value, false, None)?;
    }
    let mut shards: BTreeMap<&str, BTreeMap<&str, u64>> = BTreeMap::new();
    for (hex, blob) in blobs {
        let shard = hex.get(..2).ok_or(Error::Protocol("blob shard"))?;
        shards.entry(shard).or_default().insert(hex, blob.size);
    }
    for (shard, node) in entries(id, &data, "shard names", shards.keys().copied())? {
        let files = subtree(cli, id, node)?;
        let expected = shards.get(shard).ok_or(Error::Protocol("blob shard"))?;
        for (name, file) in entries(id, &files, "blob names", expected.keys().copied())? {
            allowlist::node(id, file, false, expected.get(name).copied())?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{json, tests::test_snapshot};

    #[test]
    fn unexpected_names_are_reported_with_both_sets() {
        let value = json::parse(br#"{"nodes":[{"name":"unexpected"}]}"#).unwrap();
        assert!(
            matches!(entries(&test_snapshot(), &value, "blob names", ["expected"].into_iter()),
            Err(Error::Corruption { field, expected, actual, .. }) if
                field == "blob names" && expected.contains("expected") && actual.contains("unexpected"))
        );
    }
}
