use std::{fmt::Write as _, str::FromStr};

use crate::{
    digest::{FullStateDigest, ObservationsDigest, ProvenanceDigest},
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
    out.push_str("\nstate ");
    write_digest(&mut out, &record.state().0)?;
    out.push('\n');
    if let Some(observations) = record.observations() {
        out.push_str("observations ");
        write_digest(&mut out, &observations.0)?;
        out.push('\n');
    }
    if let Some(provenance) = record.provenance() {
        out.push_str("provenance ");
        write_digest(&mut out, &provenance.0)?;
        out.push('\n');
    }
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
    let state = at_line(6, field(lines.next(), "state ").and_then(digest))?;
    let mut extra = lines.zip(7..).peekable();
    let observations = optional_digest(&mut extra, "observations ")?;
    let provenance = optional_digest(&mut extra, "provenance ")?;
    if let Some((line, index)) = extra.next() {
        return at_line(index, checked_line(Some(line)).and(Err(Kind::Field)));
    }
    let record = at_line(
        5,
        CaptureRecord::try_new(id, dataset, captured, parents, FullStateDigest(state))
            .map_err(|_| Kind::RepeatedParent),
    )?;
    let record = if let Some(value) = observations {
        record.with_observations(ObservationsDigest(value))
    } else {
        record
    };
    Ok(if let Some(value) = provenance {
        record.with_provenance(ProvenanceDigest(value))
    } else {
        record
    })
}

fn optional_digest<'a>(
    lines: &mut std::iter::Peekable<impl Iterator<Item = (&'a str, usize)>>,
    prefix: &str,
) -> Result<Option<crate::digest::DigestValue>, DecodeError> {
    lines
        .next_if(|(line, _)| line.starts_with(prefix))
        .map(|(line, index)| at_line(index, field(Some(line), prefix).and_then(digest)))
        .transpose()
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
