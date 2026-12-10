use super::*;

fn hash(chunks: impl IntoIterator<Item = impl AsRef<[u8]>>) -> DigestValue {
    let mut hasher = HashAlgorithm::Sha256.hasher(7);
    for chunk in chunks {
        hasher.update(chunk.as_ref());
    }
    hasher.finalize()
}

fn decode_hex(hex: &str) -> Vec<u8> {
    assert_eq!(hex.len() % 2, 0);
    (0..hex.len())
        .step_by(2)
        .map(|offset| u8::from_str_radix(&hex[offset..offset + 2], 16).unwrap())
        .collect()
}

#[test]
fn standard_sha256_examples() {
    // SHA-256 examples for FIPS 180-4, also in NIST CAVP and RFC 6234 §8.5.
    for (message, expected) in [
        (
            &b""[..],
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        ),
        (
            &b"abc"[..],
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        ),
        (
            &b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"[..],
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1",
        ),
        (
            &b"abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmn\
               hijklmnoijklmnopjklmnopqklmnopqrlmnopqrsmnopqrstnopqrstu"[..],
            "cf5b16a778af8380036ce59e7b0492370b249b11e8f07a51afac45037afee9d1",
        ),
    ] {
        assert_eq!(
            hash([message]),
            DigestValue {
                algorithm: HashAlgorithm::Sha256,
                schema_version: 7,
                bytes: decode_hex(expected),
            },
        );
    }

    assert_eq!(
        hash(std::iter::repeat_n([b'a'; 1000], 1000)).bytes,
        decode_hex("cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"),
    );
}

#[test]
fn padding_boundaries() {
    // NIST CAVP SHAVS byte-oriented CAVS 11.0, SHA256ShortMsg.rsp.
    for (size, message, expected) in [
        (
            55,
            "3ebfb06db8c38d5ba037f1363e118550aad94606e26835a01af05078533cc25f2f39573c04b632f62f68c294ab31f2a3e2a1a0d8c2be51",
            "6595a2ef537a69ba8583dfbf7f5bec0ab1f93ce4c8ee1916eff44a93af5749c4",
        ),
        (
            56,
            "2d52447d1244d2ebc28650e7b05654bad35b3a68eedc7f8515306b496d75f3e73385dd1b002625024b81a02f2fd6dffb6e6d561cb7d0bd7a",
            "cfb88d6faf2de3a69d36195acec2e255e2af2b7d933997f348e09f6ce5758360",
        ),
        (
            63,
            "e2f76e97606a872e317439f1a03fcd92e632e5bd4e7cbc4e97f1afc19a16fde92d77cbe546416b51640cddb92af996534dfd81edb17c4424cf1ac4d75aceeb",
            "18041bd4665083001fba8c5411d2d748e8abbfdcdfd9218cb02b68a78e7d4c23",
        ),
        (
            64,
            "5a86b737eaea8ee976a0a24da63e7ed7eefad18a101c1211e2b3650c5187c2a8a650547208251f6d4237e661c7bf4c77f335390394c37fa1a9f9be836ac28509",
            "42e61e174fbb3897d6dd6cef3dd2802fe67b331953b06114a65c772859dfc1aa",
        ),
    ] {
        let message = decode_hex(message);
        assert_eq!(message.len(), size);
        assert_eq!(hash([message]).bytes, decode_hex(expected), "{size} bytes");
    }

    // The SHAVS ShortMsg file ends at 64 bytes. This synthetic 65-byte
    // vector's expected digest was computed independently with Python hashlib.
    assert_eq!(
        hash([(0_u8..65).collect::<Vec<_>>()]).bytes,
        decode_hex("4bfd2c8b6f1eec7a2afeb48b934ee4b2694182027e6d0fc075074f2fabb31781"),
    );
}

#[test]
fn streaming_matches_every_split_through_130_bytes() {
    let data: Vec<u8> = (0_u8..130).map(|byte| byte.wrapping_mul(181)).collect();
    for len in 0..=data.len() {
        let message = &data[..len];
        let expected = hash([message]);
        for offset in 0..=len {
            let (first, second) = message.split_at(offset);
            assert_eq!(
                hash([first, second]),
                expected,
                "length {len}, split {offset}"
            );
        }
        assert_eq!(hash(message.chunks(1)), expected, "length {len}, bytewise");
    }
}
