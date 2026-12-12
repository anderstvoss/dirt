use std::{fmt::Write as _, str::FromStr};

use crate::{
    digest::{FullStateDigest, PartDigest},
    graph::CaptureRecord,
};

use super::{
    DecodeError, EncodeError, Kind, Parsed, at_line, checked_line, digest, field, object_lines,
    parse_time, validate_time, write_digest, write_time,
};

const HEADER: &str = "dirt-record 1";

/// Emits the canonical v1 capture record.
///
/// # Errors
///
/// Returns an error for repeated parents, an invalid timestamp offset, or a digest outside v1.
pub fn encode_record(record: &CaptureRecord) -> Result<String, EncodeError> {
    CaptureRecord::check_parents(record.id(), record.parents()).map_err(EncodeError::Record)?;
    validate_time(record.captured())?;
    let mut out = format!(
        "{HEADER}\nid {}\ndataset {}\ncaptured ",
        record.id(),
        record.dataset()
    );
    write_time(&mut out, record.captured());
    out.push_str("\nparents");
    // Formatting into a String cannot fail.
    for parent in record.parents() {
        let _ = write!(out, " {parent}");
    }
    out.push_str("\nfilesystem ");
    write_digest(&mut out, &record.filesystem().0)?;
    out.push('\n');
    if let Some(capture) = record.capture() {
        out.push_str("capture ");
        write_digest(&mut out, &capture.0)?;
        out.push('\n');
    }
    out.push_str("state ");
    write_digest(&mut out, &record.state().0)?;
    out.push('\n');
    Ok(out)
}

/// Reads a canonical v1 capture record.
///
/// # Errors
///
/// Returns the offending line and reason for invalid or noncanonical text.
pub fn decode_record(text: &str) -> Result<CaptureRecord, DecodeError> {
    let mut lines = object_lines(text, HEADER)?;
    let id = at_line(2, field(lines.next(), "id ").and_then(uuid))?;
    let dataset = at_line(3, field(lines.next(), "dataset ").and_then(uuid))?;
    let captured = at_line(4, field(lines.next(), "captured ").and_then(parse_time))?;
    let parents = at_line(5, parse_parents(lines.next()))?;
    let filesystem = at_line(6, field(lines.next(), "filesystem ").and_then(digest))?;
    let mut next = lines.next();
    let capture = if let Some(token) = next.and_then(|line| line.strip_prefix("capture ")) {
        let value = at_line(7, field(next, "capture ").and_then(|_| digest(token)))?;
        next = lines.next();
        Some(PartDigest(value))
    } else {
        None
    };
    let line = 7 + usize::from(capture.is_some());
    let state = at_line(line, field(next, "state ").and_then(digest))?;
    if let Some(extra) = lines.next() {
        return at_line(line + 1, checked_line(Some(extra)).and(Err(Kind::Field)));
    }
    let record = at_line(
        5,
        CaptureRecord::try_new(
            id,
            dataset,
            captured,
            parents,
            FullStateDigest(state),
            PartDigest(filesystem),
        )
        .map_err(|_| Kind::RepeatedParent),
    )?;
    Ok(match capture {
        Some(digest) => record.with_capture(digest),
        None => record,
    })
}

fn uuid<T: FromStr + ToString>(token: &str) -> Parsed<T> {
    let id: T = token.parse().map_err(|_| Kind::Uuid)?;
    if id.to_string() != token {
        return Err(Kind::Uuid);
    }
    Ok(id)
}

fn parse_parents<T: FromStr + ToString>(line: Option<&str>) -> Parsed<Vec<T>> {
    let line = checked_line(line)?;
    if line == "parents" {
        return Ok(Vec::new());
    }
    line.strip_prefix("parents ")
        .ok_or(Kind::Field)?
        .split(' ')
        .map(uuid)
        .collect()
}
