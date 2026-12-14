use std::{collections::BTreeMap, fmt::Write as _};

use crate::{
    attribute::{Attribute, AttributeKey, Class, Value},
    digest::ContentDigest,
    manifest::{
        DeviceKind, Entry, EntryKind, EntryMetadata, HardlinkGroup, Manifest, ManifestBuilder,
        ManifestError, Ownership,
    },
};

use super::{
    DecodeError, EncodeError, EscapeSet, Kind, Parsed, at_line, checked_line, digest, escape,
    number, object_lines, parse_metadata_path, parse_time, unescape, validate_time, write_digest,
    write_path, write_time,
};

const HEADER: &str = "dirt-manifest 1";

/// Emits the canonical v1 manifest.
///
/// # Errors
///
/// Returns an error if an entry kind, digest or modification time is outside
/// the v1 encoding.
pub fn encode_manifest(manifest: &Manifest) -> Result<String, EncodeError> {
    encode(manifest, true)
}

pub(crate) fn encode_content_tree(manifest: &Manifest) -> Result<String, EncodeError> {
    encode(manifest, false)
}

fn encode(manifest: &Manifest, include_metadata: bool) -> Result<String, EncodeError> {
    // Formatting into a String cannot fail.
    let mut out = format!("{HEADER}\n");
    for entry in manifest.all_entries() {
        if entry.path.is_root() && !include_metadata {
            continue;
        }
        write_path(&mut out, &entry.path);
        match &entry.kind {
            EntryKind::Directory => out.push_str(" d"),
            EntryKind::RegularFile { size, digest } => {
                let _ = write!(out, " f {size} ");
                write_digest(&mut out, &digest.0)?;
            }
            EntryKind::Symlink { target } => {
                out.push_str(" l target=");
                escape(&mut out, target, EscapeSet::Value);
            }
            EntryKind::Fifo => out.push_str(" p"),
            EntryKind::Device { kind, major, minor } => {
                let token = match kind {
                    DeviceKind::Character => 'c',
                    DeviceKind::Block => 'b',
                };
                let _ = write!(out, " {token} {major}:{minor}");
            }
            EntryKind::Unsupported(kind) => return Err(EncodeError::UnsupportedKind(*kind)),
        }
        let metadata = &entry.metadata;
        // Both forms require a manifest representable in v1.
        if let Some(mtime) = metadata.mtime {
            validate_time(mtime)?;
        }
        if include_metadata {
            write_metadata(&mut out, metadata)?;
        }
        out.push('\n');
    }
    Ok(out)
}

fn write_metadata(out: &mut String, metadata: &EntryMetadata) -> Result<(), EncodeError> {
    if let Some(mode) = metadata.mode {
        let _ = write!(out, " mode={mode:o}");
    }
    if let Some(Ownership { uid, gid }) = metadata.owner {
        let _ = write!(out, " owner={uid}:{gid}");
    }
    if let Some(mtime) = metadata.mtime {
        out.push_str(" mtime=");
        write_time(out, mtime);
    }
    if let Some(xattrs) = &metadata.xattrs {
        out.push_str(" xattrs");
        for (name, value) in xattrs {
            out.push_str(" x=");
            escape(out, name, EscapeSet::NameOrKey);
            out.push('=');
            escape(out, value, EscapeSet::Value);
        }
    }
    if let Some(group) = &metadata.hardlink_group {
        out.push_str(" hardlink=");
        escape(out, &group.0, EscapeSet::NameOrKey);
    }
    for (key, attribute) in &metadata.extended {
        out.push(' ');
        if attribute.class == Class::Critical {
            out.push('!');
        }
        out.push_str(key.as_str());
        match &attribute.value {
            Value::Inline(value) => {
                out.push('=');
                escape(out, value, EscapeSet::Value);
            }
            Value::Payload { size, digest } => {
                let _ = write!(out, "@{size},");
                write_digest(out, &digest.0)?;
            }
        }
    }
    Ok(())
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
            | ManifestError::InvalidDeviceNumber(path)
            | ManifestError::InvalidRootKind(path)
            | ManifestError::InvalidAttribute { path, .. }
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
    let path = parse_metadata_path(tokens.next().ok_or(Kind::Field)?)?;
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
                EscapeSet::Value,
            )?,
        },
        "p" => EntryKind::Fifo,
        token @ ("c" | "b") => {
            let (major, minor) = tokens
                .next()
                .and_then(|value| value.split_once(':'))
                .ok_or(Kind::Number)?;
            EntryKind::Device {
                kind: if token == "c" {
                    DeviceKind::Character
                } else {
                    DeviceKind::Block
                },
                major: number(major)?,
                minor: number(minor)?,
            }
        }
        _ => return Err(Kind::EntryKind),
    };

    let mut tokens = tokens.peekable();
    let mode = field_value(&mut tokens, "mode=")
        .map(parse_mode)
        .transpose()?;
    let owner = field_value(&mut tokens, "owner=")
        .map(parse_owner)
        .transpose()?;
    let mtime = field_value(&mut tokens, "mtime=")
        .map(parse_time)
        .transpose()?;
    let xattrs = if tokens.next_if_eq(&"xattrs").is_some() {
        let mut xattrs = BTreeMap::new();
        while let Some(attribute) = field_value(&mut tokens, "x=") {
            let (name, value) = attribute.split_once('=').ok_or(Kind::Field)?;
            let name = unescape(name, EscapeSet::NameOrKey)?;
            if xattrs
                .last_key_value()
                .is_some_and(|(previous, _)| previous >= &name)
            {
                return Err(Kind::XattrOrder);
            }
            xattrs.insert(name, unescape(value, EscapeSet::Value)?);
        }
        Some(xattrs)
    } else {
        None
    };
    let hardlink_group = field_value(&mut tokens, "hardlink=")
        .map(|key| unescape(key, EscapeSet::NameOrKey).map(HardlinkGroup))
        .transpose()?;
    let mut extended = BTreeMap::new();
    for token in tokens {
        let (key, attribute) = parse_attribute(token)?;
        if extended
            .last_key_value()
            .is_some_and(|(previous, _)| previous >= &key)
        {
            return Err(Kind::AttributeOrder);
        }
        extended.insert(key, attribute);
    }
    Ok(Entry {
        path,
        kind,
        metadata: EntryMetadata {
            mode,
            owner,
            mtime,
            xattrs,
            hardlink_group,
            extended,
        },
    })
}

fn parse_attribute(token: &str) -> Parsed<(AttributeKey, Attribute)> {
    let (class, token) = token
        .strip_prefix('!')
        .map_or((Class::Ancillary, token), |rest| (Class::Critical, rest));
    let separator = token.find(['=', '@']).ok_or(Kind::Field)?;
    let key = AttributeKey::new(&token[..separator]).ok_or(Kind::Field)?;
    let value = &token[separator + 1..];
    let value = if token.as_bytes()[separator] == b'=' {
        Value::Inline(unescape(value, EscapeSet::Value)?)
    } else {
        let (size, value) = value.split_once(',').ok_or(Kind::Field)?;
        Value::Payload {
            size: number(size)?,
            digest: ContentDigest(digest(value)?),
        }
    };
    Ok((key, Attribute { class, value }))
}

fn field_value<'a>(
    tokens: &mut std::iter::Peekable<impl Iterator<Item = &'a str>>,
    prefix: &str,
) -> Option<&'a str> {
    let value = tokens.peek()?.strip_prefix(prefix)?;
    tokens.next();
    Some(value)
}

fn parse_mode(token: &str) -> Parsed<u32> {
    let value = u32::from_str_radix(token, 8).map_err(|_| Kind::Number)?;
    if format!("{value:o}") != token {
        return Err(Kind::Number);
    }
    Ok(value)
}

fn parse_owner(token: &str) -> Parsed<Ownership> {
    let (uid, gid) = token.split_once(':').ok_or(Kind::Number)?;
    Ok(Ownership {
        uid: number(uid)?,
        gid: number(gid)?,
    })
}
