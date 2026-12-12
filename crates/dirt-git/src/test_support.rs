//! Shared Linux test fixtures for Git stores.

use std::{fs, io, path::Path, process::Command};

use crate::{Oid, Repository};

const MIN_SUBSTRING: usize = 8;

/// Scans decoded Git objects and raw side files for test privacy needles.
///
/// # Errors
/// Reports an unexpected needle, malformed Git output, or a failed file or
/// object read.
pub fn scan_store(repo: &Repository, needles: &[&[u8]]) -> io::Result<()> {
    let batch = repo
        .git
        .output("cat-file", &["--batch-all-objects", "--batch"])
        .map_err(io::Error::other)?;
    scan_objects(&batch, needles)?;
    scan_side_files(repo.path(), repo.path(), needles)
}

fn scan_objects(mut batch: &[u8], needles: &[&[u8]]) -> io::Result<()> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "invalid Git object batch");
    while !batch.is_empty() {
        let end = batch
            .iter()
            .position(|&byte| byte == b'\n')
            .ok_or_else(invalid)?;
        let header = std::str::from_utf8(&batch[..end]).map_err(io::Error::other)?;
        let mut fields = header.split(' ');
        let id = fields
            .next()
            .filter(|id| Oid::parse(id).is_some())
            .ok_or_else(invalid)?;
        let kind = fields.next().ok_or_else(invalid)?;
        let size = fields
            .next()
            .and_then(|size| size.parse::<usize>().ok())
            .ok_or_else(invalid)?;
        if !matches!(kind, "blob" | "tree" | "commit" | "tag") || fields.next().is_some() {
            return Err(invalid());
        }
        let (object, rest) = batch[end + 1..]
            .split_at_checked(size)
            .ok_or_else(invalid)?;
        check(object, needles, false, &format!("Git {kind} {id}"))?;
        batch = rest.strip_prefix(b"\n").ok_or_else(invalid)?;
    }
    Ok(())
}

fn scan_side_files(root: &Path, path: &Path, needles: &[&[u8]]) -> io::Result<()> {
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let path = entry.path();
        let kind = entry.file_type()?;
        if kind.is_dir() {
            scan_side_files(root, &path, needles)?;
            continue;
        }
        let relative = path.strip_prefix(root).map_err(io::Error::other)?;
        // Compressed loose objects, packs and their binary indexes are covered
        // by cat-file above. Side files in those directories (including .keep)
        // still get scanned. Binary checksums and deflate bytes are not text.
        if kind.is_file() && is_object_storage(relative) {
            continue;
        }
        let bytes = if kind.is_symlink() {
            fs::read_link(&path)?.into_os_string().into_encoded_bytes()
        } else {
            fs::read(&path)?
        };
        let text = std::str::from_utf8(&bytes).is_ok()
            && bytes
                .iter()
                .all(|byte| !byte.is_ascii_control() || matches!(byte, b'\n' | b'\r' | b'\t'));
        check(&bytes, needles, text, &path.display().to_string())?;
    }
    Ok(())
}

fn is_object_storage(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|value| value.to_str()) else {
        return false;
    };
    if path.parent() == Some(Path::new("objects/pack")) {
        if name == "multi-pack-index" || name.starts_with("tmp_pack_") {
            return true;
        }
        let Some((stem, ext)) = name.rsplit_once('.') else {
            return false;
        };
        return (stem.strip_prefix("pack-").is_some_and(|id| hex(id, 40))
            && matches!(ext, "pack" | "idx" | "rev" | "bitmap" | "mtimes"))
            || (stem
                .strip_prefix("multi-pack-index-")
                .is_some_and(|id| hex(id, 40))
                && ext == "bitmap");
    }
    if path == Path::new("objects/info/commit-graph")
        || (path.parent() == Some(Path::new("objects/info/commit-graphs"))
            && path.extension().is_some_and(|ext| ext == "graph"))
    {
        return true;
    }
    let shard = path
        .parent()
        .and_then(|parent| parent.strip_prefix("objects").ok());
    shard
        .and_then(Path::to_str)
        .is_some_and(|shard| hex(shard, 2))
        && (hex(name, 38) || name.starts_with("tmp_obj_"))
}

fn hex(value: &str, len: usize) -> bool {
    value.len() == len && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn check(bytes: &[u8], needles: &[&[u8]], text_side_file: bool, source: &str) -> io::Result<()> {
    // Short host or account names can occur even in genuine file payloads or
    // binary tree entries. Match those only as delimited tokens in text side
    // files. Long synthetic names and scratch paths get exact byte searches.
    for &needle in needles {
        if needle.is_empty() || (needle.len() < MIN_SUBSTRING && !text_side_file) {
            continue;
        }
        let matched = bytes
            .windows(needle.len())
            .enumerate()
            .any(|(offset, candidate)| {
                candidate == needle
                    && (needle.len() >= MIN_SUBSTRING
                        || (offset
                            .checked_sub(1)
                            .and_then(|index| bytes.get(index))
                            .copied()
                            .is_none_or(delimiter)
                            && bytes
                                .get(offset + needle.len())
                                .copied()
                                .is_none_or(delimiter)))
            });
        if matched {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("privacy needle matched {source}"),
            ));
        }
    }
    Ok(())
}

fn delimiter(byte: u8) -> bool {
    byte.is_ascii() && !byte.is_ascii_alphanumeric() && !b"_.-".contains(&byte)
}

/// Wraps a fixture command in a private UTS namespace and checks its hostname
/// before handing off to the child.
#[must_use]
pub fn in_uts(command: &Command, hostname: &str) -> Command {
    let mut wrapped = Command::new("/usr/bin/unshare");
    wrapped
        .args([
            "--user",
            "--map-root-user",
            "--uts",
            "/bin/sh",
            "-c",
            r#"/usr/bin/hostname "$1" && [ "$(/usr/bin/hostname)" = "$1" ] && shift && exec "$@""#,
            "dirt-test-uts",
            hostname,
        ])
        .arg(command.get_program())
        .args(command.get_args());
    for (name, value) in command.get_envs() {
        if let Some(value) = value {
            wrapped.env(name, value);
        } else {
            wrapped.env_remove(name);
        }
    }
    if let Some(dir) = command.get_current_dir() {
        wrapped.current_dir(dir);
    }
    wrapped
}

/// Whether the test runner can set a private UTS hostname without sudo.
#[must_use]
pub fn uts_available() -> bool {
    in_uts(&Command::new("/usr/bin/true"), "dirt-test-uts-probe")
        .output()
        .is_ok_and(|output| output.status.success())
}
