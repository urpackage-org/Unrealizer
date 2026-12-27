// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! AES-256 keys for encrypted `.pak` / `.utoc` archives. Unrealizer never
//! ships keys: the user supplies the game's key (`--aes-key`, or the
//! `UNREALIZER_AES_KEY` environment variable) as `0x`-prefixed hex, plain
//! hex, or base64 (the form `Crypto.json` uses).

use crate::error::{ParseError, Result};
use aes::cipher::{generic_array::GenericArray, BlockDecrypt, BlockEncrypt, KeyInit};
use base64::Engine;

#[derive(Clone)]
pub struct AesKey(aes::Aes256);

impl std::fmt::Debug for AesKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AesKey(..)")
    }
}

impl AesKey {
    pub fn from_bytes(key: &[u8; 32]) -> Self {
        Self(aes::Aes256::new(GenericArray::from_slice(key)))
    }

    pub fn parse(text: &str) -> Result<Self> {
        let t = text.trim();
        let hex = t
            .strip_prefix("0x")
            .or_else(|| t.strip_prefix("0X"))
            .unwrap_or(t);
        let bytes = if hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            (0..32)
                .map(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap())
                .collect::<Vec<_>>()
        } else {
            base64::engine::general_purpose::STANDARD
                .decode(t)
                .map_err(|_| bad_key())?
        };
        let arr: [u8; 32] = bytes.try_into().map_err(|_| bad_key())?;
        Ok(Self::from_bytes(&arr))
    }

    /// The key from `UNREALIZER_AES_KEY`, if set.
    pub fn from_env() -> Option<Result<Self>> {
        std::env::var("UNREALIZER_AES_KEY")
            .ok()
            .map(|k| Self::parse(&k))
    }

    /// AES-256-ECB decrypt in place. `data.len()` must be a multiple of 16.
    pub fn decrypt(&self, data: &mut [u8]) {
        for block in data.as_chunks_mut::<16>().0 {
            self.0.decrypt_block(GenericArray::from_mut_slice(block));
        }
    }

    /// AES-256-CTR decrypt (or encrypt) in place using a 12-byte IV and a
    /// big-endian 32-bit block counter starting at 0.
    ///
    /// # Panics
    ///
    /// Panics only if `ceil(data.len() / 16)` overflows `u32` (>64 GiB from
    /// counter 0).
    pub fn decrypt_ctr(&self, iv: &[u8; 12], data: &mut [u8]) {
        self.decrypt_ctr_from(iv, 0, data);
    }

    /// AES-256-CTR decrypt (or encrypt) in place using a 12-byte IV and a
    /// big-endian 32-bit block counter starting at `initial_block_index`.
    ///
    /// # Panics
    ///
    /// Panics only if `initial_block_index + ceil(data.len() / 16)` overflows
    /// `u32` (>64 GiB from counter 0).
    pub fn decrypt_ctr_from(&self, iv: &[u8; 12], initial_block_index: u32, data: &mut [u8]) {
        for (i, chunk) in data.chunks_mut(16).enumerate() {
            let offset = u32::try_from(i).expect("AES-CTR block counter overflow");
            let ctr = initial_block_index
                .checked_add(offset)
                .expect("AES-CTR block counter overflow");
            let mut block = [0u8; 16];
            block[..12].copy_from_slice(iv);
            block[12..].copy_from_slice(&ctr.to_be_bytes());
            self.0
                .encrypt_block(GenericArray::from_mut_slice(&mut block));
            for (b, k) in chunk.iter_mut().zip(&block) {
                *b ^= *k;
            }
        }
    }
}

fn bad_key() -> ParseError {
    ParseError::InvalidData {
        offset: 0,
        message: "AES key must be 32 bytes: 64 hex digits (optionally 0x-prefixed) or base64"
            .into(),
    }
}

/// Error for an encrypted archive opened without a key.
pub(crate) fn key_required(what: &str) -> ParseError {
    ParseError::Unsupported(format!(
        "{what} is encrypted: pass the game's AES key with --aes-key <hex|base64> \
         (or set UNREALIZER_AES_KEY)"
    ))
}

pub(crate) fn align16(n: u64) -> Option<u64> {
    n.checked_add(15).map(|v| v & !15)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hex_and_base64_forms_of_the_same_key() {
        let b64 = "lNJbw660IOC+kU7cnVQ1oeqrXyhk4J6UAZrCBbcnp94=";
        let raw = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .unwrap();
        let hex: String = raw.iter().map(|b| format!("{b:02X}")).collect();
        let mut a = [7u8; 16];
        let mut b = [7u8; 16];
        AesKey::parse(b64).unwrap().decrypt(&mut a);
        AesKey::parse(&format!("0x{hex}")).unwrap().decrypt(&mut b);
        assert_eq!(a, b);
    }

    #[test]
    fn rejects_short_keys() {
        assert!(AesKey::parse("0x1234").is_err());
    }

    fn decode_hex(s: &str) -> Vec<u8> {
        (0..s.len() / 2)
            .map(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn ctr_matches_openssl_known_answer_vector() {
        let key_bytes: [u8; 32] = std::array::from_fn(|i| i as u8);
        let iv: [u8; 12] = std::array::from_fn(|i| 0xa0 + i as u8);
        let key = AesKey::from_bytes(&key_bytes);

        let plaintext: Vec<u8> = (0u8..37).collect();
        let expected_ct = decode_hex(
            "b7a537cd414165b068d588c3344b841e4c788436bb5e85b7e03b10317d04dbcfc6395e0e61",
        );

        let mut buf = plaintext.clone();
        key.decrypt_ctr(&iv, &mut buf);
        assert_eq!(buf, expected_ct);

        key.decrypt_ctr(&iv, &mut buf);
        assert_eq!(buf, plaintext);
    }

    #[test]
    fn ctr_increments_multi_byte_be_counter_across_256_blocks() {
        let key_bytes: [u8; 32] = std::array::from_fn(|i| i as u8);
        let iv: [u8; 12] = std::array::from_fn(|i| 0xa0 + i as u8);
        let key = AesKey::from_bytes(&key_bytes);

        let plaintext: Vec<u8> = (0..4117).map(|i| (i * 7 + 3) as u8).collect();
        let expected_tail = decode_hex("eed8a518edb809ff3d4d6dbf9a5d9e61209f9fab3d");

        let mut buf = plaintext.clone();
        key.decrypt_ctr(&iv, &mut buf);
        assert_eq!(&buf[4096..4117], expected_tail.as_slice());

        key.decrypt_ctr(&iv, &mut buf);
        assert_eq!(buf, plaintext);
    }

    #[test]
    fn ctr_matches_nist_sp800_38a_f5_5_nonzero_initial_counter() {
        let key = AesKey::parse("603deb1015ca71be2b73aef0857d77811f352c073b6108d72d9810a30914dff4")
            .unwrap();
        let iv: [u8; 12] = decode_hex("f0f1f2f3f4f5f6f7f8f9fafb").try_into().unwrap();
        let ciphertext = decode_hex(
            "601ec313775789a5b7a7f504bbf3d228f443e3ca4d62b59aca84e990cacaf5c5\
             2b0930daa23de94ce87017ba2d84988ddfc9c58db67aada613c2dd08457941a6",
        );
        let plaintext = decode_hex(
            "6bc1bee22e409f96e93d7e117393172aae2d8a571e03ac9c9eb76fac45af8e51\
             30c81c46a35ce411e5fbc1191a0a52eff69f2445df4f9b17ad2b417be66c3710",
        );

        let mut buf = ciphertext.clone();
        key.decrypt_ctr_from(&iv, 0xfcfdfeff, &mut buf);
        assert_eq!(buf, plaintext);

        // Non-16-aligned prefix produces the exact prefix of the decrypted output.
        let mut partial = ciphertext[..53].to_vec();
        key.decrypt_ctr_from(&iv, 0xfcfdfeff, &mut partial);
        assert_eq!(partial, plaintext[..53]);
    }

    /// Repeated-byte keys and IVs for synthetic test vectors.
    fn fill_test_bytes<const N: usize>(byte: u8) -> [u8; N] {
        std::array::from_fn(|_| byte)
    }

    #[test]
    fn ctr_handles_empty_and_unaligned_slices() {
        let key = AesKey::from_bytes(&fill_test_bytes(0x42));
        let iv = fill_test_bytes::<12>(0x11);

        let mut empty = [];
        key.decrypt_ctr_from(&iv, u32::MAX, &mut empty);

        for len in [1usize, 7, 15, 16, 17, 31, 32, 33] {
            let orig: Vec<u8> = (0..len).map(|i| (i as u8).wrapping_mul(13)).collect();
            let mut buf = orig.clone();
            key.decrypt_ctr(&iv, &mut buf);
            assert_ne!(buf, orig, "len={len}");
            key.decrypt_ctr(&iv, &mut buf);
            assert_eq!(buf, orig, "len={len}");
        }
    }

    #[test]
    fn ctr_distinct_ivs_produce_distinct_ciphertexts() {
        let key = AesKey::from_bytes(&fill_test_bytes(0x24));
        let iv_a = fill_test_bytes::<12>(0x01);
        let mut iv_b = iv_a;
        iv_b[11] ^= 0x01;

        let mut a = [0xAA; 32];
        let mut b = [0xAA; 32];
        key.decrypt_ctr(&iv_a, &mut a);
        key.decrypt_ctr(&iv_b, &mut b);
        assert_ne!(a, b);
    }

    #[test]
    #[should_panic(expected = "overflow")]
    fn ctr_panics_on_counter_overflow() {
        let key = AesKey::from_bytes(&fill_test_bytes(0x24));
        let iv = fill_test_bytes::<12>(0x01);
        let mut buf = [0u8; 17];
        key.decrypt_ctr_from(&iv, u32::MAX, &mut buf);
    }
}
