//! Strict canonical plaintext for version 1 manifests and capture records.

mod manifest;
mod record;

pub use manifest::{decode_manifest, encode_manifest};
pub use record::{decode_record, encode_record};

use std::{fmt, fmt::Write as _, str::FromStr};

use crate::{
    digest::DigestValue,
    hash::HashAlgorithm,
    manifest::{ManifestError, PathError},
};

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
            DecodeErrorKind::XattrOrder => "xattr names must be strictly increasing",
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

fn write_digest(out: &mut String, value: &DigestValue) {
    let (tag, len) = match value.algorithm {
        HashAlgorithm::Sha256 => ("sha256", 32),
    };
    assert_eq!(value.schema_version, 1, "expected a v1 digest");
    assert_eq!(value.bytes.len(), len, "invalid digest length");
    write!(out, "{tag}:").unwrap();
    for byte in &value.bytes {
        write!(out, "{byte:02x}").unwrap();
    }
}

fn digest(token: &str) -> Parsed<DigestValue> {
    let (tag, hex) = token.split_once(':').ok_or(Kind::Digest)?;
    let (algorithm, len) = match tag {
        "sha256" => (HashAlgorithm::Sha256, 32),
        _ => return Err(Kind::UnknownAlgorithm),
    };
    if hex.len() != 2 * len || !hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(Kind::Digest);
    }
    let bytes = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).expect("validated hex"))
        .collect();
    Ok(DigestValue {
        algorithm,
        schema_version: 1,
        bytes,
    })
}

fn escape(out: &mut String, bytes: &[u8]) {
    for chunk in bytes.utf8_chunks() {
        for scalar in chunk.valid().chars() {
            if matches!(scalar, '\u{0}'..='\u{1f}' | '\u{7f}'..='\u{9f}' | ' ' | '%' | '/' | '=') {
                for byte in scalar.encode_utf8(&mut [0; 4]).bytes() {
                    write!(out, "%{byte:02X}").unwrap();
                }
            } else {
                out.push(scalar);
            }
        }
        for byte in chunk.invalid() {
            write!(out, "%{byte:02X}").unwrap();
        }
    }
}

fn unescape(token: &str) -> Parsed<Vec<u8>> {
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
    escape(&mut canonical, &raw);
    if canonical != token {
        return Err(Kind::Escape);
    }
    Ok(raw)
}

#[cfg(test)]
mod tests;
