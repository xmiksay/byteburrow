//! Keys derived from the master `BYTEBURROW__SECRET_KEY` (ADR 0009).
//!
//! The master key (32 random bytes, base64) never lives past
//! [`Keys::from_master`]: HKDF-SHA256 expands it into two independent
//! subkeys — one keys the HMAC that hashes session tokens and app passwords
//! at rest, the
//! other the ChaCha20-Poly1305 cipher that encrypts secrets stored in the DB
//! (today `storage.s3_secret_access_key`, ADR 0021). Every ciphertext is
//! bound by associated data to its row and column ([`column_aad`]), so one
//! copied elsewhere fails to decrypt. Distinct info labels keep the subkeys
//! independent, so neither use can leak material useful to the other.

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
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

/// Prefix of the at-rest ciphertext format, bumped if the scheme changes:
/// `v2:` is bound to associated data; `v1:` (none, #87 and earlier) was
/// never stored by any live column and is no longer accepted.
const CIPHERTEXT_V2: &str = "v2:";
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

    /// Encrypt a secret for storage: `v2:` + base64(nonce || ciphertext),
    /// with a fresh random 96-bit nonce per call, authenticated together
    /// with `aad` (where the value is stored: [`column_aad`]).
    pub fn encrypt(&self, plaintext: &SecretString, aad: &[u8]) -> Result<String> {
        let mut nonce = Nonce::default();
        getrandom::fill(nonce.as_mut_slice()).map_err(|_| anyhow!("generating nonce failed"))?;
        let payload = Payload {
            msg: plaintext.expose_secret().as_bytes(),
            aad,
        };
        let ciphertext = self
            .cipher
            .encrypt(&nonce, payload)
            .map_err(|_| anyhow!("encrypting secret failed"))?;
        let mut blob = nonce.to_vec();
        blob.extend_from_slice(&ciphertext);
        Ok(format!(
            "{CIPHERTEXT_V2}{}",
            base64::engine::general_purpose::STANDARD.encode(blob)
        ))
    }

    /// Decrypt a value produced by [`Self::encrypt`] with the same `aad`.
    /// Fails (without echoing the input) on an unknown format, a wrong key,
    /// tampered ciphertext or another row's/column's associated data.
    pub fn decrypt(&self, stored: &str, aad: &[u8]) -> Result<SecretString> {
        let Some(encoded) = stored.strip_prefix(CIPHERTEXT_V2) else {
            bail!("stored secret has an unknown format (expected `{CIPHERTEXT_V2}` prefix)");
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
                .decrypt(
                    &nonce,
                    Payload {
                        msg: ciphertext,
                        aad,
                    },
                )
                .map_err(|_| {
                    anyhow!("decrypting stored secret failed (wrong SECRET_KEY, or not this row's)")
                })?,
        );
        let text = std::str::from_utf8(&plaintext).context("stored secret is not UTF-8")?;
        Ok(SecretString::from(text))
    }
}

/// Associated data binding a ciphertext to the `column` of row `id` in
/// `table` (ADR 0009 amendment, ADR 0021).
pub fn column_aad(table: &str, column: &str, id: uuid::Uuid) -> Vec<u8> {
    format!("{table}.{column}:{id}").into_bytes()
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

    fn aad(n: u128) -> Vec<u8> {
        column_aad("storage", "s3_secret_access_key", uuid::Uuid::from_u128(n))
    }

    #[test]
    fn encrypt_roundtrips_with_fresh_nonce() {
        let k = keys(3);
        let secret = SecretString::from("app-password");
        let a = k.encrypt(&secret, &aad(1)).unwrap();
        let b = k.encrypt(&secret, &aad(1)).unwrap();
        assert!(a.starts_with("v2:"));
        assert_ne!(a, b, "nonce must be random per value");
        assert!(!a.contains("app-password"));
        assert_eq!(
            k.decrypt(&a, &aad(1)).unwrap().expose_secret(),
            "app-password"
        );
        assert_eq!(
            k.decrypt(&b, &aad(1)).unwrap().expose_secret(),
            "app-password"
        );
    }

    #[test]
    fn decrypt_rejects_wrong_key_tampering_and_plaintext() {
        let k = keys(4);
        let stored = k.encrypt(&SecretString::from("pw"), &aad(1)).unwrap();
        assert!(keys(5).decrypt(&stored, &aad(1)).is_err());

        let mut blob = base64::engine::general_purpose::STANDARD
            .decode(&stored[3..])
            .unwrap();
        let last = blob.len() - 1;
        blob[last] ^= 1;
        let tampered = format!(
            "v2:{}",
            base64::engine::general_purpose::STANDARD.encode(blob)
        );
        assert!(k.decrypt(&tampered, &aad(1)).is_err());

        assert!(k.decrypt("pw", &aad(1)).is_err());
        assert!(k.decrypt("v2:AAAA", &aad(1)).is_err());
    }

    /// The associated data binds a ciphertext to its row and column: copied
    /// to another row, or read as another column, it does not decrypt.
    #[test]
    fn ciphertext_is_bound_to_row_and_column() {
        let k = keys(6);
        let stored = k
            .encrypt(&SecretString::from("s3-secret"), &aad(1))
            .unwrap();
        let err = k.decrypt(&stored, &aad(2)).expect_err("another row");
        assert!(!format!("{err:#}").contains("s3-secret"));
        let other_column = column_aad("storage", "s3_access_key", uuid::Uuid::from_u128(1));
        assert!(k.decrypt(&stored, &other_column).is_err());
        assert!(k.decrypt(&stored, b"").is_err());
    }

    /// `v1:` values (no associated data) are no longer accepted.
    #[test]
    fn v1_ciphertext_is_refused() {
        let stored = "v1:h0zhmZbxOifw/EE5jJD3eLxkKm5UevPe0+g9o5ZH7dWMTsdhxWKHmgU=";
        assert!(keys(9).decrypt(stored, b"").is_err());
    }

    /// Values computed independently (HKDF-SHA256 + ChaCha20-Poly1305 with
    /// this associated data): stored token hashes and `v2:` ciphertexts must
    /// stay valid across crate upgrades.
    #[test]
    fn golden_token_hash_and_ciphertext_still_match() {
        let k = keys(9);
        assert_eq!(
            k.hash_token("golden-token"),
            "c0a559434abae7dee27c653f498940fcbf1155a10c24bce42b2c173c6a11af66"
        );
        let stored = "v2:AAECAwQFBgcICQoLn3C+Z/zQX8AzX2a8+dA7sxM3p9427khxKuuWFPg=";
        assert_eq!(
            k.decrypt(stored, &aad(9)).unwrap().expose_secret(),
            "golden-secret"
        );
    }

    #[test]
    fn debug_is_redacted() {
        assert_eq!(format!("{:?}", keys(6)), "Keys([REDACTED])");
    }
}
