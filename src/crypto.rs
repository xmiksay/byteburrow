//! Keys derived from the master `BYTEBURROW__SECRET_KEY` (ADR 0009).
//!
//! The master key (32 random bytes, base64) never lives past
//! [`Keys::from_master`]: HKDF-SHA256 expands it into two independent
//! subkeys — one keys the HMAC that hashes session tokens and app passwords
//! at rest, the
//! other the ChaCha20-Poly1305 cipher that encrypts secrets stored in the DB.
//! No column uses the cipher since the Nextcloud backend was removed (#87);
//! it stays for the planned S3 backend's credentials (ADR 0009). Distinct
//! info labels keep the subkeys independent, so neither use can leak
//! material useful to the other.

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use secrecy::{ExposeSecret, SecretString};
use sha2::Sha256;
use zeroize::Zeroizing;

/// Length of the master key in bytes.
pub const MASTER_KEY_LEN: usize = 32;

const TOKEN_KEY_INFO: &[u8] = b"byteburrow/v1/token-hmac";
const ENCRYPTION_KEY_INFO: &[u8] = b"byteburrow/v1/at-rest-encryption";

/// Prefix of the at-rest ciphertext format, bumped if the scheme changes.
const CIPHERTEXT_V1: &str = "v1:";
const NONCE_LEN: usize = 12;

const INVALID_KEY_MSG: &str = "BYTEBURROW__SECRET_KEY must be 32 random bytes, base64-encoded \
     (generate one with `openssl rand -base64 32`)";

/// The derived subkeys. Holds only keyed primitives (no raw key bytes) and
/// never prints them: `Debug` is redacted.
#[derive(Clone)]
pub struct Keys {
    token_mac: Hmac<Sha256>,
    cipher: ChaCha20Poly1305,
}

impl std::fmt::Debug for Keys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Keys([REDACTED])")
    }
}

impl Keys {
    /// Derive the subkeys from the raw master key.
    pub fn from_master(master: &[u8; MASTER_KEY_LEN]) -> Self {
        let hk = Hkdf::<Sha256>::new(None, master);
        let mut token_key = Zeroizing::new([0u8; 32]);
        let mut enc_key = Zeroizing::new([0u8; 32]);
        hk.expand(TOKEN_KEY_INFO, token_key.as_mut())
            .expect("32 bytes is a valid HKDF-SHA256 output length");
        hk.expand(ENCRYPTION_KEY_INFO, enc_key.as_mut())
            .expect("32 bytes is a valid HKDF-SHA256 output length");

        Self {
            token_mac: <Hmac<Sha256> as KeyInit>::new_from_slice(token_key.as_ref())
                .expect("HMAC accepts keys of any length"),
            cipher: ChaCha20Poly1305::new((&*enc_key).into()),
        }
    }

    /// Decode a base64 master key and derive the subkeys. The error never
    /// contains the (possibly half-right) input.
    pub fn from_base64(encoded: &SecretString) -> Result<Self> {
        let decoded = Zeroizing::new(
            base64::engine::general_purpose::STANDARD
                .decode(encoded.expose_secret().trim())
                .map_err(|_| anyhow!(INVALID_KEY_MSG))?,
        );
        let master: &[u8; MASTER_KEY_LEN] = decoded
            .as_slice()
            .try_into()
            .map_err(|_| anyhow!(INVALID_KEY_MSG))?;
        Ok(Self::from_master(master))
    }

    /// Keyed hash (HMAC-SHA256, hex) of a high-entropy token for at-rest
    /// lookup. Deterministic so a presented token can be found by its hash;
    /// keyed so a DB dump alone cannot verify guesses.
    pub fn hash_token(&self, token: &str) -> String {
        let mut mac = self.token_mac.clone();
        mac.update(token.as_bytes());
        hex::encode(mac.finalize().into_bytes())
    }

    /// Encrypt a secret for storage: `v1:` + base64(nonce || ciphertext),
    /// with a fresh random 96-bit nonce per call.
    pub fn encrypt(&self, plaintext: &SecretString) -> Result<String> {
        let mut nonce = Nonce::default();
        getrandom::fill(nonce.as_mut_slice()).map_err(|_| anyhow!("generating nonce failed"))?;
        let ciphertext = self
            .cipher
            .encrypt(&nonce, plaintext.expose_secret().as_bytes())
            .map_err(|_| anyhow!("encrypting secret failed"))?;
        let mut blob = nonce.to_vec();
        blob.extend_from_slice(&ciphertext);
        Ok(format!(
            "{CIPHERTEXT_V1}{}",
            base64::engine::general_purpose::STANDARD.encode(blob)
        ))
    }

    /// Decrypt a value produced by [`Self::encrypt`]. Fails (without echoing
    /// the input) on an unknown format, a wrong key or tampered ciphertext.
    pub fn decrypt(&self, stored: &str) -> Result<SecretString> {
        let Some(encoded) = stored.strip_prefix(CIPHERTEXT_V1) else {
            bail!("stored secret has an unknown format (expected `{CIPHERTEXT_V1}` prefix)");
        };
        let blob = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .context("stored secret is not valid base64")?;
        if blob.len() < NONCE_LEN {
            bail!("stored secret is truncated");
        }
        let (nonce, ciphertext) = blob.split_at(NONCE_LEN);
        let nonce = Nonce::try_from(nonce).map_err(|_| anyhow!("stored secret is truncated"))?;
        let plaintext = Zeroizing::new(
            self.cipher
                .decrypt(&nonce, ciphertext)
                .map_err(|_| anyhow!("decrypting stored secret failed (wrong SECRET_KEY?)"))?,
        );
        let text = std::str::from_utf8(&plaintext).context("stored secret is not UTF-8")?;
        Ok(SecretString::from(text))
    }
}

impl<'de> serde::Deserialize<'de> for Keys {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let encoded = SecretString::deserialize(deserializer)?;
        Self::from_base64(&encoded).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(byte: u8) -> Keys {
        Keys::from_master(&[byte; MASTER_KEY_LEN])
    }

    #[test]
    fn from_base64_accepts_32_bytes() {
        let encoded = base64::engine::general_purpose::STANDARD.encode([7u8; 32]);
        let a = Keys::from_base64(&SecretString::from(encoded)).expect("valid key");
        assert_eq!(a.hash_token("t"), keys(7).hash_token("t"));
    }

    #[test]
    fn from_base64_rejects_wrong_length_and_garbage_without_echoing_it() {
        let short = base64::engine::general_purpose::STANDARD.encode([7u8; 16]);
        for bad in [short.as_str(), "not base64 !!!", ""] {
            let err = Keys::from_base64(&SecretString::from(bad)).expect_err("must reject");
            let msg = format!("{err:#}");
            assert!(msg.contains("32 random bytes"), "{msg}");
            if !bad.is_empty() {
                assert!(!msg.contains(bad), "error echoes the input: {msg}");
            }
        }
    }

    #[test]
    fn hash_token_is_deterministic_keyed_and_hex() {
        let k = keys(1);
        assert_eq!(k.hash_token("hello"), k.hash_token("hello"));
        assert_ne!(k.hash_token("hello"), k.hash_token("world"));
        assert_ne!(k.hash_token("hello"), keys(2).hash_token("hello"));
        assert_eq!(k.hash_token("hello").len(), 64);
    }

    #[test]
    fn encrypt_roundtrips_with_fresh_nonce() {
        let k = keys(3);
        let secret = SecretString::from("app-password");
        let a = k.encrypt(&secret).unwrap();
        let b = k.encrypt(&secret).unwrap();
        assert!(a.starts_with("v1:"));
        assert_ne!(a, b, "nonce must be random per value");
        assert!(!a.contains("app-password"));
        assert_eq!(k.decrypt(&a).unwrap().expose_secret(), "app-password");
        assert_eq!(k.decrypt(&b).unwrap().expose_secret(), "app-password");
    }

    #[test]
    fn decrypt_rejects_wrong_key_tampering_and_plaintext() {
        let k = keys(4);
        let stored = k.encrypt(&SecretString::from("pw")).unwrap();
        assert!(keys(5).decrypt(&stored).is_err());

        let mut blob = base64::engine::general_purpose::STANDARD
            .decode(&stored[3..])
            .unwrap();
        let last = blob.len() - 1;
        blob[last] ^= 1;
        let tampered = format!(
            "v1:{}",
            base64::engine::general_purpose::STANDARD.encode(blob)
        );
        assert!(k.decrypt(&tampered).is_err());

        assert!(k.decrypt("pw").is_err());
        assert!(k.decrypt("v1:AAAA").is_err());
    }

    /// Values produced before the RustCrypto 0.10→0.11 / 0.12→0.13 upgrade:
    /// stored token hashes and `v1:` ciphertexts must stay valid across it.
    #[test]
    fn pre_upgrade_token_hash_and_ciphertext_still_match() {
        let k = keys(9);
        assert_eq!(
            k.hash_token("golden-token"),
            "c0a559434abae7dee27c653f498940fcbf1155a10c24bce42b2c173c6a11af66"
        );
        let stored = "v1:h0zhmZbxOifw/EE5jJD3eLxkKm5UevPe0+g9o5ZH7dWMTsdhxWKHmgU=";
        assert_eq!(k.decrypt(stored).unwrap().expose_secret(), "golden-secret");
    }

    #[test]
    fn debug_is_redacted() {
        assert_eq!(format!("{:?}", keys(6)), "Keys([REDACTED])");
    }
}
