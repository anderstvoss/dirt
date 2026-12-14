//! Strict canonical plaintext for v1 manifests, capture records and observations.

mod manifest;
mod observations;
mod provenance;
mod record;

pub(crate) use manifest::encode_content_tree;
pub use manifest::{decode_manifest, encode_manifest};
pub use observations::{decode_observations, encode_observations};
pub use provenance::{decode_provenance, encode_provenance};
pub use record::{decode_record, encode_record};

use std::{fmt, fmt::Write as _, str::FromStr};

use crate::{
    digest::DigestValue,
    graph::CatalogError,
    hash::HashAlgorithm,
    manifest::{EntryPath, ManifestError, PathError, Timestamp, UnsupportedKind},
};

/// A model value cannot be represented in the canonical v1 encoding.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EncodeError {
    Record(CatalogError),
    DigestSchemaVersion(u32),
    DigestLength { expected: usize, actual: usize },
    NanosecondOffset(u32),
    UnsupportedKind(UnsupportedKind),
    RootPath,
}

impl fmt::Display for EncodeError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Record(error) => error.fmt(out),
            Self::DigestSchemaVersion(version) => {
                write!(out, "v1 encoding requires digest schema 1, got {version}")
            }
            Self::DigestLength { expected, actual } => {
                write!(out, "expected {expected} digest bytes, got {actual}")
            }
            Self::NanosecondOffset(nanos) => write!(out, "invalid nanosecond offset {nanos}"),
            Self::RootPath => write!(out, "root path is outside this v1 field"),
            Self::UnsupportedKind(kind) => write!(out, "unsupported entry kind {kind}"),
        }
    }
}

impl std::error::Error for EncodeError {}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecodeError {
    /// One-based line number. Missing lines are reported at their expected position.
    pub line: usize,
    pub reason: DecodeErrorKind,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DecodeErrorKind {
    LineFormat,
    Header,
    Field,
    EntryKind,
    Escape,
    Number,
    Uuid,
    UnknownAlgorithm,
    Digest,
    Path(PathError),
    EntryOrder,
    XattrOrder,
    AttributeOrder,
    ObservationIdOrder,
    Manifest(ManifestError),
    RepeatedParent,
}

impl fmt::Display for DecodeError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "line {}: ", self.line)?;
        let message = match &self.reason {
            DecodeErrorKind::LineFormat => "invalid line format",
            DecodeErrorKind::Header => "unexpected object type or version",
            DecodeErrorKind::Field => "missing, unexpected or out-of-order field",
            DecodeErrorKind::EntryKind => "unknown entry kind",
            DecodeErrorKind::Escape => "invalid or noncanonical byte escape",
            DecodeErrorKind::Number => "invalid or noncanonical number",
            DecodeErrorKind::Uuid => "invalid or noncanonical UUID",
            DecodeErrorKind::UnknownAlgorithm => "unknown digest algorithm",
            DecodeErrorKind::Digest => "invalid or noncanonical digest",
            DecodeErrorKind::Path(error) => return error.fmt(out),
            DecodeErrorKind::EntryOrder => "entry paths must be strictly increasing",
            DecodeErrorKind::AttributeOrder => "attribute keys must be strictly increasing",
            DecodeErrorKind::XattrOrder => "xattr names must be strictly increasing",
            DecodeErrorKind::ObservationIdOrder => "observation IDs must be strictly increasing",
            DecodeErrorKind::Manifest(error) => return error.fmt(out),
            DecodeErrorKind::RepeatedParent => "repeated parent",
        };
        out.write_str(message)
    }
}

impl std::error::Error for DecodeError {}

use DecodeErrorKind as Kind;
type Parsed<T> = Result<T, DecodeErrorKind>;

fn at_line<T>(line: usize, value: Parsed<T>) -> Result<T, DecodeError> {
    value.map_err(|reason| DecodeError { line, reason })
}

fn object_lines<'a>(
    text: &'a str,
    header: &str,
) -> Result<impl Iterator<Item = &'a str>, DecodeError> {
    if !text.ends_with('\n') {
        return at_line(
            text.bytes().filter(|&byte| byte == b'\n').count() + 1,
            Err(Kind::LineFormat),
        );
    }
    let mut lines = text.split_terminator('\n');
    let first = at_line(1, checked_line(lines.next()))?;
    if first.starts_with('\u{feff}') {
        return at_line(1, Err(Kind::LineFormat));
    }
    if first != header {
        return at_line(1, Err(Kind::Header));
    }
    Ok(lines)
}

fn checked_line(line: Option<&str>) -> Parsed<&str> {
    let line = line.ok_or(Kind::Field)?;
    if line.is_empty()
        || line.starts_with(' ')
        || line.ends_with(' ')
        || line.contains("  ")
        || line.contains(['\t', '\r'])
    {
        return Err(Kind::LineFormat);
    }
    Ok(line)
}

fn number<T: FromStr + ToString>(token: &str) -> Parsed<T> {
    let value: T = token.parse().map_err(|_| Kind::Number)?;
    if value.to_string() != token {
        return Err(Kind::Number);
    }
    Ok(value)
}

fn field<'a>(line: Option<&'a str>, prefix: &str) -> Parsed<&'a str> {
    checked_line(line)?.strip_prefix(prefix).ok_or(Kind::Field)
}

pub(crate) fn write_path(out: &mut String, path: &EntryPath) {
    if path.is_root() {
        out.push('/');
        return;
    }
    for (index, name) in path.components().iter().enumerate() {
        if index != 0 {
            out.push('/');
        }
        write_path_component(out, name);
    }
}

pub(crate) fn write_path_component(out: &mut String, component: &[u8]) {
    escape(out, component, EscapeSet::NameOrKey);
}

fn parse_metadata_path(token: &str) -> Parsed<EntryPath> {
    if token == "/" {
        Ok(EntryPath::root())
    } else {
        parse_path(token)
    }
}

fn parse_path(token: &str) -> Parsed<EntryPath> {
    let components = token
        .split('/')
        .map(|name| unescape(name, EscapeSet::NameOrKey))
        .collect::<Parsed<_>>()?;
    EntryPath::new(components).map_err(Kind::Path)
}

fn validate_time(time: Timestamp) -> Result<(), EncodeError> {
    if time.nanoseconds >= 1_000_000_000 {
        return Err(EncodeError::NanosecondOffset(time.nanoseconds));
    }
    Ok(())
}

fn write_time(out: &mut String, time: Timestamp) {
    let _ = write!(out, "{}.{:09}", time.seconds, time.nanoseconds);
}

fn parse_time(token: &str) -> Parsed<Timestamp> {
    let (seconds, nanos) = token.split_once('.').ok_or(Kind::Number)?;
    if nanos.len() != 9 || !nanos.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Kind::Number);
    }
    Ok(Timestamp {
        seconds: number(seconds)?,
        nanoseconds: nanos.parse().map_err(|_| Kind::Number)?,
    })
}

/// Returns the algorithm tag and lowercase hex used in a canonical v1 digest.
///
/// # Errors
///
/// Returns an error if the digest version or byte length is outside v1.
pub fn digest_parts(value: &DigestValue) -> Result<(&'static str, String), EncodeError> {
    let len = match value.algorithm {
        HashAlgorithm::Sha256 => 32,
    };
    if value.schema_version != 1 {
        return Err(EncodeError::DigestSchemaVersion(value.schema_version));
    }
    if value.bytes.len() != len {
        return Err(EncodeError::DigestLength {
            expected: len,
            actual: value.bytes.len(),
        });
    }
    let mut hex = String::with_capacity(2 * len);
    // Formatting into a String cannot fail.
    for byte in &value.bytes {
        let _ = write!(hex, "{byte:02x}");
    }
    Ok((value.algorithm.tag(), hex))
}

fn write_digest(out: &mut String, value: &DigestValue) -> Result<(), EncodeError> {
    let (tag, hex) = digest_parts(value)?;
    out.push_str(tag);
    out.push(':');
    out.push_str(&hex);
    Ok(())
}

/// Parses one canonical v1 digest token, including its algorithm tag.
///
/// # Errors
///
/// Returns a digest error for a noncanonical token or an unknown algorithm.
pub fn decode_digest(token: &str) -> Result<DigestValue, DecodeErrorKind> {
    digest(token)
}

fn digest(token: &str) -> Parsed<DigestValue> {
    let (tag, hex) = token.split_once(':').ok_or(Kind::Digest)?;
    let (algorithm, len) = match tag {
        "sha256" => (HashAlgorithm::Sha256, 32),
        _ => return Err(Kind::UnknownAlgorithm),
    };
    if hex.len() != 2 * len {
        return Err(Kind::Digest);
    }
    let nibble = |byte| match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        _ => Err(Kind::Digest),
    };
    let (pairs, _) = hex.as_bytes().as_chunks::<2>();
    let bytes = pairs
        .iter()
        .map(|&[high, low]| Ok((nibble(high)? << 4) | nibble(low)?))
        .collect::<Parsed<_>>()?;
    Ok(DigestValue {
        algorithm,
        schema_version: 1,
        bytes,
    })
}

#[derive(Clone, Copy)]
enum EscapeSet {
    NameOrKey,
    Value,
}

fn escape(out: &mut String, bytes: &[u8], set: EscapeSet) {
    // Formatting into a String cannot fail.
    for chunk in bytes.utf8_chunks() {
        for scalar in chunk.valid().chars() {
            if matches!(scalar, '\u{0}'..='\u{1f}' | '\u{7f}'..='\u{9f}' | ' ' | '%')
                || (matches!(set, EscapeSet::NameOrKey) && matches!(scalar, '/' | '='))
            {
                for byte in scalar.encode_utf8(&mut [0; 4]).bytes() {
                    let _ = write!(out, "%{byte:02X}");
                }
            } else {
                out.push(scalar);
            }
        }
        for byte in chunk.invalid() {
            let _ = write!(out, "%{byte:02X}");
        }
    }
}

fn unescape(token: &str, set: EscapeSet) -> Parsed<Vec<u8>> {
    let mut raw = Vec::with_capacity(token.len());
    let mut bytes = token.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let digit = |b| match b {
                Some(b @ b'0'..=b'9') => Ok(b - b'0'),
                Some(b @ b'A'..=b'F') => Ok(b - b'A' + 10),
                _ => Err(Kind::Escape),
            };
            raw.push((digit(bytes.next())? << 4) | digit(bytes.next())?);
        } else {
            raw.push(byte);
        }
    }
    let mut canonical = String::with_capacity(token.len());
    escape(&mut canonical, &raw, set);
    if canonical != token {
        return Err(Kind::Escape);
    }
    Ok(raw)
}

#[cfg(test)]
pub(crate) mod tests;
