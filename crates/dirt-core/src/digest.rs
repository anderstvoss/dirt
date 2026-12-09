//! Digest values for three separate domains.

/// A digest supplied by the caller. Algorithms and schema versions are opaque here.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct DigestValue {
    pub algorithm: String,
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
    fn digest_equality_includes_algorithm_version_and_bytes() {
        let digest = |algorithm: &str, schema_version, byte| {
            FullStateDigest(DigestValue {
                algorithm: algorithm.into(),
                schema_version,
                bytes: vec![byte],
            })
        };
        let original = digest("fixture", 1, 7);
        assert_eq!(original, digest("fixture", 1, 7));
        assert_ne!(original, digest("other", 1, 7));
        assert_ne!(original, digest("fixture", 2, 7));
        assert_ne!(original, digest("fixture", 1, 8));
    }
}
