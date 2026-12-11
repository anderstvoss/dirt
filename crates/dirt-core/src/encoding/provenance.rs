use std::{collections::BTreeSet, fmt::Write as _};

use crate::provenance::{
    Consistency, NotificationLimit, Provenance, ProvenanceLimit, ProviderKind,
};

use super::{
    DecodeError, EncodeError, Kind, Parsed, at_line, checked_line, field, number, object_lines,
    parse_path, parse_time, validate_time, write_path, write_time,
};

const HEADER: &str = "dirt-provenance 1";

macro_rules! tokens {
    ($print:ident, $parse:ident, $ty:ident, {$($variant:ident => $token:literal),+ $(,)?}) => {
        fn $print(value: $ty) -> &'static str {
            match value { $($ty::$variant => $token),+ }
        }
        fn $parse(token: &str) -> Parsed<$ty> {
            match token { $($token => Ok($ty::$variant)),+, _ => Err(Kind::Field) }
        }
    };
}

tokens!(provider_token, provider, ProviderKind, { LinuxLive => "linux-live" });
tokens!(consistency_token, consistency, Consistency, {
    LiveMutationDetected => "live-mutation-detected",
    FilesystemSnapshot => "filesystem-snapshot",
});
tokens!(notification_token, notification, NotificationLimit, {
    NoSpace => "enospc",
    FileLimit => "emfile",
    NoMemory => "enomem",
});

/// Encodes canonical capture provenance.
/// # Errors
/// Returns an error when a timestamp has an invalid nanosecond offset.
pub fn encode_provenance(value: &Provenance) -> Result<String, EncodeError> {
    validate_time(value.started)?;
    validate_time(value.finished)?;
    let mut out = format!(
        "{HEADER}\nprovider {}\nconsistency {}\nattempts {}\nstarted ",
        provider_token(value.provider),
        consistency_token(value.consistency),
        value.attempts
    );
    write_time(&mut out, value.started);
    out.push_str("\nfinished ");
    write_time(&mut out, value.finished);
    out.push('\n');
    for path in &value.exclusions {
        out.push_str("exclude ");
        write_path(&mut out, path);
        out.push('\n');
    }
    for limit in &value.limits {
        out.push_str("limit ");
        match limit {
            ProvenanceLimit::BirthTimesUnavailable => out.push_str("birth-times-unavailable"),
            ProvenanceLimit::ChangeNotificationUnavailable(reason) => {
                let _ = write!(
                    out,
                    "change-notification-unavailable {}",
                    notification_token(*reason)
                );
            }
            ProvenanceLimit::LiveDetectionGaps => out.push_str("live-detection-gaps"),
            ProvenanceLimit::OwnerNamesUnavailable => out.push_str("owner-names-unavailable"),
            ProvenanceLimit::SparseExtentLayout => out.push_str("sparse-extent-layout"),
            ProvenanceLimit::TrustedXattrsMayBeHidden => {
                out.push_str("trusted-xattrs-may-be-hidden");
            }
            ProvenanceLimit::UnsavedApplicationState => out.push_str("unsaved-application-state"),
            ProvenanceLimit::XattrsUnsupported(path) => {
                out.push_str("xattrs-unsupported ");
                write_path(&mut out, path);
            }
        }
        out.push('\n');
    }
    Ok(out)
}

fn parse_limit(line: &str) -> Parsed<ProvenanceLimit> {
    use ProvenanceLimit as Limit;
    Ok(match line {
        "birth-times-unavailable" => Limit::BirthTimesUnavailable,
        "live-detection-gaps" => Limit::LiveDetectionGaps,
        "owner-names-unavailable" => Limit::OwnerNamesUnavailable,
        "sparse-extent-layout" => Limit::SparseExtentLayout,
        "trusted-xattrs-may-be-hidden" => Limit::TrustedXattrsMayBeHidden,
        "unsaved-application-state" => Limit::UnsavedApplicationState,
        _ => match line.split_once(' ') {
            Some(("change-notification-unavailable", value)) => {
                Limit::ChangeNotificationUnavailable(notification(value)?)
            }
            Some(("xattrs-unsupported", value)) => Limit::XattrsUnsupported(parse_path(value)?),
            _ => return Err(Kind::Field),
        },
    })
}

/// Reads canonical capture provenance.
/// # Errors
/// Returns the offending line and reason for malformed or noncanonical text.
pub fn decode_provenance(text: &str) -> Result<Provenance, DecodeError> {
    let mut lines = object_lines(text, HEADER)?;
    let provider = at_line(2, field(lines.next(), "provider ").and_then(provider))?;
    let consistency = at_line(3, field(lines.next(), "consistency ").and_then(consistency))?;
    let attempts = at_line(4, field(lines.next(), "attempts ").and_then(number))?;
    let started = at_line(5, field(lines.next(), "started ").and_then(parse_time))?;
    let finished = at_line(6, field(lines.next(), "finished ").and_then(parse_time))?;
    let mut exclusions = BTreeSet::new();
    let mut limits = BTreeSet::new();
    for (line, index) in lines.zip(7..) {
        if limits.is_empty() && line.starts_with("exclude ") {
            let path = at_line(index, field(Some(line), "exclude ").and_then(parse_path))?;
            if exclusions.last().is_some_and(|previous| previous >= &path) {
                return at_line(index, Err(Kind::EntryOrder));
            }
            exclusions.insert(path);
        } else {
            let limit = at_line(
                index,
                checked_line(Some(line))
                    .and_then(|line| parse_limit(line.strip_prefix("limit ").ok_or(Kind::Field)?)),
            )?;
            if limits.last().is_some_and(|previous| previous >= &limit) {
                return at_line(index, Err(Kind::Field));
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

#[cfg(test)]
mod tests {
    use super::*;

    const VECTOR: &str = include_str!("../../../../docs/spec/vectors/provenance.txt");

    #[test]
    fn rejects_unknown_noncanonical_and_out_of_order_rows() {
        for (original, replacement) in [
            ("dirt-provenance 1", "dirt-provenance 2"),
            ("linux-live", "local-live"),
            ("live-mutation-detected", "atomic"),
            ("attempts 2", "attempts 0"),
            ("attempts 2", "attempts 02"),
            ("finished 3.456789012", "finished 3.456"),
            ("finished 3.456789012", "host fixture"),
            ("exclude a/%FF%20cache", "exclude /absolute"),
            ("exclude a/%FF%20cache", "exclude a/%ff%20cache"),
            ("exclude a-b", "exclude a/%FF%20cache"),
            ("exclude a-b", "exclude a"),
            ("unavailable enospc", "unavailable eacces"),
            ("limit live-detection-gaps", "limit unknown"),
            ("limit live-detection-gaps", "limit sparse-extent-layout"),
            ("limit live-detection-gaps", "exclude dir"),
            ("d/raw%FF", "/absolute"),
        ] {
            assert!(
                decode_provenance(&VECTOR.replace(original, replacement)).is_err(),
                "{replacement}"
            );
        }
    }

    #[test]
    fn record_references_provenance_once_after_observations() {
        use crate::{encoding::decode_record, hash::HashAlgorithm, state::provenance_digest};
        let expected =
            provenance_digest(&decode_provenance(VECTOR).unwrap(), HashAlgorithm::Sha256).unwrap();
        let both = include_str!("../../../../docs/spec/vectors/record-with-provenance.txt");
        let only = include_str!("../../../../docs/spec/vectors/record-provenance-only.txt");
        assert_eq!(decode_record(both).unwrap().provenance(), Some(&expected));
        assert_eq!(decode_record(only).unwrap().provenance(), Some(&expected));
        let mut lines: Vec<_> = both.lines().collect();
        lines.swap(6, 7);
        assert!(decode_record(&(lines.join("\n") + "\n")).is_err());
        assert!(decode_record(&format!("{both}provenance {expected}\n")).is_err());
    }
}
