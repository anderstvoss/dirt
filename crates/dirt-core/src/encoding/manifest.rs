use std::{collections::BTreeMap, fmt::Write as _};

use crate::{
    digest::ContentDigest,
    manifest::{
        Entry, EntryKind, EntryMetadata, EntryPath, HardlinkGroup, Manifest, ManifestBuilder,
        ManifestError, ModificationTime,
    },
};

use super::{
    DecodeError, Kind, Parsed, at_line, checked_line, digest, escape, number, object_lines,
    unescape, write_digest,
};

const HEADER: &str = "dirt-manifest 1";

/// Emits the canonical v1 manifest.
///
/// # Panics
///
/// Panics if a digest has a schema version other than 1 or a byte length that
/// does not match its algorithm, or a modification time has an offset of one
/// billion nanoseconds or more.
#[must_use]
pub fn encode_manifest(manifest: &Manifest) -> String {
    let mut out = format!("{HEADER}\n");
    for entry in manifest.entries() {
        write_path(&mut out, &entry.path);
        match &entry.kind {
            EntryKind::Directory => out.push_str(" d"),
            EntryKind::RegularFile { size, digest } => {
                write!(out, " f {size} ").unwrap();
                write_digest(&mut out, &digest.0);
            }
            EntryKind::Symlink { target } => {
                out.push_str(" l target=");
                escape(&mut out, target);
            }
            EntryKind::Unsupported(_) => unreachable!("validated by ManifestBuilder"),
        }
        let metadata = &entry.metadata;
        if let Some(mode) = metadata.mode {
            write!(out, " mode={mode:o}").unwrap();
        }
        if let Some(mtime) = metadata.mtime {
            assert!(
                mtime.nanoseconds < 1_000_000_000,
                "invalid nanosecond offset"
            );
            write!(out, " mtime={}.{:09}", mtime.seconds, mtime.nanoseconds).unwrap();
        }
        if let Some(xattrs) = &metadata.xattrs {
            out.push_str(" xattrs");
            for (name, value) in xattrs {
                out.push_str(" x=");
                escape(&mut out, name);
                out.push('=');
                escape(&mut out, value);
            }
        }
        if let Some(group) = &metadata.hardlink_group {
            out.push_str(" hardlink=");
            escape(&mut out, &group.0);
        }
        out.push('\n');
    }
    out
}

fn write_path(out: &mut String, path: &EntryPath) {
    for (index, name) in path.components().iter().enumerate() {
        if index != 0 {
            out.push('/');
        }
        escape(out, name);
    }
}

/// Reads a canonical v1 manifest and validates it with the manifest builder.
///
/// # Errors
///
/// Returns the offending line and reason for invalid or noncanonical text.
pub fn decode_manifest(text: &str) -> Result<Manifest, DecodeError> {
    let mut builder = ManifestBuilder::default();
    let mut previous = None;
    for (index, line) in object_lines(text, HEADER)?.enumerate() {
        let line_number = index + 2;
        let entry = at_line(line_number, parse_entry(line))?;
        if previous.as_ref().is_some_and(|path| path >= &entry.path) {
            return at_line(line_number, Err(Kind::EntryOrder));
        }
        previous = Some(entry.path.clone());
        builder.push(entry);
    }
    builder.build().map_err(|error| {
        let path = match &error {
            ManifestError::DuplicatePath(path)
            | ManifestError::MissingParent { path, .. }
            | ManifestError::ParentNotDirectory { path, .. }
            | ManifestError::UnsupportedKind { path, .. }
            | ManifestError::HardlinkOnNonRegularFile(path)
            | ManifestError::InconsistentHardlinkGroup { other: path, .. } => path,
        };
        let mut prefix = String::new();
        write_path(&mut prefix, path);
        prefix.push(' ');
        let preceding = text
            .split_terminator('\n')
            .skip(1)
            .take_while(|line| !line.starts_with(&prefix))
            .count();
        DecodeError {
            line: preceding + 2,
            reason: Kind::Manifest(error),
        }
    })
}

fn parse_entry(line: &str) -> Parsed<Entry> {
    let mut tokens = checked_line(Some(line))?.split(' ');
    let components = tokens
        .next()
        .ok_or(Kind::Field)?
        .split('/')
        .map(unescape)
        .collect::<Parsed<_>>()?;
    let path = EntryPath::new(components).map_err(Kind::Path)?;
    let kind = match tokens.next().ok_or(Kind::Field)? {
        "d" => EntryKind::Directory,
        "f" => EntryKind::RegularFile {
            size: number(tokens.next().ok_or(Kind::Field)?)?,
            digest: ContentDigest(digest(tokens.next().ok_or(Kind::Field)?)?),
        },
        "l" => EntryKind::Symlink {
            target: unescape(
                tokens
                    .next()
                    .and_then(|s| s.strip_prefix("target="))
                    .ok_or(Kind::Field)?,
            )?,
        },
        _ => return Err(Kind::EntryKind),
    };

    let mut tokens = tokens.peekable();
    let mut field = |prefix| {
        let value = tokens.peek()?.strip_prefix(prefix)?;
        tokens.next();
        Some(value)
    };
    let mode = field("mode=").map(parse_mode).transpose()?;
    let mtime = field("mtime=").map(parse_mtime).transpose()?;
    let xattrs = if tokens.next_if_eq(&"xattrs").is_some() {
        let mut xattrs = BTreeMap::new();
        while let Some(token) = tokens.next_if(|token| token.starts_with("x=")) {
            let (name, value) = token[2..].split_once('=').ok_or(Kind::Field)?;
            let name = unescape(name)?;
            if xattrs
                .last_key_value()
                .is_some_and(|(previous, _)| previous >= &name)
            {
                return Err(Kind::XattrOrder);
            }
            xattrs.insert(name, unescape(value)?);
        }
        Some(xattrs)
    } else {
        None
    };
    let hardlink_group = tokens
        .next_if(|token| token.starts_with("hardlink="))
        .map(|token| unescape(&token["hardlink=".len()..]).map(HardlinkGroup))
        .transpose()?;
    if tokens.next().is_some() {
        return Err(Kind::Field);
    }
    Ok(Entry {
        path,
        kind,
        metadata: EntryMetadata {
            mode,
            mtime,
            xattrs,
            hardlink_group,
        },
    })
}

fn parse_mode(token: &str) -> Parsed<u32> {
    let value = u32::from_str_radix(token, 8).map_err(|_| Kind::Number)?;
    if format!("{value:o}") != token {
        return Err(Kind::Number);
    }
    Ok(value)
}

fn parse_mtime(token: &str) -> Parsed<ModificationTime> {
    let (seconds, nanos) = token.split_once('.').ok_or(Kind::Number)?;
    if nanos.len() != 9 || !nanos.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Kind::Number);
    }
    Ok(ModificationTime {
        seconds: number(seconds)?,
        nanoseconds: nanos.parse().map_err(|_| Kind::Number)?,
    })
}
