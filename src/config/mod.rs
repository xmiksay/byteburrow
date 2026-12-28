use anyhow::Context;
use config::Environment;
use secrecy::SecretString;
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use crate::crypto::Keys;

static INSTANCE: OnceLock<Arc<Config>> = OnceLock::new();

/// Runtime configuration. Secrets are `SecretString`/[`Keys`] so `Debug`
/// redacts them; deliberately not `Serialize`.
#[derive(Clone, Debug, Deserialize)]
pub struct Config {
    pub database_url: SecretString,
    /// Subkeys derived from the required `BYTEBURROW__SECRET_KEY` (32 random
    /// bytes, base64) — see `crate::crypto` and ADR 0009. Deserializing
    /// validates and derives; the raw master key is not retained.
    pub secret_key: Keys,
    #[serde(default = "defaults::server_addr")]
    pub server_addr: String,
    #[serde(default = "defaults::thumbnail_storage")]
    pub thumbnail_storage: String,
    #[serde(default = "defaults::base_url")]
    pub base_url: String,
    #[serde(default = "defaults::token_expiration_days")]
    pub token_expiration_days: i64,
    #[serde(default = "defaults::token_length")]
    pub token_length: usize,
    #[serde(default = "defaults::ignore_patterns")]
    pub ignore_patterns: Vec<String>,
    /// Comma-separated list of origins allowed to make cross-origin requests
    /// (CORS). Empty by default — same-origin requests are never subject to
    /// CORS, so this only needs to be set when the frontend is served from a
    /// different origin than the API.
    #[serde(default)]
    pub cors_allowed_origins: String,
    /// Whether to trust `X-Forwarded-For` / `X-Real-IP` headers for the
    /// client IP recorded on session tokens. Only enable this when the
    /// server sits behind a reverse proxy that sets these headers itself —
    /// otherwise any client can spoof them. Defaults to `false`, falling
    /// back to the real TCP peer address.
    #[serde(default)]
    pub trust_forwarded_headers: bool,
    /// Minimum cosine similarity for a face to be matched to a known contact.
    /// The single "is this a known person" threshold shared by the job pipeline
    /// and the CLI `face_match` tool (see `crate::face_match`).
    #[serde(default = "defaults::face_match_threshold")]
    pub face_match_threshold: f32,
    /// Minimum gap between the best contact's similarity and the best
    /// *different* contact's similarity. Rejects ambiguous matches where two
    /// people are almost equally close. Set to `0.0` to disable the guard.
    #[serde(default = "defaults::face_match_margin")]
    pub face_match_margin: f32,
    /// Reverse-geocoding URL template for photo locations (#2, `src/geo`).
    /// `{lat}`, `{lng}` and `{key}` are substituted before the request. The
    /// default is the Google Maps Geocoding API format; a self-hosted
    /// Nominatim works by pointing this at
    /// `.../reverse?lat={lat}&lon={lng}&format=json` (response parsing
    /// handles both shapes). Empty disables the feature.
    #[serde(default = "defaults::reverse_geocode_url")]
    pub reverse_geocode_url: String,
    /// API key substituted into `{key}` in the template. Google requires one;
    /// keyless templates (self-hosted Nominatim) ignore it. When the template
    /// contains `{key}` and this is empty, lookups are skipped.
    #[serde(default)]
    pub reverse_geocode_api_key: SecretString,
    /// Reverse-geocode request timeout in seconds.
    #[serde(default = "defaults::reverse_geocode_timeout")]
    pub reverse_geocode_timeout: u64,
    /// How many queued tasks (hashing, metadata, face re-match) core runs at
    /// once. Defaults to 1 — the router has little CPU and RAM to spare.
    #[serde(default = "defaults::task_concurrency")]
    pub task_concurrency: usize,
    /// Largest file body accepted by an upload (REST, share, WebDAV PUT), in
    /// bytes; a larger one is refused with 413. Defaults to 4 GiB.
    #[serde(default = "defaults::max_upload_bytes")]
    pub max_upload_bytes: u64,
}

mod defaults {
    pub fn server_addr() -> String {
        "0.0.0.0:3000".to_string()
    }
    pub fn thumbnail_storage() -> String {
        "/tmp/thumbnails".to_string()
    }
    pub fn base_url() -> String {
        "http://localhost:3000".to_string()
    }
    pub fn token_expiration_days() -> i64 {
        30
    }
    pub fn token_length() -> usize {
        32
    }
    pub fn face_match_threshold() -> f32 {
        0.8
    }
    pub fn face_match_margin() -> f32 {
        0.05
    }
    pub fn ignore_patterns() -> Vec<String> {
        vec![
            ".git".to_string(),
            ".cache".to_string(),
            "node_modules".to_string(),
            ".DS_Store".to_string(),
            "__pycache__".to_string(),
            ".Trash".to_string(),
        ]
    }
    pub fn reverse_geocode_url() -> String {
        // Google Maps Geocoding API (the #2 default). Swap for a self-hosted
        // Nominatim template (`.../reverse?lat={lat}&lon={lng}&format=json`)
        // or set empty to disable — see `src/geo.rs`.
        "https://maps.googleapis.com/maps/api/geocode/json?latlng={lat},{lng}&key={key}".to_string()
    }
    pub fn reverse_geocode_timeout() -> u64 {
        10
    }
    pub fn task_concurrency() -> usize {
        1
    }
    pub fn max_upload_bytes() -> u64 {
        4 << 30
    }
}

impl Config {
    pub fn get() -> Arc<Config> {
        INSTANCE.get().expect("Config not initialized").clone()
    }

    pub fn set(config: Arc<Config>) {
        INSTANCE
            .set(config)
            .unwrap_or_else(|_| panic!("Config already initialized"));
    }

    /// Load from `BYTEBURROW__*` environment variables (and `.env`). Errors
    /// name the offending setting but never contain secret values.
    pub fn from_env() -> anyhow::Result<Self> {
        dotenvy::dotenv().ok();
        Self::from_source(Self::environment())
    }

    /// Build from explicit `BYTEBURROW__<NAME>` variables instead of the
    /// process environment, with the same parsing and defaults as
    /// [`Self::from_env`]. Used by tests that need a full `Config`.
    pub fn from_vars<K: Into<String>, V: Into<String>>(
        vars: impl IntoIterator<Item = (K, V)>,
    ) -> anyhow::Result<Self> {
        let map: HashMap<String, String> = vars
            .into_iter()
            .map(|(k, v)| (k.into(), v.into()))
            .collect();
        Self::from_source(Self::environment().source(Some(map)))
    }

    /// Only `BYTEBURROW__DATABASE_URL` (and `.env`), for the commands that
    /// touch nothing but the database (`migrate`, `db`, `user`, `fixtures`):
    /// they must work without `SECRET_KEY` or any other setting.
    pub fn database_url_from_env() -> anyhow::Result<SecretString> {
        dotenvy::dotenv().ok();
        Self::database_url_from_source(Self::environment())
    }

    fn database_url_from_source(env: Environment) -> anyhow::Result<SecretString> {
        #[derive(Deserialize)]
        struct DatabaseOnly {
            database_url: SecretString,
        }
        let only: DatabaseOnly = config::Config::builder()
            .add_source(env)
            .build()
            .context("failed to read configuration")?
            .try_deserialize()
            .context("invalid configuration")?;
        Ok(only.database_url)
    }

    fn environment() -> Environment {
        Environment::with_prefix("BYTEBURROW")
            .separator("__")
            .try_parsing(true)
    }

    fn from_source(env: Environment) -> anyhow::Result<Self> {
        config::Config::builder()
            .add_source(env)
            .build()
            .context("failed to read configuration")?
            .try_deserialize()
            .context("invalid configuration")
    }
}

/// A fixed, valid `BYTEBURROW__SECRET_KEY` (32 x `A`) for tests. Never use
/// it outside tests.
pub const TEST_SECRET_KEY: &str = "QUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUE=";

#[cfg(test)]
mod tests {
    use super::*;

    fn base_vars() -> Vec<(&'static str, &'static str)> {
        vec![
            ("BYTEBURROW__DATABASE_URL", "postgres://u:db-pass-xyz@h/db"),
            ("BYTEBURROW__SECRET_KEY", TEST_SECRET_KEY),
        ]
    }

    fn config_with(extra: &[(&'static str, &'static str)]) -> Config {
        let mut vars = base_vars();
        vars.extend_from_slice(extra);
        Config::from_vars(vars).expect("valid config")
    }

    #[test]
    fn debug_output_redacts_every_secret() {
        let config = config_with(&[("BYTEBURROW__REVERSE_GEOCODE_API_KEY", "geo-key-secret-123")]);
        let debug = format!("{config:?}");

        for secret in [
            "db-pass-xyz",
            "postgres://",
            TEST_SECRET_KEY,
            "geo-key-secret-123",
        ] {
            assert!(!debug.contains(secret), "Debug leaks {secret}: {debug}");
        }
        // Non-secret fields stay visible for diagnostics.
        assert!(debug.contains("server_addr"));
    }

    #[test]
    fn missing_secret_key_fails_with_clear_error() {
        let err = Config::from_vars([("BYTEBURROW__DATABASE_URL", "postgres://x")])
            .expect_err("secret_key is required");
        assert!(format!("{err:#}").contains("secret_key"), "{err:#}");
    }

    #[test]
    fn short_secret_key_fails_without_echoing_it() {
        let err = Config::from_vars([
            ("BYTEBURROW__DATABASE_URL", "postgres://x"),
            ("BYTEBURROW__SECRET_KEY", "c2hvcnQta2V5"),
        ])
        .expect_err("16-byte key must be rejected");
        let msg = format!("{err:#}");
        assert!(msg.contains("openssl rand -base64 32"), "{msg}");
        assert!(!msg.contains("c2hvcnQta2V5"), "{msg}");
    }

    #[test]
    fn removed_plugin_settings_are_ignored() {
        // Removed with #88; stale variables must not break startup.
        let config = config_with(&[
            ("BYTEBURROW__PLUGIN_DIR", "/opt/plugins"),
            ("BYTEBURROW__PLUGIN__OLLAMA_URL", "http://ollama:11434"),
        ]);
        let debug = format!("{config:?}");
        assert!(!debug.contains("plugin"), "{debug}");
    }

    fn database_url_from(vars: &[(&str, &str)]) -> anyhow::Result<SecretString> {
        let map: HashMap<String, String> = vars
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        Config::database_url_from_source(Config::environment().source(Some(map)))
    }

    #[test]
    fn database_url_alone_needs_no_secret_key() {
        use secrecy::ExposeSecret;
        let url = database_url_from(&[("BYTEBURROW__DATABASE_URL", "postgres://u:pw@h/db")])
            .expect("only the URL is required");
        assert_eq!(url.expose_secret(), "postgres://u:pw@h/db");
    }

    #[test]
    fn missing_database_url_is_a_clear_error() {
        let err = database_url_from(&[("BYTEBURROW__SECRET_KEY", "not-base64-secret")])
            .expect_err("database_url is required");
        let msg = format!("{err:#}");
        assert!(msg.contains("database_url"), "{msg}");
        assert!(!msg.contains("not-base64-secret"), "{msg}");
    }

    #[test]
    fn salt_is_no_longer_a_setting() {
        // Removed with ADR 0009; a stale variable is ignored, not required.
        let config = config_with(&[("BYTEBURROW__SALT", "old")]);
        assert!(!format!("{config:?}").contains("salt"));
    }
}
