//! Cryptographic primitives for Palex LAN P2P sync: HKDF-SHA256, HMAC-SHA256, and ChaCha20-Poly1305.

use std::fmt;

use chacha20poly1305::aead::{Aead, AeadInPlace, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce, Tag};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use sha2::Sha256;
use subtle::ConstantTimeEq;
use zeroize::Zeroize;

use crate::config::encode_lower_hex;
use crate::lan::error::LanError;

type HmacSha256 = Hmac<Sha256>;

/// Wire protocol version for LAN P2P handshake and encrypted transport.
pub const LAN_PROTOCOL_VERSION: u8 = 1;

/// HKDF-SHA256 info label for LAN session key derivation.
pub const LAN_HKDF_INFO: &[u8] = b"palex-lan-v1";

/// HMAC-SHA256 message label for UDP discovery group fingerprint derivation.
pub const LAN_GROUP_FP_LABEL: &[u8] = b"palex-lan-group-v1";

/// Hex character length of the truncated discovery group fingerprint (64 bits).
pub const GROUP_FINGERPRINT_HEX_LEN: usize = 16;

/// Handshake role label authenticated by the server MAC.
pub const ROLE_SERVER: &[u8] = b"server";

/// Handshake role label authenticated by the client MAC.
pub const ROLE_CLIENT: &[u8] = b"client";

/// Maximum encrypted frame payload size accepted on the wire (512 KiB).
pub const MAX_LAN_FRAME_BYTES: usize = 512 * 1024;

/// ChaCha20-Poly1305 authentication tag length in bytes.
pub const AEAD_TAG_BYTES: usize = 16;

/// Maximum plaintext frame size that fits inside `MAX_LAN_FRAME_BYTES` after AEAD tagging.
pub const MAX_LAN_PLAINTEXT_BYTES: usize = MAX_LAN_FRAME_BYTES - AEAD_TAG_BYTES;

/// Session keys derived via HKDF-SHA256 for a single mutually authenticated peer connection.
pub struct SessionKeys {
    pub key_c2s: [u8; 32],
    pub key_s2c: [u8; 32],
    pub auth_key: [u8; 32],
}

impl fmt::Debug for SessionKeys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionKeys")
            .field("key_c2s", &"[REDACTED]")
            .field("key_s2c", &"[REDACTED]")
            .field("auth_key", &"[REDACTED]")
            .finish()
    }
}

impl Drop for SessionKeys {
    fn drop(&mut self) {
        self.key_c2s.zeroize();
        self.key_s2c.zeroize();
        self.auth_key.zeroize();
    }
}

/// Generates 32 cryptographically secure random bytes using the OS CSPRNG.
pub fn random_nonce() -> Result<[u8; 32], LanError> {
    let mut nonce = [0u8; 32];
    getrandom::fill(&mut nonce)
        .map_err(|err| LanError::Crypto(format!("failed to generate random nonce: {err}")))?;
    Ok(nonce)
}

/// Derives `(key_c2s, key_s2c, auth_key)` via `HKDF-SHA256(ikm = pairing_secret, salt = nonce_a || nonce_b, info = "palex-lan-v1")`.
pub fn derive_session_keys(
    pairing_secret: &str,
    nonce_a: &[u8; 32],
    nonce_b: &[u8; 32],
) -> Result<SessionKeys, LanError> {
    let mut salt = [0u8; 64];
    salt[..32].copy_from_slice(nonce_a);
    salt[32..].copy_from_slice(nonce_b);

    let hk = Hkdf::<Sha256>::new(Some(&salt), pairing_secret.as_bytes());
    let mut okm = [0u8; 96];
    hk.expand(LAN_HKDF_INFO, &mut okm)
        .map_err(|_| LanError::Crypto("HKDF-SHA256 expansion failed".to_string()))?;

    let mut key_c2s = [0u8; 32];
    let mut key_s2c = [0u8; 32];
    let mut auth_key = [0u8; 32];
    key_c2s.copy_from_slice(&okm[0..32]);
    key_s2c.copy_from_slice(&okm[32..64]);
    auth_key.copy_from_slice(&okm[64..96]);
    okm.zeroize();

    Ok(SessionKeys {
        key_c2s,
        key_s2c,
        auth_key,
    })
}

/// Computes `HMAC-SHA256(auth_key, role || len(client_id) || client_id || len(server_id) || server_id || nonce_a || nonce_b)`.
pub fn compute_handshake_mac(
    auth_key: &[u8; 32],
    role: &[u8],
    client_id: &str,
    server_id: &str,
    nonce_a: &[u8; 32],
    nonce_b: &[u8; 32],
) -> [u8; 32] {
    let mac = build_handshake_mac(auth_key, role, client_id, server_id, nonce_a, nonce_b);
    let result = mac.finalize().into_bytes();
    let mut out = [0u8; 32];
    out.copy_from_slice(&result);
    out
}

/// Verifies a peer's handshake MAC in constant time, returning `LanError::AuthFailed` on mismatch.
pub fn verify_handshake_mac(
    auth_key: &[u8; 32],
    role: &[u8],
    client_id: &str,
    server_id: &str,
    nonce_a: &[u8; 32],
    nonce_b: &[u8; 32],
    received_mac: &[u8; 32],
) -> Result<(), LanError> {
    let mac = build_handshake_mac(auth_key, role, client_id, server_id, nonce_a, nonce_b);
    mac.verify_slice(received_mac)
        .map_err(|_| LanError::AuthFailed)
}

fn build_handshake_mac(
    auth_key: &[u8; 32],
    role: &[u8],
    client_id: &str,
    server_id: &str,
    nonce_a: &[u8; 32],
    nonce_b: &[u8; 32],
) -> HmacSha256 {
    let mut mac = <HmacSha256 as Mac>::new_from_slice(auth_key)
        .expect("HMAC-SHA256 accepts 32-byte keys");
    mac.update(role);
    mac.update(&(client_id.len() as u32).to_be_bytes());
    mac.update(client_id.as_bytes());
    mac.update(&(server_id.len() as u32).to_be_bytes());
    mac.update(server_id.as_bytes());
    mac.update(nonce_a);
    mac.update(nonce_b);
    mac
}

/// Derives the 16-char lowercase hex discovery fingerprint `hex(HMAC-SHA256(pairing_secret, "palex-lan-group-v1"))[..16]`.
pub fn derive_group_fingerprint(pairing_secret: &str) -> String {
    let mut mac = <HmacSha256 as Mac>::new_from_slice(pairing_secret.as_bytes())
        .expect("HMAC-SHA256 accepts arbitrary key sizes");
    mac.update(LAN_GROUP_FP_LABEL);
    let tag = mac.finalize().into_bytes();
    let full_hex = encode_lower_hex(&tag);
    full_hex[..GROUP_FINGERPRINT_HEX_LEN].to_string()
}

/// Constant-time equality comparison for ASCII/UTF-8 fingerprint strings.
pub fn constant_time_eq_str(left: &str, right: &str) -> bool {
    left.as_bytes().ct_eq(right.as_bytes()).into()
}

/// Directional ChaCha20-Poly1305 AEAD state with strictly monotonic `u64` counter nonces.
pub struct CipherState {
    cipher: ChaCha20Poly1305,
    next_counter: Option<u64>,
}

impl fmt::Debug for CipherState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CipherState")
            .field("next_counter", &self.next_counter)
            .finish()
    }
}

impl CipherState {
    /// Initializes a directional cipher state starting at nonce counter `0`.
    pub fn new(key: &[u8; 32]) -> Self {
        Self {
            cipher: ChaCha20Poly1305::new(Key::from_slice(key)),
            next_counter: Some(0),
        }
    }

    /// Encrypts `plaintext` with the current monotonic counter nonce and advances the counter.
    pub fn encrypt(&mut self, plaintext: &[u8]) -> Result<Vec<u8>, LanError> {
        if plaintext.len() > MAX_LAN_PLAINTEXT_BYTES {
            return Err(LanError::FrameTooLarge {
                actual: plaintext.len().saturating_add(AEAD_TAG_BYTES),
                limit: MAX_LAN_FRAME_BYTES,
            });
        }
        let counter = self
            .next_counter
            .ok_or_else(|| LanError::Crypto("AEAD nonce counter exhausted".to_string()))?;
        let nonce_bytes = counter_nonce(counter);
        let nonce = Nonce::from_slice(&nonce_bytes);
        let ciphertext = self
            .cipher
            .encrypt(nonce, plaintext)
            .map_err(|_| LanError::Crypto("ChaCha20-Poly1305 encryption failed".to_string()))?;
        self.next_counter = counter.checked_add(1);
        Ok(ciphertext)
    }

    /// Decrypts and authenticates `ciphertext` using the expected monotonic counter nonce.
    pub fn decrypt(&mut self, ciphertext: &[u8]) -> Result<Vec<u8>, LanError> {
        if ciphertext.len() > MAX_LAN_FRAME_BYTES {
            return Err(LanError::FrameTooLarge {
                actual: ciphertext.len(),
                limit: MAX_LAN_FRAME_BYTES,
            });
        }
        if ciphertext.len() < AEAD_TAG_BYTES {
            return Err(LanError::Crypto(
                "ciphertext shorter than Poly1305 tag".to_string(),
            ));
        }
        let counter = self
            .next_counter
            .ok_or_else(|| LanError::Crypto("AEAD nonce counter exhausted".to_string()))?;
        let nonce_bytes = counter_nonce(counter);
        let nonce = Nonce::from_slice(&nonce_bytes);
        let plaintext = self.cipher.decrypt(nonce, ciphertext).map_err(|_| {
            LanError::Crypto("ChaCha20-Poly1305 authentication failed".to_string())
        })?;
        self.next_counter = counter.checked_add(1);
        Ok(plaintext)
    }

    /// Encrypts plaintext already stored in `buf[4..]` in place, appends the 16-byte Poly1305
    /// tag, and writes the big-endian `u32` frame length into `buf[0..4]`.
    ///
    /// Wire-identical to `[u32 BE len][encrypt(plaintext)]` with zero extra buffer allocations.
    pub fn encrypt_in_place_framed(&mut self, buf: &mut Vec<u8>) -> Result<(), LanError> {
        if buf.len() <= 4 {
            return Err(LanError::Protocol(
                "cannot encrypt empty framed buffer".to_string(),
            ));
        }
        let plaintext_len = buf.len() - 4;
        if plaintext_len > MAX_LAN_PLAINTEXT_BYTES {
            return Err(LanError::FrameTooLarge {
                actual: plaintext_len.saturating_add(AEAD_TAG_BYTES),
                limit: MAX_LAN_FRAME_BYTES,
            });
        }
        let counter = self
            .next_counter
            .ok_or_else(|| LanError::Crypto("AEAD nonce counter exhausted".to_string()))?;
        let nonce_bytes = counter_nonce(counter);
        let nonce = Nonce::from_slice(&nonce_bytes);
        let tag = self
            .cipher
            .encrypt_in_place_detached(nonce, b"", &mut buf[4..])
            .map_err(|_| LanError::Crypto("ChaCha20-Poly1305 encryption failed".to_string()))?;
        buf.extend_from_slice(tag.as_slice());

        let wire_len = buf.len() - 4;
        let len_u32 = u32::try_from(wire_len).map_err(|_| LanError::FrameTooLarge {
            actual: wire_len,
            limit: MAX_LAN_FRAME_BYTES,
        })?;
        buf[0..4].copy_from_slice(&len_u32.to_be_bytes());
        self.next_counter = counter.checked_add(1);
        Ok(())
    }

    /// Decrypts and authenticates `ciphertext || 16B tag` inside `buf` in place, truncating
    /// the trailing tag on success.
    pub fn decrypt_in_place(&mut self, buf: &mut Vec<u8>) -> Result<(), LanError> {
        if buf.len() > MAX_LAN_FRAME_BYTES {
            return Err(LanError::FrameTooLarge {
                actual: buf.len(),
                limit: MAX_LAN_FRAME_BYTES,
            });
        }
        if buf.len() < AEAD_TAG_BYTES {
            return Err(LanError::Crypto(
                "ciphertext shorter than Poly1305 tag".to_string(),
            ));
        }
        let counter = self
            .next_counter
            .ok_or_else(|| LanError::Crypto("AEAD nonce counter exhausted".to_string()))?;
        let nonce_bytes = counter_nonce(counter);
        let nonce = Nonce::from_slice(&nonce_bytes);
        let ct_len = buf.len() - AEAD_TAG_BYTES;
        let mut tag_bytes = [0u8; AEAD_TAG_BYTES];
        tag_bytes.copy_from_slice(&buf[ct_len..]);
        let tag = Tag::from_slice(&tag_bytes);
        self.cipher
            .decrypt_in_place_detached(nonce, b"", &mut buf[..ct_len], tag)
            .map_err(|_| {
                LanError::Crypto("ChaCha20-Poly1305 authentication failed".to_string())
            })?;
        buf.truncate(ct_len);
        self.next_counter = counter.checked_add(1);
        Ok(())
    }
}

/// Builds the 96-bit ChaCha20-Poly1305 nonce `[0, 0, 0, 0] || counter.to_be_bytes()`.
pub fn counter_nonce(counter: u64) -> [u8; 12] {
    let mut nonce = [0u8; 12];
    nonce[4..12].copy_from_slice(&counter.to_be_bytes());
    nonce
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hkdf_session_keys_are_deterministic_and_secret_dependent() {
        let nonce_a = [0x11u8; 32];
        let nonce_b = [0x22u8; 32];

        let keys1 = derive_session_keys("shared-secret-key", &nonce_a, &nonce_b).expect("hkdf 1");
        let keys2 = derive_session_keys("shared-secret-key", &nonce_a, &nonce_b).expect("hkdf 2");
        let keys_other =
            derive_session_keys("different-secret-key", &nonce_a, &nonce_b).expect("hkdf 3");

        assert_eq!(keys1.key_c2s, keys2.key_c2s);
        assert_eq!(keys1.key_s2c, keys2.key_s2c);
        assert_eq!(keys1.auth_key, keys2.auth_key);

        assert_ne!(keys1.key_c2s, keys1.key_s2c);
        assert_ne!(keys1.key_c2s, keys1.auth_key);
        assert_ne!(keys1.key_c2s, keys_other.key_c2s);
        assert_ne!(keys1.auth_key, keys_other.auth_key);

        let dbg = format!("{keys1:?}");
        assert!(dbg.contains("[REDACTED]"));
    }

    #[test]
    fn handshake_mac_verifies_roles_identities_and_nonces() {
        let nonce_a = [0x33u8; 32];
        let nonce_b = [0x44u8; 32];
        let keys = derive_session_keys("pairing-secret-123", &nonce_a, &nonce_b).expect("hkdf");

        let mac_s =
            compute_handshake_mac(&keys.auth_key, ROLE_SERVER, "mac-a", "win-b", &nonce_a, &nonce_b);
        assert!(
            verify_handshake_mac(
                &keys.auth_key,
                ROLE_SERVER,
                "mac-a",
                "win-b",
                &nonce_a,
                &nonce_b,
                &mac_s
            )
            .is_ok()
        );

        // Role mismatch must fail.
        assert!(matches!(
            verify_handshake_mac(
                &keys.auth_key,
                ROLE_CLIENT,
                "mac-a",
                "win-b",
                &nonce_a,
                &nonce_b,
                &mac_s
            ),
            Err(LanError::AuthFailed)
        ));

        // Length-prefix prevents identity boundary splicing ("ab" + "c" != "a" + "bc").
        let mac_splice =
            compute_handshake_mac(&keys.auth_key, ROLE_SERVER, "ab", "c", &nonce_a, &nonce_b);
        assert!(matches!(
            verify_handshake_mac(
                &keys.auth_key,
                ROLE_SERVER,
                "a",
                "bc",
                &nonce_a,
                &nonce_b,
                &mac_splice
            ),
            Err(LanError::AuthFailed)
        ));

        // Wrong secret must fail.
        let bad_keys =
            derive_session_keys("wrong-secret-999", &nonce_a, &nonce_b).expect("bad hkdf");
        assert!(matches!(
            verify_handshake_mac(
                &bad_keys.auth_key,
                ROLE_SERVER,
                "mac-a",
                "win-b",
                &nonce_a,
                &nonce_b,
                &mac_s
            ),
            Err(LanError::AuthFailed)
        ));
    }

    #[test]
    fn aead_encrypt_decrypt_rejects_tampering_and_replays() {
        let key = [0x5au8; 32];
        let mut sender = CipherState::new(&key);
        let mut receiver = CipherState::new(&key);

        let ct0 = sender.encrypt(b"same payload").expect("enc 0");
        let ct1 = sender.encrypt(b"same payload").expect("enc 1");
        // Distinct monotonic counters produce distinct ciphertexts.
        assert_ne!(ct0, ct1);

        assert_eq!(receiver.decrypt(&ct0).expect("dec 0"), b"same payload");

        // Replaying frame 0 at counter 1 must fail authentication.
        assert!(matches!(receiver.decrypt(&ct0), Err(LanError::Crypto(_))));

        // Flipping a single bit in frame 1 must fail authentication.
        let mut tampered = ct1.clone();
        tampered[0] ^= 0x01;
        assert!(matches!(receiver.decrypt(&tampered), Err(LanError::Crypto(_))));

        // Original frame 1 still decrypts cleanly because failed decrypt did not advance counter.
        assert_eq!(receiver.decrypt(&ct1).expect("dec 1"), b"same payload");
    }

    #[test]
    fn aead_in_place_is_wire_identical_to_allocating_api() {
        let key = [0x99u8; 32];
        let mut enc_old = CipherState::new(&key);
        let mut enc_inplace = CipherState::new(&key);
        let mut dec_old = CipherState::new(&key);
        let mut dec_inplace = CipherState::new(&key);

        let payload = b"palex-wire-compat-payload-256k-chunk";

        let ct_old = enc_old.encrypt(payload).expect("old enc");
        let mut framed = Vec::with_capacity(4 + payload.len() + AEAD_TAG_BYTES);
        framed.extend_from_slice(&[0u8; 4]);
        framed.extend_from_slice(payload);
        enc_inplace
            .encrypt_in_place_framed(&mut framed)
            .expect("inplace enc");

        let wire_len = u32::from_be_bytes([framed[0], framed[1], framed[2], framed[3]]) as usize;
        assert_eq!(wire_len, ct_old.len());
        assert_eq!(&framed[4..], ct_old.as_slice());

        // Cross-decrypt both directions.
        assert_eq!(dec_old.decrypt(&framed[4..]).expect("old dec"), payload);
        let mut recv_buf = ct_old;
        dec_inplace
            .decrypt_in_place(&mut recv_buf)
            .expect("inplace dec");
        assert_eq!(recv_buf.as_slice(), payload);
    }

    #[test]
    fn group_fingerprint_is_16_hex_chars_and_secret_dependent() {
        let secret = "palex-room-secret-42";
        let fp1 = derive_group_fingerprint(secret);
        let fp2 = derive_group_fingerprint(secret);
        let fp_other = derive_group_fingerprint("palex-other-secret-99");

        assert_eq!(fp1.len(), GROUP_FINGERPRINT_HEX_LEN);
        assert!(fp1.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
        assert_eq!(fp1, fp2);
        assert_ne!(fp1, fp_other);
        assert!(!fp1.contains("palex"));
        assert!(constant_time_eq_str(&fp1, &fp2));
        assert!(!constant_time_eq_str(&fp1, &fp_other));
    }
}
