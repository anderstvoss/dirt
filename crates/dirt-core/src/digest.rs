//! Digest values for three separate domains.

use crate::hash::HashAlgorithm;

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

#[cfg(test)]
mod tests {
    use super::*;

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
