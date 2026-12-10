//! Typed UUIDs with caller-supplied generation inputs.

use std::{fmt, str::FromStr};

/// The input is not in the hyphenated UUID text form.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InvalidUuid;

impl fmt::Display for InvalidUuid {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("expected a hyphenated UUID")
    }
}

impl std::error::Error for InvalidUuid {}

fn parse_uuid(text: &str) -> Result<[u8; 16], InvalidUuid> {
    let text = text.as_bytes();
    if text.len() != 36 {
        return Err(InvalidUuid);
    }
    let mut bytes = [0; 16];
    let mut digit = 0;
    for (index, &byte) in text.iter().enumerate() {
        if matches!(index, 8 | 13 | 18 | 23) {
            if byte != b'-' {
                return Err(InvalidUuid);
            }
            continue;
        }
        let value = match byte {
            b'0'..=b'9' => byte - b'0',
            b'a'..=b'f' => byte - b'a' + 10,
            b'A'..=b'F' => byte - b'A' + 10,
            _ => return Err(InvalidUuid),
        };
        bytes[digit / 2] = (bytes[digit / 2] << 4) | value;
        digit += 1;
    }
    Ok(bytes)
}

macro_rules! uuid_id {
    ($($id:ident),+ $(,)?) => {$(
        #[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
        pub struct $id([u8; 16]);

        impl $id {
            /// Wraps an existing UUID supplied by the caller.
            pub const fn from_bytes(bytes: [u8; 16]) -> Self {
                Self(bytes)
            }
        }

        impl FromStr for $id {
            type Err = InvalidUuid;

            fn from_str(text: &str) -> Result<Self, Self::Err> {
                parse_uuid(text).map(Self)
            }
        }

        impl fmt::Display for $id {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                for (index, byte) in self.0.iter().enumerate() {
                    if matches!(index, 4 | 6 | 8 | 10) {
                        formatter.write_str("-")?;
                    }
                    write!(formatter, "{byte:02x}")?;
                }
                Ok(())
            }
        }
    )+};
}

uuid_id!(DatasetId, CaptureId, RepositoryId, InstanceId, WorkspaceId);

fn with_version(mut bytes: [u8; 16], version: u8) -> [u8; 16] {
    bytes[6] = (bytes[6] & 0x0f) | (version << 4);
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    bytes
}

impl DatasetId {
    /// Builds a UUID v4 from caller-supplied random bytes.
    #[must_use]
    pub fn from_random_bytes(random: [u8; 16]) -> Self {
        Self(with_version(random, 4))
    }
}

impl RepositoryId {
    /// Builds a UUID v4 from caller-supplied random bytes.
    #[must_use]
    pub fn from_random_bytes(random: [u8; 16]) -> Self {
        Self(with_version(random, 4))
    }
}

impl CaptureId {
    /// Builds a UUID v7 from a caller-supplied Unix timestamp and random bytes.
    /// The timestamp is a hint. The catalog derives ancestry from parent IDs.
    ///
    /// # Errors
    ///
    /// Returns an error if the timestamp cannot fit in 48 bits.
    pub fn from_timestamp_and_random(
        unix_ms: u64,
        random: [u8; 10],
    ) -> Result<Self, TimestampOutOfRange> {
        if unix_ms >= 1 << 48 {
            return Err(TimestampOutOfRange);
        }
        let mut bytes = [0; 16];
        bytes[..6].copy_from_slice(&unix_ms.to_be_bytes()[2..]);
        bytes[6..].copy_from_slice(&random);
        Ok(Self(with_version(bytes, 7)))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TimestampOutOfRange;

impl fmt::Display for TimestampOutOfRange {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("UUIDv7 timestamp exceeds 48 bits")
    }
}

impl std::error::Error for TimestampOutOfRange {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc_9562_generation_vectors() {
        let random = 0x9191_08f7_52d1_3320_5bac_f847_db41_48a8_u128.to_be_bytes();
        let v4 = "919108f7-52d1-4320-9bac-f847db4148a8";
        assert_eq!(DatasetId::from_random_bytes(random).to_string(), v4);
        assert_eq!(RepositoryId::from_random_bytes(random).to_string(), v4);

        let random = [0x0c, 0xc3, 0x18, 0xc4, 0xdc, 0x0c, 0x0c, 0x07, 0x39, 0x8f];
        let capture = CaptureId::from_timestamp_and_random(0x017f_22e2_79b0, random).unwrap();
        assert_eq!(capture.to_string(), "017f22e2-79b0-7cc3-98c4-dc0c0c07398f");
        assert!(CaptureId::from_timestamp_and_random((1 << 48) - 1, random).is_ok());
        assert_eq!(
            CaptureId::from_timestamp_and_random(1 << 48, random),
            Err(TimestampOutOfRange)
        );
    }

    #[test]
    fn canonical_text_round_trips_for_each_id() {
        fn check<T: FromStr + fmt::Display + Eq + std::hash::Hash>() {
            let lower = "919108f7-52d1-4320-9bac-f847db4148a8";
            let upper = lower.to_ascii_uppercase();
            let id: T = upper.parse().ok().unwrap();
            assert_eq!(id.to_string(), lower);
            assert!(std::collections::HashSet::from([id]).contains(&lower.parse().ok().unwrap()));
        }
        check::<DatasetId>();
        check::<CaptureId>();
        check::<RepositoryId>();
        check::<InstanceId>();
        check::<WorkspaceId>();
    }

    #[test]
    fn malformed_uuid_text_is_rejected() {
        for text in [
            "919108f752d143209bacf847db4148a8",
            "919108f7_52d1-4320-9bac-f847db4148a8",
            "919108f7-52d1-4320-9bac-f847db4148ag",
            "919108f7-52d1-4320-9bac-f847db4148é",
        ] {
            assert_eq!(text.parse::<DatasetId>(), Err(InvalidUuid));
        }
    }
}
