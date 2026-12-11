use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
};

use dirt_capture::PayloadSpool;
use dirt_core::{
    digest::ContentDigest,
    encoding::digest_parts,
    graph::CaptureRecord,
    manifest::{EntryKind, Manifest, Timestamp},
};

use crate::{Error, SnapshotId, allowlist, json::Value, restic::Cli, tree};

pub(crate) const EPOCH: Timestamp = Timestamp {
    seconds: 0,
    nanoseconds: 0,
};

pub(crate) struct Blob<'a> {
    digest: &'a ContentDigest,
    size: u64,
}

pub(crate) type Blobs<'a> = BTreeMap<String, Blob<'a>>;

pub(crate) fn blobs(manifest: &Manifest) -> Result<Blobs<'_>, Error> {
    let mut result = Blobs::new();
    for entry in manifest.entries() {
        if let EntryKind::RegularFile { size, digest } = &entry.kind {
            if *size == 0 {
                continue;
            }
            let (_, hex) = digest_parts(&digest.0)?;
            let blob = result.entry(hex.clone()).or_insert(Blob {
                digest,
                size: *size,
            });
            if blob.size != *size {
                return Err(Error::BlobSize {
                    digest: hex,
                    expected: blob.size,
                    actual: *size,
                });
            }
        }
    }
    Ok(result)
}

pub(crate) fn blob_path(data: &Path, hex: &str) -> Option<PathBuf> {
    SnapshotId::parse(hex)?;
    Some(data.join(hex.get(..2)?).join(hex))
}

pub(crate) fn expected_meta(record: &CaptureRecord, complete: bool) -> BTreeSet<String> {
    let mut names: BTreeSet<_> = ["record", "record.digest"].map(str::to_owned).into();
    if complete {
        names.extend(["README", "manifest"].map(str::to_owned));
        if record.observations().is_some() {
            names.insert("observations".to_owned());
        }
        if record.provenance().is_some() {
            names.insert("provenance".to_owned());
        }
    }
    names
}

pub(crate) fn stage(spool: &PayloadSpool, data: &Path, blobs: &Blobs<'_>) -> Result<(), Error> {
    let mut current_shard = None;
    fs::create_dir(data)?;
    for (hex, blob) in blobs {
        let path = blob_path(data, hex).ok_or(Error::Protocol("blob name"))?;
        let shard = path.parent().ok_or(Error::Protocol("blob shard"))?;
        if current_shard.as_deref() != Some(shard) {
            fs::create_dir(shard)?;
            current_shard = Some(shard.to_path_buf());
        }
        let missing = || Error::MissingSpoolBlob(blob.digest.to_string());
        let source = spool.blob_path(blob.digest).ok_or_else(missing)?;
        match fs::symlink_metadata(&source) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Err(missing()),
            result => {
                result?;
            }
        }
        dirt_platform::copy_payload(&source, &path)?;
        verify_blob(&path, blob)?;
    }
    Ok(())
}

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

fn verify_blob(path: &Path, blob: &Blob<'_>) -> Result<(), Error> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() {
        return Err(
            io::Error::new(io::ErrorKind::InvalidData, "blob is not a regular file").into(),
        );
    }
    if metadata.len() != blob.size {
        return Err(Error::BlobSize {
            digest: blob.digest.to_string(),
            expected: blob.size,
            actual: metadata.len(),
        });
    }
    let actual = tree::file_digest(path, &blob.digest.0)?;
    if actual != blob.digest.0 {
        return Err(Error::BlobDigest {
            expected: blob.digest.to_string(),
            actual: actual.to_string(),
        });
    }
    Ok(())
}

pub(crate) fn verify_payloads(data: &Path, blobs: &Blobs<'_>) -> Result<(), Error> {
    for (hex, blob) in blobs {
        verify_blob(
            &blob_path(data, hex).ok_or(Error::Protocol("blob name"))?,
            blob,
        )?;
    }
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
