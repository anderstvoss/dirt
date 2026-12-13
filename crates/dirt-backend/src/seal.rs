use std::{collections::BTreeMap, fmt, fmt::Write as _, str::FromStr};

use dirt_capture::PayloadSpool;
use dirt_core::{
    capture::validate_capture,
    digest::{ContentDigest, DigestValue},
    encoding::{decode_digest, encode_record},
    graph::CaptureRecord,
    hash::HashAlgorithm,
    identity::CaptureId,
    manifest::EntryKind,
    part::Part,
    state::record_digest,
};

use crate::{BackendError, ErrorKind, Result};

const HASH: HashAlgorithm = HashAlgorithm::Sha256;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SealDigest(DigestValue);

impl fmt::Display for SealDigest {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(out)
    }
}

impl FromStr for SealDigest {
    type Err = dirt_core::encoding::DecodeErrorKind;

    fn from_str(text: &str) -> std::result::Result<Self, Self::Err> {
        decode_digest(text).map(Self)
    }
}

fn integrity(id: CaptureId) -> BackendError {
    BackendError::new(
        ErrorKind::Integrity,
        format!("capture {id} disagrees with its seal"),
    )
}

/// Canonical description of the record, its bundles and each distinct payload.
/// The bundles and payload bytes are retained separately.
pub struct CaptureSeal {
    bytes: Vec<u8>,
    payloads: BTreeMap<String, (ContentDigest, u64)>,
}

impl CaptureSeal {
    /// Computes the seal of a validated logical object set.
    ///
    /// # Errors
    /// Rejects inconsistent objects or canonical encoding failures.
    pub fn new(record: &CaptureRecord, filesystem: &Part, capture: Option<&Part>) -> Result<Self> {
        let id = record.id();
        let metadata = validate_capture(record, filesystem, capture)
            .map_err(|error| integrity(id).with_source(error))?;
        let mut payloads = BTreeMap::new();
        let empty = HASH.hasher(1).finalize();
        for entry in metadata.manifest.entries() {
            if let EntryKind::RegularFile { digest, size } = &entry.kind {
                if *size == 0 && digest.0 != empty {
                    return Err(integrity(id));
                }
                let item = (digest.clone(), *size);
                if let Some(previous) = payloads.insert(digest.to_string(), item)
                    && previous.1 != *size
                {
                    return Err(integrity(id));
                }
            }
        }
        let digest = record_digest(record, HASH).map_err(|e| integrity(id).with_source(e))?;
        let record = encode_record(record).map_err(|e| integrity(id).with_source(e))?;
        let capture = capture.map_or_else(|| "-".into(), |part| part.digest(HASH).to_string());
        let mut header = format!(
            "dirt-seal 1\nid {id}\nrecord {digest} {}\nfilesystem {}\ncapture {capture}\npayloads {}\n",
            record.len(),
            filesystem.digest(HASH),
            payloads.len(),
        );
        for (digest, (_, size)) in &payloads {
            let _ = writeln!(header, "{digest} {size}");
        }
        let mut bytes = header.into_bytes();
        bytes.extend_from_slice(record.as_bytes());
        Ok(Self { bytes, payloads })
    }

    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    #[must_use]
    pub fn digest(&self) -> SealDigest {
        let mut hasher = HASH.hasher(1);
        hasher.update(b"dirt/seal/v1\n");
        hasher.update(&self.bytes);
        SealDigest(hasher.finalize())
    }

    /// Verifies the sealed payload sizes and digests. An empty file requires
    /// no physical blob in the level-2 layout.
    ///
    /// # Errors
    /// Returns an integrity error for a missing or mismatching payload.
    pub fn verify_payloads(&self, id: CaptureId, spool: &PayloadSpool) -> Result<()> {
        for (digest, size) in self.payloads.values() {
            if *size != 0 {
                spool
                    .verify(digest, *size)
                    .map_err(|e| integrity(id).with_source(e))?;
            }
        }
        Ok(())
    }
}

/// Publication objects bound to the coordinator's durable seal digest.
pub struct SealedCapture {
    pub record: CaptureRecord,
    pub filesystem: Part,
    pub capture: Option<Part>,
    pub spool: PayloadSpool,
    pub expected: SealDigest,
}

impl SealedCapture {
    /// Checks the exact input before any adapter makes native changes.
    ///
    /// # Errors
    /// Returns an integrity error if any object disagrees with the seal.
    pub fn verify(&self) -> Result<()> {
        let seal = CaptureSeal::new(&self.record, &self.filesystem, self.capture.as_ref())?;
        if seal.digest() != self.expected {
            return Err(integrity(self.record.id()));
        }
        seal.verify_payloads(self.record.id(), &self.spool)
    }
}

#[cfg(test)]
mod tests {
    use dirt_core::{
        encoding::decode_manifest, identity::DatasetId, manifest::Timestamp,
        state::full_state_digest,
    };

    use super::*;

    #[test]
    fn an_empty_payload_must_have_the_empty_digest() {
        for (digest, valid) in [
            (HASH.hasher(1).finalize().to_string(), true),
            (format!("sha256:{}", "0".repeat(64)), false),
        ] {
            let manifest =
                decode_manifest(&format!("dirt-manifest 1\nfile f 0 {digest}\n")).unwrap();
            let filesystem = Part::filesystem(&manifest, None).unwrap();
            let record = CaptureRecord::try_new(
                CaptureId::from_random_bytes([1; 16]),
                DatasetId::from_random_bytes([2; 16]),
                Timestamp {
                    seconds: 1,
                    nanoseconds: 0,
                },
                Vec::new(),
                full_state_digest(&manifest, HASH).unwrap(),
                filesystem.digest(HASH),
            )
            .unwrap();
            if valid {
                let seal = CaptureSeal::new(&record, &filesystem, None).unwrap();
                assert_eq!(seal.payloads[&digest].1, 0);
            } else {
                assert!(
                    matches!(CaptureSeal::new(&record, &filesystem, None), Err(error) if error.kind == ErrorKind::Integrity)
                );
            }
        }
    }
}
