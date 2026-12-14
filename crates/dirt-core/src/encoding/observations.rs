use std::{collections::BTreeMap, fmt::Write as _, iter::Peekable};

use crate::observations::{ObservationTable, Observations};

use super::{
    DecodeError, EncodeError, EscapeSet, Kind, Parsed, at_line, checked_line, escape, field,
    number, object_lines, parse_metadata_path, parse_time, unescape, validate_time, write_path,
    write_time,
};

const HEADER: &str = "dirt-observations 1";

/// Emits the canonical v1 capture observations.
///
/// # Errors
///
/// Returns an error if a birth time has an invalid nanosecond offset.
pub fn encode_observations(observations: &Observations) -> Result<String, EncodeError> {
    let mut out = format!("{HEADER}\n");
    for (section, row, table) in [
        ("users", "user", &observations.users),
        ("groups", "group", &observations.groups),
    ] {
        if let Some(entries) = write_section(&mut out, section, table) {
            for (id, name) in entries {
                let _ = write!(out, "{row} {id} name=");
                escape(&mut out, name, EscapeSet::NameOrKey);
                out.push('\n');
            }
        }
    }
    if let Some(entries) = write_section(&mut out, "birth-times", &observations.birth_times) {
        for (path, &time) in entries {
            validate_time(time)?;
            out.push_str("birth ");
            write_path(&mut out, path);
            out.push(' ');
            write_time(&mut out, time);
            out.push('\n');
        }
    }
    Ok(out)
}

fn write_section<'a, K, V>(
    out: &mut String,
    section: &str,
    table: &'a ObservationTable<K, V>,
) -> Option<&'a BTreeMap<K, V>> {
    match table {
        ObservationTable::Unsupported => {
            let _ = writeln!(out, "{section} unsupported");
            None
        }
        ObservationTable::Supported(entries) => {
            let _ = writeln!(out, "{section} supported");
            Some(entries)
        }
    }
}

/// Reads canonical v1 capture observations.
///
/// # Errors
///
/// Returns the offending line and reason for invalid or noncanonical text.
pub fn decode_observations(text: &str) -> Result<Observations, DecodeError> {
    let mut lines = object_lines(text, HEADER)?.zip(2..).peekable();
    let end = text.lines().count() + 1;
    let users = read_section(
        &mut lines,
        end,
        "users ",
        "user ",
        Kind::ObservationIdOrder,
        name,
    )?;
    let groups = read_section(
        &mut lines,
        end,
        "groups ",
        "group ",
        Kind::ObservationIdOrder,
        name,
    )?;
    let birth_times = read_section(
        &mut lines,
        end,
        "birth-times ",
        "birth ",
        Kind::EntryOrder,
        |path, time| Ok((parse_metadata_path(path)?, parse_time(time)?)),
    )?;
    if let Some((line, index)) = lines.next() {
        return at_line(index, checked_line(Some(line)).and(Err(Kind::Field)));
    }
    Ok(Observations {
        users,
        groups,
        birth_times,
    })
}

fn name(id: &str, value: &str) -> Parsed<(u32, Vec<u8>)> {
    let token = value.strip_prefix("name=").ok_or(Kind::Field)?;
    Ok((number(id)?, unescape(token, EscapeSet::NameOrKey)?))
}

fn read_section<'a, K: Ord, V>(
    lines: &mut Peekable<impl Iterator<Item = (&'a str, usize)>>,
    end: usize,
    section: &str,
    row: &str,
    order_error: Kind,
    parse: impl Fn(&str, &str) -> Parsed<(K, V)>,
) -> Result<ObservationTable<K, V>, DecodeError> {
    let (line, index) = lines
        .next()
        .map_or((None, end), |(line, index)| (Some(line), index));
    let supported = at_line(
        index,
        field(line, section).and_then(|status| match status {
            "supported" => Ok(true),
            "unsupported" => Ok(false),
            _ => Err(Kind::Field),
        }),
    )?;
    let mut entries = BTreeMap::new();
    while let Some((line, index)) = lines.next_if(|(line, _)| line.starts_with(row)) {
        at_line(index, checked_line(Some(line)))?;
        if !supported {
            return at_line(index, Err(Kind::Field));
        }
        let (key, value) = at_line(
            index,
            line.strip_prefix(row)
                .and_then(|content| content.split_once(' '))
                .ok_or(Kind::Field),
        )?;
        let (key, value) = at_line(index, parse(key, value))?;
        if entries
            .last_key_value()
            .is_some_and(|(previous, _)| previous >= &key)
        {
            return at_line(index, Err(order_error));
        }
        entries.insert(key, value);
    }
    if supported {
        Ok(ObservationTable::Supported(entries))
    } else {
        Ok(ObservationTable::Unsupported)
    }
}
