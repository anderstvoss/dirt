use std::collections::BTreeSet;

use crate::provenance::{Consistency, DeclaredLimit, NotificationLimit, Provenance, Provider};

use super::{
    DecodeError, EncodeError, Kind, Parsed, at_line, checked_line, field, number, object_lines,
    parse_path, parse_time, validate_time, write_path, write_time,
};

const HEADER: &str = "dirt-provenance 1";

/// Writes canonical v1 provenance.
///
/// # Errors
/// Returns an error for an invalid timestamp offset.
pub fn encode_provenance(value: &Provenance) -> Result<String, EncodeError> {
    validate_time(value.started)?;
    validate_time(value.finished)?;
    let provider = match value.provider {
        Provider::LinuxLive => "linux-live",
    };
    let consistency = match value.consistency {
        Consistency::LiveMutationDetected => "live-mutation-detected",
        Consistency::FilesystemSnapshot => "filesystem-snapshot",
    };
    let mut out = format!(
        "{HEADER}\nprovider {provider}\nconsistency {consistency}\nattempts {}\nstarted ",
        value.attempts,
    );
    write_time(&mut out, value.started);
    out.push_str("\nfinished ");
    write_time(&mut out, value.finished);
    out.push('\n');
    for path in &value.exclusions {
        if path.is_root() {
            return Err(EncodeError::RootPath);
        }
        out.push_str("exclude ");
        write_path(&mut out, path);
        out.push('\n');
    }
    for limit in &value.limits {
        out.push_str("limit ");
        let token = match limit {
            DeclaredLimit::BirthTimesUnavailable => "birth-times-unavailable",
            DeclaredLimit::ChangeNotificationUnavailable(reason) => match reason {
                NotificationLimit::NoSpace => "change-notification-unavailable enospc",
                NotificationLimit::FileLimit => "change-notification-unavailable emfile",
                NotificationLimit::NoMemory => "change-notification-unavailable enomem",
            },
            DeclaredLimit::LiveDetectionGaps => "live-detection-gaps",
            DeclaredLimit::OwnerNamesUnavailable => "owner-names-unavailable",
            DeclaredLimit::SparseExtentLayout => "sparse-extent-layout",
            DeclaredLimit::TrustedXattrsMayBeHidden => "trusted-xattrs-may-be-hidden",
            DeclaredLimit::UnsavedApplicationState => "unsaved-application-state",
            DeclaredLimit::XattrsUnsupported(path) | DeclaredLimit::SocketSkipped(path) => {
                out.push_str(if matches!(limit, DeclaredLimit::SocketSkipped(_)) {
                    "socket-skipped "
                } else {
                    "xattrs-unsupported "
                });
                if path.is_root() {
                    return Err(EncodeError::RootPath);
                }
                write_path(&mut out, path);
                out.push('\n');
                continue;
            }
        };
        out.push_str(token);
        out.push('\n');
    }
    Ok(out)
}

/// Reads a canonical v1 provenance section.
///
/// # Errors
/// Returns the offending line and reason for invalid or noncanonical text.
pub fn decode_provenance(text: &str) -> Result<Provenance, DecodeError> {
    let mut lines = object_lines(text, HEADER)?;
    let provider = at_line(
        2,
        field(lines.next(), "provider ").and_then(|token| match token {
            "linux-live" => Ok(Provider::LinuxLive),
            _ => Err(Kind::Field),
        }),
    )?;
    let consistency = at_line(
        3,
        field(lines.next(), "consistency ").and_then(|token| match token {
            "live-mutation-detected" => Ok(Consistency::LiveMutationDetected),
            "filesystem-snapshot" => Ok(Consistency::FilesystemSnapshot),
            _ => Err(Kind::Field),
        }),
    )?;
    let attempts = at_line(4, field(lines.next(), "attempts ").and_then(number))?;
    let started = at_line(5, field(lines.next(), "started ").and_then(parse_time))?;
    let finished = at_line(6, field(lines.next(), "finished ").and_then(parse_time))?;
    let mut exclusions = BTreeSet::new();
    let mut limits = BTreeSet::new();
    for (index, row) in lines.enumerate() {
        let line = index + 7;
        let row = at_line(line, checked_line(Some(row)))?;
        if let Some(token) = row.strip_prefix("exclude ").filter(|_| limits.is_empty()) {
            let path = at_line(line, parse_path(token))?;
            if exclusions.last().is_some_and(|prev| prev >= &path) {
                return at_line(line, Err(Kind::EntryOrder));
            }
            exclusions.insert(path);
        } else {
            let limit = at_line(line, field(Some(row), "limit ").and_then(parse_limit))?;
            if limits.last().is_some_and(|prev| prev >= &limit) {
                return at_line(line, Err(Kind::Field));
            }
            limits.insert(limit);
        }
    }
    Ok(Provenance {
        provider,
        consistency,
        attempts,
        started,
        finished,
        exclusions,
        limits,
    })
}

fn parse_limit(token: &str) -> Parsed<DeclaredLimit> {
    use DeclaredLimit as L;
    use NotificationLimit as N;
    Ok(match token {
        "birth-times-unavailable" => L::BirthTimesUnavailable,
        "change-notification-unavailable enospc" => L::ChangeNotificationUnavailable(N::NoSpace),
        "change-notification-unavailable emfile" => L::ChangeNotificationUnavailable(N::FileLimit),
        "change-notification-unavailable enomem" => L::ChangeNotificationUnavailable(N::NoMemory),
        "live-detection-gaps" => L::LiveDetectionGaps,
        "owner-names-unavailable" => L::OwnerNamesUnavailable,
        "sparse-extent-layout" => L::SparseExtentLayout,
        "trusted-xattrs-may-be-hidden" => L::TrustedXattrsMayBeHidden,
        "unsaved-application-state" => L::UnsavedApplicationState,
        _ if let Some(path) = token.strip_prefix("socket-skipped ") => {
            L::SocketSkipped(parse_path(path)?)
        }
        _ => L::XattrsUnsupported(parse_path(
            token
                .strip_prefix("xattrs-unsupported ")
                .ok_or(Kind::Field)?,
        )?),
    })
}
