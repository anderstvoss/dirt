//! Domain-separated digests for canonical v1 state, capture records and observations.

use crate::{
    digest::{
        CONTENT_TREE_V1_PREFIX, ContentTreeDigest, DigestValue, FULL_STATE_V1_PREFIX,
        FullStateDigest, OBSERVATIONS_V1_PREFIX, ObservationsDigest, RECORD_V1_PREFIX,
        RecordDigest,
    },
    encoding::{
        EncodeError, encode_content_tree, encode_manifest, encode_observations, encode_record,
    },
    graph::CaptureRecord,
    hash::HashAlgorithm,
    manifest::Manifest,
    observations::Observations,
};

/// Hashes the canonical v1 manifest with entry metadata omitted.
///
/// # Errors
///
/// Returns the same error as [`encode_manifest`] if the manifest is outside v1.
pub fn content_tree_digest(
    manifest: &Manifest,
    algorithm: HashAlgorithm,
) -> Result<ContentTreeDigest, EncodeError> {
    let encoded = encode_content_tree(manifest)?;
    Ok(ContentTreeDigest(hash(
        algorithm,
        CONTENT_TREE_V1_PREFIX,
        &encoded,
    )))
}

/// Hashes the complete canonical v1 manifest.
///
/// # Errors
///
/// Returns the same error as [`encode_manifest`] if the manifest is outside v1.
pub fn full_state_digest(
    manifest: &Manifest,
    algorithm: HashAlgorithm,
) -> Result<FullStateDigest, EncodeError> {
    let encoded = encode_manifest(manifest)?;
    Ok(FullStateDigest(hash(
        algorithm,
        FULL_STATE_V1_PREFIX,
        &encoded,
    )))
}

/// Hashes the canonical v1 record, including its state and optional observations digests.
///
/// # Errors
///
/// Returns the same error as [`encode_record`] if the record is outside v1.
pub fn record_digest(
    record: &CaptureRecord,
    algorithm: HashAlgorithm,
) -> Result<RecordDigest, EncodeError> {
    let encoded = encode_record(record)?;
    Ok(RecordDigest(hash(algorithm, RECORD_V1_PREFIX, &encoded)))
}

/// Hashes the canonical v1 capture observations.
///
/// # Errors
///
/// Returns the same error as [`encode_observations`] for an unrepresentable value.
pub fn observations_digest(
    observations: &Observations,
    algorithm: HashAlgorithm,
) -> Result<ObservationsDigest, EncodeError> {
    let encoded = encode_observations(observations)?;
    Ok(ObservationsDigest(hash(
        algorithm,
        OBSERVATIONS_V1_PREFIX,
        &encoded,
    )))
}

fn hash(algorithm: HashAlgorithm, prefix: &[u8], encoded: &str) -> DigestValue {
    let mut hasher = algorithm.hasher(1);
    hasher.update(prefix);
    hasher.update(encoded.as_bytes());
    hasher.finalize()
}

#[cfg(test)]
mod tests;
