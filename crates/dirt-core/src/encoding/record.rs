use std::{fmt::Write as _, str::FromStr};

use crate::{digest::FullStateDigest, graph::CaptureRecord};

use super::{DecodeError, Kind, Parsed, at_line, checked_line, digest, object_lines, write_digest};

const HEADER: &str = "dirt-record 1";

/// Emits the canonical v1 capture record.
///
/// # Panics
///
/// Panics if a parent is repeated, the state digest's schema version is not
/// 1, or its byte length does not match its algorithm.
#[must_use]
pub fn encode_record(record: &CaptureRecord) -> String {
    CaptureRecord::check_parents(record.id(), record.parents()).expect("expected distinct parents");
    let mut out = format!(
        "{HEADER}\nid {}\ndataset {}\nparents",
        record.id(),
        record.dataset()
    );
    for parent in record.parents() {
        write!(out, " {parent}").unwrap();
    }
    out.push_str("\nstate ");
    write_digest(&mut out, &record.state().0);
    out.push('\n');
    out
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
    let parents = at_line(4, parse_parents(lines.next()))?;
    let state = at_line(5, field(lines.next(), "state ").and_then(digest))?;
    if let Some(line) = lines.next() {
        return at_line(6, checked_line(Some(line)).and(Err(Kind::Field)));
    }
    at_line(
        4,
        CaptureRecord::try_new(id, dataset, parents, FullStateDigest(state))
            .map_err(|_| Kind::RepeatedParent),
    )
}

fn field<'a>(line: Option<&'a str>, prefix: &str) -> Parsed<&'a str> {
    checked_line(line)?.strip_prefix(prefix).ok_or(Kind::Field)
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
