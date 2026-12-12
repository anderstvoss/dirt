//! Streaming hashes over byte streams.

use crate::digest::DigestValue;

/// Algorithms supported by the core.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum HashAlgorithm {
    Sha256,
}

impl HashAlgorithm {
    pub(crate) const fn tag(self) -> &'static str {
        match self {
            Self::Sha256 => "sha256",
        }
    }

    /// Starts an empty digest with the caller's schema version.
    #[must_use]
    pub fn hasher(self, schema_version: u32) -> Box<dyn StreamingHasher> {
        match self {
            Self::Sha256 => Box::new(Sha256 {
                state: INITIAL_STATE,
                buffer: [0; 64],
                buffered: 0,
                bit_len: 0,
                schema_version,
            }),
        }
    }
}

/// Object-safe interface for hashing a sequence of byte slices.
pub trait StreamingHasher {
    /// Appends bytes to the stream.
    ///
    /// # Panics
    ///
    /// Panics if the total length exceeds the algorithm's message limit.
    /// For SHA-256, the message must contain fewer than 2⁶⁴ bits.
    fn update(&mut self, input: &[u8]);

    /// Consumes the stream and returns the algorithm-tagged digest.
    fn finalize(self: Box<Self>) -> DigestValue;
}

struct Sha256 {
    state: [u32; 8],
    buffer: [u8; 64],
    buffered: usize,
    bit_len: u64,
    schema_version: u32,
}

impl StreamingHasher for Sha256 {
    fn update(&mut self, mut input: &[u8]) {
        self.bit_len = u64::try_from(input.len())
            .ok()
            .and_then(|bytes| bytes.checked_mul(8))
            .and_then(|bits| self.bit_len.checked_add(bits))
            .expect("SHA-256 message exceeds its length limit");

        if self.buffered != 0 {
            let take = input.len().min(self.buffer.len() - self.buffered);
            self.buffer[self.buffered..self.buffered + take].copy_from_slice(&input[..take]);
            self.buffered += take;
            input = &input[take..];

            if self.buffered < self.buffer.len() {
                return;
            }
            compress(&mut self.state, &self.buffer);
        }

        let (blocks, tail) = input.as_chunks::<64>();
        for block in blocks {
            compress(&mut self.state, block);
        }
        self.buffer[..tail.len()].copy_from_slice(tail);
        self.buffered = tail.len();
    }

    fn finalize(mut self: Box<Self>) -> DigestValue {
        // FIPS 180-4 §5.1.1: append a 1 bit, zeros, and the 64-bit message length.
        self.buffer[self.buffered..].fill(0);
        self.buffer[self.buffered] = 0x80;
        if self.buffered >= 56 {
            compress(&mut self.state, &self.buffer);
            self.buffer.fill(0);
        }
        self.buffer[56..].copy_from_slice(&self.bit_len.to_be_bytes());
        compress(&mut self.state, &self.buffer);

        DigestValue {
            algorithm: HashAlgorithm::Sha256,
            schema_version: self.schema_version,
            bytes: self.state.into_iter().flat_map(u32::to_be_bytes).collect(),
        }
    }
}

// FIPS 180-4 §5.3.3 and §4.2.2.
const INITIAL_STATE: [u32; 8] = [
    0x6a09_e667,
    0xbb67_ae85,
    0x3c6e_f372,
    0xa54f_f53a,
    0x510e_527f,
    0x9b05_688c,
    0x1f83_d9ab,
    0x5be0_cd19,
];

const ROUND_CONSTANTS: [u32; 64] = [
    0x428a_2f98,
    0x7137_4491,
    0xb5c0_fbcf,
    0xe9b5_dba5,
    0x3956_c25b,
    0x59f1_11f1,
    0x923f_82a4,
    0xab1c_5ed5,
    0xd807_aa98,
    0x1283_5b01,
    0x2431_85be,
    0x550c_7dc3,
    0x72be_5d74,
    0x80de_b1fe,
    0x9bdc_06a7,
    0xc19b_f174,
    0xe49b_69c1,
    0xefbe_4786,
    0x0fc1_9dc6,
    0x240c_a1cc,
    0x2de9_2c6f,
    0x4a74_84aa,
    0x5cb0_a9dc,
    0x76f9_88da,
    0x983e_5152,
    0xa831_c66d,
    0xb003_27c8,
    0xbf59_7fc7,
    0xc6e0_0bf3,
    0xd5a7_9147,
    0x06ca_6351,
    0x1429_2967,
    0x27b7_0a85,
    0x2e1b_2138,
    0x4d2c_6dfc,
    0x5338_0d13,
    0x650a_7354,
    0x766a_0abb,
    0x81c2_c92e,
    0x9272_2c85,
    0xa2bf_e8a1,
    0xa81a_664b,
    0xc24b_8b70,
    0xc76c_51a3,
    0xd192_e819,
    0xd699_0624,
    0xf40e_3585,
    0x106a_a070,
    0x19a4_c116,
    0x1e37_6c08,
    0x2748_774c,
    0x34b0_bcb5,
    0x391c_0cb3,
    0x4ed8_aa4a,
    0x5b9c_ca4f,
    0x682e_6ff3,
    0x748f_82ee,
    0x78a5_636f,
    0x84c8_7814,
    0x8cc7_0208,
    0x90be_fffa,
    0xa450_6ceb,
    0xbef9_a3f7,
    0xc671_78f2,
];

// FIPS 180-4 §6.2.2 uses these eight working-variable names.
#[allow(clippy::many_single_char_names)]
fn compress(state: &mut [u32; 8], block: &[u8; 64]) {
    let mut schedule = [0u32; 64];
    let (words, _) = block.as_chunks::<4>();
    for (word, bytes) in schedule.iter_mut().zip(words) {
        *word = u32::from_be_bytes(*bytes);
    }
    for i in 16..64 {
        let first = schedule[i - 15];
        let second = schedule[i - 2];
        let sigma0 = first.rotate_right(7) ^ first.rotate_right(18) ^ (first >> 3);
        let sigma1 = second.rotate_right(17) ^ second.rotate_right(19) ^ (second >> 10);
        schedule[i] = schedule[i - 16]
            .wrapping_add(sigma0)
            .wrapping_add(schedule[i - 7])
            .wrapping_add(sigma1);
    }

    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
    for (word, constant) in schedule.into_iter().zip(ROUND_CONSTANTS) {
        let sum1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let choose = (e & f) ^ (!e & g);
        let temp1 = h
            .wrapping_add(sum1)
            .wrapping_add(choose)
            .wrapping_add(constant)
            .wrapping_add(word);
        let sum0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let majority = (a & b) ^ (a & c) ^ (b & c);
        let temp2 = sum0.wrapping_add(majority);

        h = g;
        g = f;
        f = e;
        e = d.wrapping_add(temp1);
        d = c;
        c = b;
        b = a;
        a = temp1.wrapping_add(temp2);
    }

    for (part, working) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
        *part = part.wrapping_add(working);
    }
}

#[cfg(test)]
mod tests;
