//! Logical metadata parts and their two storage representations.

use std::{collections::BTreeMap, fmt, str};

use crate::{
    digest::{PartDigest, SectionDigest},
    encoding::{EncodeError, encode_manifest, encode_observations, encode_provenance},
    hash::HashAlgorithm,
    manifest::Manifest,
    observations::Observations,
    provenance::Provenance,
};

const HEADER: &[u8] = b"dirt-bundle 1\n";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PartKind {
    Filesystem,
    Capture,
}

impl PartKind {
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Filesystem => "filesystem",
            Self::Capture => "capture",
        }
    }

    fn knows(self, name: &str) -> bool {
        match self {
            Self::Filesystem => matches!(name, "entries" | "observations"),
            Self::Capture => name == "provenance",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PartError {
    Name(String),
    Text(String),
    Duplicate(String),
    Order,
    Frame,
    UnknownCritical(String),
    WrongPart(String),
    MissingEntries,
    EmptyCapture,
    Encoding(EncodeError),
}

impl fmt::Display for PartError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Name(name) => write!(out, "invalid section name {name:?}"),
            Self::Text(name) => write!(out, "invalid section text for {name}"),
            Self::Duplicate(name) => write!(out, "duplicate section {name}"),
            Self::Order => out.write_str("bundle sections are out of order"),
            Self::Frame => out.write_str("invalid bundle framing"),
            Self::UnknownCritical(name) => write!(out, "unknown critical section {name}"),
            Self::WrongPart(name) => write!(out, "section {name} belongs to a different part"),
            Self::MissingEntries => out.write_str("filesystem part is missing entries"),
            Self::EmptyCapture => out.write_str("empty capture part must be omitted"),
            Self::Encoding(error) => error.fmt(out),
        }
    }
}

impl std::error::Error for PartError {}

impl From<EncodeError> for PartError {
    fn from(error: EncodeError) -> Self {
        Self::Encoding(error)
    }
}

fn valid_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name.as_bytes()[0].is_ascii_lowercase()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn critical(name: &str) -> bool {
    name == "entries" || name.starts_with("critical-")
}

/// Canonical sections, including uninterpreted ancillary sections.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Part {
    kind: PartKind,
    sections: BTreeMap<String, String>,
}

impl Part {
    /// Decodes piecewise sections, taking their names from the storage layer.
    ///
    /// # Errors
    /// Rejects malformed, duplicate, missing and unrecognized critical sections.
    pub fn from_sections<N: AsRef<str>, B: AsRef<[u8]>>(
        kind: PartKind,
        objects: impl IntoIterator<Item = (N, B)>,
    ) -> Result<Self, PartError> {
        let mut sections = BTreeMap::new();
        for (name, bytes) in objects {
            let name = name.as_ref();
            if !valid_name(name) {
                return Err(PartError::Name(name.into()));
            }
            if !kind.knows(name) {
                if critical(name) {
                    return Err(PartError::UnknownCritical(name.into()));
                }
                if matches!(name, "observations" | "provenance") {
                    return Err(PartError::WrongPart(name.into()));
                }
            }
            let text = str::from_utf8(bytes.as_ref())
                .ok()
                .filter(|text| {
                    text.ends_with('\n')
                        && !text.starts_with('\u{feff}')
                        && !text.chars().any(|c| c != '\n' && c.is_control())
                })
                .ok_or_else(|| PartError::Text(name.into()))?;
            if sections.insert(name.into(), text.into()).is_some() {
                return Err(PartError::Duplicate(name.into()));
            }
        }
        match kind {
            PartKind::Filesystem if !sections.contains_key("entries") => {
                return Err(PartError::MissingEntries);
            }
            PartKind::Capture if sections.is_empty() => return Err(PartError::EmptyCapture),
            _ => {}
        }
        Ok(Self { kind, sections })
    }

    /// Encodes the known filesystem sections.
    ///
    /// # Errors
    /// Returns an error if the supplied metadata is outside v1.
    pub fn filesystem(
        manifest: &Manifest,
        observations: Option<&Observations>,
    ) -> Result<Self, PartError> {
        let mut sections = vec![("entries", encode_manifest(manifest)?)];
        if let Some(observations) = observations {
            sections.push(("observations", encode_observations(observations)?));
        }
        Self::from_sections(PartKind::Filesystem, sections)
    }

    /// Encodes the known capture metadata section.
    ///
    /// # Errors
    /// Returns an error if the supplied metadata is outside v1.
    pub fn capture(provenance: &Provenance) -> Result<Self, PartError> {
        Self::from_sections(
            PartKind::Capture,
            [("provenance", encode_provenance(provenance)?)],
        )
    }

    #[must_use]
    pub fn kind(&self) -> PartKind {
        self.kind
    }

    #[must_use]
    pub fn section(&self, name: &str) -> Option<&str> {
        self.sections.get(name).map(String::as_str)
    }

    #[must_use]
    pub fn section_digest(&self, name: &str, algorithm: HashAlgorithm) -> Option<SectionDigest> {
        self.section(name)
            .map(|text| digest_section(name, text, algorithm))
    }

    #[must_use]
    pub fn digest(&self, algorithm: HashAlgorithm) -> PartDigest {
        let mut hash = algorithm.hasher(1);
        hash.update(format!("dirt/part/{}/v1\n", self.kind.name()).as_bytes());
        for (name, text) in &self.sections {
            let digest = digest_section(name, text, algorithm);
            hash.update(format!("{name} {digest}\n").as_bytes());
        }
        PartDigest(hash.finalize())
    }

    #[must_use]
    pub fn store(&self, form: PartForm) -> StoredPart {
        match form {
            PartForm::Bundle => {
                let mut bundle = HEADER.to_vec();
                for (name, body) in &self.sections {
                    bundle.extend_from_slice(format!("section {name} {}\n", body.len()).as_bytes());
                    bundle.extend_from_slice(body.as_bytes());
                    bundle.push(b'\n');
                }
                StoredPart::Bundle(bundle)
            }
            PartForm::Piecewise => StoredPart::Piecewise(
                self.sections
                    .iter()
                    .map(|(name, body)| (name.clone(), body.as_bytes().to_vec()))
                    .collect(),
            ),
        }
    }
}

fn digest_section(name: &str, text: &str, algorithm: HashAlgorithm) -> SectionDigest {
    let mut hash = algorithm.hasher(1);
    hash.update(format!("dirt/section/{name}/v1\n").as_bytes());
    hash.update(text.as_bytes());
    SectionDigest(hash.finalize())
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PartForm {
    #[default]
    Bundle,
    Piecewise,
}

/// Storage-neutral objects for a backend to read or write.
#[derive(Debug, Eq, PartialEq)]
pub enum StoredPart {
    Bundle(Vec<u8>),
    Piecewise(Vec<(String, Vec<u8>)>),
}

impl StoredPart {
    /// Reconstructs the same logical sections from either representation.
    ///
    /// # Errors
    /// Rejects malformed framing or sections.
    pub fn decode(self, kind: PartKind) -> Result<Part, PartError> {
        match self {
            Self::Bundle(bundle) => decode_bundle(kind, &bundle),
            Self::Piecewise(sections) => Part::from_sections(kind, sections),
        }
    }
}

fn decode_bundle(kind: PartKind, bundle: &[u8]) -> Result<Part, PartError> {
    let mut rest = bundle.strip_prefix(HEADER).ok_or(PartError::Frame)?;
    let mut sections = Vec::new();
    let mut previous = "";
    while !rest.is_empty() {
        let newline = rest
            .iter()
            .position(|&b| b == b'\n')
            .ok_or(PartError::Frame)?;
        let (frame, tail) = rest.split_at(newline);
        let bytes = &tail[1..];
        let frame = str::from_utf8(frame).map_err(|_| PartError::Frame)?;
        let (name, length) = frame
            .strip_prefix("section ")
            .and_then(|fields| fields.split_once(' '))
            .ok_or(PartError::Frame)?;
        if !valid_name(name) {
            return Err(PartError::Name(name.into()));
        }
        if previous >= name {
            return Err(PartError::Order);
        }
        let size: usize = length.parse().map_err(|_| PartError::Frame)?;
        if size.to_string() != length {
            return Err(PartError::Frame);
        }
        let (body, tail) = bytes.split_at_checked(size).ok_or(PartError::Frame)?;
        rest = tail.strip_prefix(b"\n").ok_or(PartError::Frame)?;
        sections.push((name, body));
        previous = name;
    }
    Part::from_sections(kind, sections)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENTRIES: &str = "dirt-manifest 1\né d\n";

    #[test]
    fn both_storage_forms_keep_utf8_and_unknown_ancillary_bytes_exact() {
        let note = "future 1\ncontent ñ\n\n";
        let part = Part::from_sections(
            PartKind::Filesystem,
            [("future", note), ("entries", ENTRIES)],
        )
        .unwrap();
        for form in [PartForm::Bundle, PartForm::Piecewise] {
            let objects = part.store(form);
            let decoded = part.store(form).decode(PartKind::Filesystem).unwrap();
            assert_eq!(decoded.section("future"), Some(note));
            assert_eq!(decoded.section("entries"), Some(ENTRIES));
            assert_eq!(decoded.store(form), objects);
            assert_eq!(decoded, part);
            assert_eq!(
                decoded.digest(HashAlgorithm::Sha256),
                part.digest(HashAlgorithm::Sha256)
            );
        }
        let without = Part::from_sections(PartKind::Filesystem, [("entries", ENTRIES)]).unwrap();
        assert_ne!(
            part.digest(HashAlgorithm::Sha256),
            without.digest(HashAlgorithm::Sha256)
        );
    }

    #[test]
    fn rejects_unknown_critical_in_both_forms() {
        let kind = PartKind::Capture;
        let name = "critical-future";
        assert_eq!(
            StoredPart::Piecewise(vec![(name.into(), b"x\n".to_vec())]).decode(kind),
            Err(PartError::UnknownCritical(name.into()))
        );
        assert_eq!(
            StoredPart::Bundle(b"dirt-bundle 1\nsection critical-future 2\nx\n\n".to_vec())
                .decode(kind),
            Err(PartError::UnknownCritical(name.into()))
        );
    }

    #[test]
    fn rejects_invalid_frames_and_section_text() {
        let prefix = b"dirt-bundle 1\nsection entries 16\ndirt-manifest 1\n\n";
        assert!(decode_bundle(PartKind::Filesystem, prefix).is_ok());
        for tail in [
            &b"section future 1\nx\n\n"[..],
            b"section future 3\nx\n\n",
            b"section future 02\nx\n\n",
            b"section future +2\nx\n\n",
            b"section future 9223372036854775808000\nx\n\n",
            b"section entries 2\nx\n\n",
            b"section earlier 2\nx\n\n",
            b"section future 2\n\xff\n\n",
            b"section future 2\n\0\n\n",
            b"section future 3\n\xc2\x80\n\n",
            b"section future 4\n\xef\xbb\xbf\n\n",
            b"section future 2\nx\n",
            b"section future 2\nx\n\n\n",
            b"section bad/name 2\nx\n\n",
            b"section Future 2\nx\n\n",
            b"junk",
        ] {
            let bytes = [prefix.as_slice(), tail].concat();
            assert!(
                decode_bundle(PartKind::Filesystem, &bytes).is_err(),
                "{tail:?}"
            );
        }
    }

    #[test]
    fn validates_part_membership_and_name_bounds() {
        let kind = PartKind::Capture;
        assert_eq!(
            Part::from_sections(kind, [] as [(&str, &str); 0]),
            Err(PartError::EmptyCapture)
        );
        assert_eq!(
            Part::from_sections(kind, [("observations", "x\n")]),
            Err(PartError::WrongPart("observations".into()))
        );
        assert!(Part::from_sections(kind, [("a".repeat(64), "x\n")]).is_ok());
        assert!(matches!(
            Part::from_sections(kind, [("a".repeat(65), "x\n")]),
            Err(PartError::Name(_))
        ));
        assert!(matches!(
            Part::from_sections(kind, [("a", "x\n"), ("a", "x\n")]),
            Err(PartError::Duplicate(_))
        ));
    }
}
