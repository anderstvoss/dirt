//! Typed digest values for file bytes and structured objects.

use std::fmt;

use crate::{encoding::digest_parts, hash::HashAlgorithm};

/// Domain prefix and LF separator for the metadata-free canonical v1 manifest.
pub const CONTENT_TREE_V1_PREFIX: &[u8] = b"dirt/content-tree/v1\n";

/// Domain prefix and LF separator for the complete canonical v1 manifest.
pub const FULL_STATE_V1_PREFIX: &[u8] = b"dirt/full-state/v1\n";

/// Domain prefix and LF separator for the canonical v1 capture record.
pub const RECORD_V1_PREFIX: &[u8] = b"dirt/record/v1\n";

/// Domain prefix and LF separator for canonical v1 capture observations.
pub const OBSERVATIONS_V1_PREFIX: &[u8] = b"dirt/observations/v1\n";

/// Domain prefix and LF separator for canonical v1 capture provenance.
pub const PROVENANCE_V1_PREFIX: &[u8] = b"dirt/provenance/v1\n";

/// An algorithm-tagged digest with a caller-selected schema version.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct DigestValue {
    pub algorithm: HashAlgorithm,
    pub schema_version: u32,
    pub bytes: Vec<u8>,
}

impl fmt::Display for DigestValue {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match digest_parts(self) {
            Ok((tag, hex)) => write!(out, "{tag}:{hex}"),
            Err(_) => write!(
                out,
                "<invalid {} digest: {} bytes, schema {}>",
                self.algorithm.tag(),
                self.bytes.len(),
                self.schema_version
            ),
        }
    }
}

macro_rules! digest_type {
    ($name:ident, $description:literal) => {
        #[doc = $description]
        #[derive(Clone, Debug, Eq, Hash, PartialEq)]
        pub struct $name(pub DigestValue);

        impl fmt::Display for $name {
            fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
                fmt::Display::fmt(&self.0, out)
            }
        }
    };
}

digest_type!(
    ContentDigest,
    "Digest of primary file bytes or a supplemental byte stream."
);
digest_type!(
    ContentTreeDigest,
    "Digest of entry paths, kinds and content identities."
);
digest_type!(
    FullStateDigest,
    "Digest of the content tree and defined filesystem metadata."
);
digest_type!(RecordDigest, "Digest of a canonical capture record.");
digest_type!(
    ObservationsDigest,
    "Digest of canonical capture observations."
);

digest_type!(ProvenanceDigest, "Digest of canonical capture provenance.");

#[cfg(test)]
mod tests {
    use super::*;

    const TAGGED: &str = concat!(
        "sha256:",
        "000aabff000aabff000aabff000aabff",
        "000aabff000aabff000aabff000aabff"
    );

    fn digest_value() -> DigestValue {
        DigestValue {
            algorithm: HashAlgorithm::Sha256,
            schema_version: 1,
            bytes: [0, 10, 171, 255].repeat(8),
        }
    }

    #[test]
    fn displays_content_digest() {
        assert_eq!(ContentDigest(digest_value()).to_string(), TAGGED);
    }

    #[test]
    fn displays_content_tree_digest() {
        assert_eq!(ContentTreeDigest(digest_value()).to_string(), TAGGED);
    }

    #[test]
    fn displays_full_state_digest() {
        assert_eq!(FullStateDigest(digest_value()).to_string(), TAGGED);
    }

    #[test]
    fn displays_record_digest() {
        assert_eq!(RecordDigest(digest_value()).to_string(), TAGGED);
    }

    #[test]
    fn displays_observations_digest() {
        assert_eq!(ObservationsDigest(digest_value()).to_string(), TAGGED);
    }

    #[test]
    fn marks_invalid_digest_lengths_and_schema_versions() {
        let mut value = digest_value();
        value.schema_version = 2;
        assert_eq!(
            value.to_string(),
            "<invalid sha256 digest: 32 bytes, schema 2>"
        );
        value.schema_version = 1;
        value.bytes.truncate(3);
        assert_eq!(
            value.to_string(),
            "<invalid sha256 digest: 3 bytes, schema 1>"
        );
    }

    #[test]
    fn v1_domain_prefixes_include_the_lf_separator() {
        assert_eq!(CONTENT_TREE_V1_PREFIX, b"dirt/content-tree/v1\n");
        assert_eq!(FULL_STATE_V1_PREFIX, b"dirt/full-state/v1\n");
        assert_eq!(RECORD_V1_PREFIX, b"dirt/record/v1\n");
        assert_eq!(OBSERVATIONS_V1_PREFIX, b"dirt/observations/v1\n");
    }

    #[test]
    fn digest_equality_includes_version_and_bytes() {
        let digest = |schema_version, byte| {
            FullStateDigest(DigestValue {
                algorithm: HashAlgorithm::Sha256,
                schema_version,
                bytes: vec![byte],
            })
        };
        let original = digest(1, 7);
        assert_eq!(original, digest(1, 7));
        assert_ne!(original, digest(2, 7));
        assert_ne!(original, digest(1, 8));
    }
}
