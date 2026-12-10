//! Typed digest values for file bytes and structured objects.

use crate::hash::HashAlgorithm;

/// Domain prefix and LF separator for the metadata-free canonical v1 manifest.
pub const CONTENT_TREE_V1_PREFIX: &[u8] = b"dirt/content-tree/v1\n";

/// Domain prefix and LF separator for the complete canonical v1 manifest.
pub const FULL_STATE_V1_PREFIX: &[u8] = b"dirt/full-state/v1\n";

/// Domain prefix and LF separator for the canonical v1 capture record.
pub const RECORD_V1_PREFIX: &[u8] = b"dirt/record/v1\n";

/// Domain prefix and LF separator for canonical v1 capture observations.
pub const OBSERVATIONS_V1_PREFIX: &[u8] = b"dirt/observations/v1\n";

/// An algorithm-tagged digest with a caller-selected schema version.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct DigestValue {
    pub algorithm: HashAlgorithm,
    pub schema_version: u32,
    pub bytes: Vec<u8>,
}

macro_rules! digest_type {
    ($name:ident, $description:literal) => {
        #[doc = $description]
        #[derive(Clone, Debug, Eq, Hash, PartialEq)]
        pub struct $name(pub DigestValue);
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

#[cfg(test)]
mod tests {
    use super::*;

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
