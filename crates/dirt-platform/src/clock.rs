use std::time::{SystemTime, UNIX_EPOCH};

use dirt_core::{
    digest::{FullStateDigest, PartDigest},
    graph::{CaptureRecord, CatalogError},
    identity::{CaptureId, DatasetId},
    manifest::Timestamp,
};

use crate::{PlatformError, RandomSource, new_capture_id};

/// Swappable wall clock. Returns a Unix timestamp at the available precision.
pub trait Clock {
    fn now(&self) -> Timestamp;
}

pub struct OsClock;

impl Clock for OsClock {
    fn now(&self) -> Timestamp {
        unix_timestamp(SystemTime::now())
    }
}

fn unix_timestamp(time: SystemTime) -> Timestamp {
    match time.duration_since(UNIX_EPOCH) {
        Ok(elapsed) => Timestamp {
            seconds: elapsed.as_secs().cast_signed(),
            nanoseconds: elapsed.subsec_nanos(),
        },
        Err(before_epoch) => {
            let elapsed = before_epoch.duration();
            // The unsigned magnitude of i64::MIN fits in Duration. Wrapping
            // negation recovers that signed endpoint without overflowing.
            let magnitude = elapsed.as_secs().cast_signed();
            let nanoseconds = elapsed.subsec_nanos();
            if nanoseconds == 0 {
                Timestamp {
                    seconds: magnitude.wrapping_neg(),
                    nanoseconds,
                }
            } else {
                // The bitwise complement gives -(magnitude + 1), rounding
                // down to the previous whole second without overflow.
                Timestamp {
                    seconds: !magnitude,
                    nanoseconds: 1_000_000_000 - nanoseconds,
                }
            }
        }
    }
}

/// Identity and time for a new capture, sampled before acquiring its source.
#[derive(Clone, Copy, Debug)]
pub struct CaptureStart {
    id: CaptureId,
    captured: Timestamp,
}

impl CaptureStart {
    /// Generate a v4 ID, then read the clock immediately before source acquisition.
    ///
    /// # Errors
    ///
    /// Returns an error if the random source cannot generate the ID.
    pub fn new(clock: &dyn Clock, random: &dyn RandomSource) -> Result<Self, PlatformError> {
        let id = new_capture_id(random)?;
        Ok(Self {
            id,
            captured: clock.now(),
        })
    }

    /// Reconstructs a previously recorded acquisition start.
    #[must_use]
    pub const fn recorded(id: CaptureId, captured: Timestamp) -> Self {
        Self { id, captured }
    }

    #[must_use]
    pub fn id(&self) -> CaptureId {
        self.id
    }

    #[must_use]
    pub fn captured(&self) -> Timestamp {
        self.captured
    }

    /// Build the record once the state and filesystem part digests are known.
    ///
    /// # Errors
    ///
    /// Returns an error if parent IDs repeat.
    pub fn into_record(
        self,
        dataset: DatasetId,
        parents: Vec<CaptureId>,
        state: FullStateDigest,
        filesystem: PartDigest,
    ) -> Result<CaptureRecord, CatalogError> {
        CaptureRecord::try_new(self.id, dataset, self.captured, parents, state, filesystem)
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, time::Duration};

    use dirt_core::{encoding::encode_record, hash::HashAlgorithm, state::full_state_digest};

    use super::*;

    #[test]
    fn system_time_preserves_nanoseconds_on_both_sides_of_epoch() {
        let cases = [
            // Windows SystemTime arithmetic has 100 ns ticks.
            (UNIX_EPOCH + Duration::new(1, 234_567_800), 1, 234_567_800),
            (UNIX_EPOCH, 0, 0),
            (UNIX_EPOCH - Duration::new(0, 100), -1, 999_999_900),
            (UNIX_EPOCH - Duration::new(1, 0), -1, 0),
            (UNIX_EPOCH - Duration::new(1, 234_567_800), -2, 765_432_200),
            #[cfg(target_os = "linux")]
            (UNIX_EPOCH - Duration::new(0, 1), -1, 999_999_999),
        ];
        for (time, seconds, nanoseconds) in cases {
            assert_eq!(
                unix_timestamp(time),
                Timestamp {
                    seconds,
                    nanoseconds
                }
            );
        }
    }

    struct FixedClock(Cell<Timestamp>);

    impl Clock for FixedClock {
        fn now(&self) -> Timestamp {
            self.0.get()
        }
    }

    struct FixedRandom;

    impl RandomSource for FixedRandom {
        fn fill(&self, bytes: &mut [u8]) -> Result<(), PlatformError> {
            bytes.fill(0x0c);
            Ok(())
        }
    }

    #[test]
    fn record_keeps_acquisition_start_and_random_v4_id() {
        let captured = Timestamp {
            seconds: -1,
            nanoseconds: 123_456_789,
        };
        let clock = FixedClock(Cell::new(captured));
        let start = CaptureStart::new(&clock, &FixedRandom).unwrap();
        clock.0.set(Timestamp {
            seconds: 1,
            nanoseconds: 0,
        });
        let manifest = dirt_core::manifest::ManifestBuilder::default()
            .build()
            .unwrap();
        let state = full_state_digest(&manifest, HashAlgorithm::Sha256).unwrap();
        let dataset = DatasetId::from_random_bytes([1; 16]);
        let record = start
            .into_record(
                dataset,
                Vec::new(),
                state.clone(),
                PartDigest(state.0.clone()),
            )
            .unwrap();
        assert_eq!(
            record.id().to_string(),
            "0c0c0c0c-0c0c-4c0c-8c0c-0c0c0c0c0c0c"
        );
        assert_eq!(record.captured(), captured);
        assert_eq!(record.dataset(), dataset);
        assert_eq!(record.state(), &state);
        assert!(
            encode_record(&record)
                .unwrap()
                .contains("\ncaptured -1.123456789\n")
        );
    }
}
