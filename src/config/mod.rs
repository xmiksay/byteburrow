use anyhow::Context;
use config::Environment;
use secrecy::SecretString;
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use crate::crypto::Keys;

static INSTANCE: OnceLock<Arc<Config>> = OnceLock::new();

/// Fewest connections the web pool may get: a request can hold one in a
/// transaction while another (auth, a second query) needs one.
pub const MIN_WEB_CONNECTIONS: u32 = 2;

/// Smallest non-zero `worker_grace_secs`: twice the interval at which a
/// connected worker's `last_seen_at` is refreshed (`web::worker` keepalive,
/// 30 s), so a connected worker never looks gone between two refreshes.
pub const MIN_WORKER_GRACE_SECS: u64 = 60;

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
    /// The active face embedding model (`FACE_MODEL`, a known model id;
    /// default `sface`): its embeddings decide (ADR 0020 decision 3).
    #[serde(default = "defaults::face_model")]
    pub face_model: String,
    /// More models to queue `faces` tasks for, comma-separated
    /// (`FACE_MODELS`, e.g. `faceonnx-recognition-resnet27` to compare):
    /// stored and indexed, used once made active.
    #[serde(default)]
    pub face_models: String,
    /// Minimum cosine similarity for a match with the active model; unset =
    /// the model's default ([`crate::face::default_params`]).
    #[serde(default)]
    pub face_match_threshold: Option<f32>,
    /// Minimum gap between the best contact's similarity and the best
    /// *different* contact's; unset = the model's default. `0` disables.
    #[serde(default)]
    pub face_match_margin: Option<f32>,
    /// Resolved from the four settings above when the config is loaded.
    #[serde(skip)]
    pub face: crate::face::FaceSettings,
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
    /// Connection budget of the process (ADR 0012: each pooled connection
    /// is a Postgres backend process), split into two pools: the task
    /// runner's ([`Self::task_pool_size`]) and the web runtime's (the rest,
    /// [`Self::web_pool_size`], at least [`MIN_WEB_CONNECTIONS`]).
    #[serde(default = "defaults::db_max_connections")]
    pub db_max_connections: u32,
    /// Worker threads of the web runtime; unset = one per CPU. The task
    /// runner has its own single-threaded runtime besides these.
    #[serde(default)]
    pub worker_threads: Option<usize>,
    /// Core's runner leaves `metadata` (EXIF) to the processing workers
    /// while one was connected within this many seconds; after that it runs
    /// the tasks itself (ADR 0010 amendment, #118). `0` never defers;
    /// otherwise at least [`MIN_WORKER_GRACE_SECS`].
    #[serde(default = "defaults::worker_grace_secs")]
    pub worker_grace_secs: u64,
    /// Listen address of the FTP drop server (ADR 0018, #96), e.g.
    /// `0.0.0.0:2121`; unset or empty = no FTP server ([`Self::ftp`]).
    #[serde(default)]
    pub ftp_addr: Option<String>,
    /// Passive data ports, `FIRST-LAST` (default `50000-50009`).
    #[serde(default = "defaults::ftp_passive_ports")]
    pub ftp_passive_ports: String,
    /// Address announced in `PASV` replies (IPv4 or DNS name); unset = the
    /// one the client reached the control connection on.
    #[serde(default)]
    pub ftp_passive_host: Option<String>,
    /// HTTP listen address of the UPnP/DLNA media server (ADR 0022, #99),
    /// e.g. `0.0.0.0:8200`; unset or empty = no DLNA server ([`Self::dlna`]).
    #[serde(default)]
    pub dlna_addr: Option<String>,
    /// The name TVs show for the server (default `ByteBurrow`).
    #[serde(default = "defaults::dlna_name")]
    pub dlna_name: String,
    /// IPv4 address put into SSDP `LOCATION` and used as the multicast
    /// interface; unset = the one routing to the SSDP group.
    #[serde(default)]
    pub dlna_announce_ip: Option<String>,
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
    pub fn face_model() -> String {
        "sface".to_string()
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
    pub fn db_max_connections() -> u32 {
        4
    }
    pub fn worker_grace_secs() -> u64 {
        120
    }
    pub fn ftp_passive_ports() -> String {
        "50000-50009".to_string()
    }
    pub fn dlna_name() -> String {
        "ByteBurrow".to_string()
    }
}

impl Config {
    pub fn get() -> Arc<Config> {
        INSTANCE.get().expect("Config not initialized").clone()
    }

    /// [`Self::get`] without the panic: `None` before [`Self::set`].
    pub fn try_get() -> Option<Arc<Config>> {
        INSTANCE.get().cloned()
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
        Ok(deserialize_source::<DatabaseOnly>(env)?.database_url)
    }

    fn environment() -> Environment {
        Environment::with_prefix("BYTEBURROW")
            .separator("__")
            .try_parsing(true)
    }

    fn from_source(env: Environment) -> anyhow::Result<Self> {
        let mut config: Self = deserialize_source(env)?;
        config.validate()?;
        config.face = crate::face::FaceSettings::resolve(
            &config.face_model,
            &config.face_models,
            config.face_match_threshold,
            config.face_match_margin,
        )
        .context("invalid configuration")?;
        Ok(config)
    }

    /// Cross-field checks serde cannot express.
    fn validate(&self) -> anyhow::Result<()> {
        if self.web_pool_size() < MIN_WEB_CONNECTIONS {
            anyhow::bail!(
                "invalid configuration: db_max_connections ({}) leaves the web pool {} connection(s) \
                 after the task runner's {} (task_concurrency + 1); it needs at least \
                 {MIN_WEB_CONNECTIONS} — raise db_max_connections or lower task_concurrency",
                self.db_max_connections,
                self.web_pool_size(),
                self.task_pool_size()
            );
        }
        if self.worker_threads == Some(0) {
            anyhow::bail!("invalid configuration: worker_threads must be at least 1");
        }
        if (1..MIN_WORKER_GRACE_SECS).contains(&self.worker_grace_secs) {
            anyhow::bail!(
                "invalid configuration: worker_grace_secs ({}) must be 0 or at least \
                 {MIN_WORKER_GRACE_SECS} (twice the worker keepalive)",
                self.worker_grace_secs
            );
        }
        self.ftp()?;
        self.dlna()?;
        Ok(())
    }

    /// The DLNA server's settings; `None` while `dlna_addr` is unset or
    /// empty (DLNA off).
    pub fn dlna(&self) -> anyhow::Result<Option<crate::dlna::DlnaSettings>> {
        crate::dlna::DlnaSettings::parse(
            self.dlna_addr.as_deref(),
            &self.dlna_name,
            self.dlna_announce_ip.as_deref(),
        )
    }

    /// The FTP server's listen address and settings; `None` while
    /// `ftp_addr` is unset or empty (FTP off).
    pub fn ftp(&self) -> anyhow::Result<Option<(String, crate::ftp::FtpSettings)>> {
        let Some(addr) = self
            .ftp_addr
            .as_deref()
            .map(str::trim)
            .filter(|a| !a.is_empty())
        else {
            return Ok(None);
        };
        let passive_ports = crate::ftp::parse_port_range(&self.ftp_passive_ports)
            .context("invalid configuration: ftp_passive_ports")?;
        let passive_host = self
            .ftp_passive_host
            .as_deref()
            .map(str::trim)
            .filter(|h| !h.is_empty())
            .map(str::to_string);
        Ok(Some((
            addr.to_string(),
            crate::ftp::FtpSettings {
                passive_ports,
                passive_host,
                max_upload_bytes: self.max_upload_bytes,
                idle_timeout_secs: crate::ftp::IDLE_SESSION_TIMEOUT_SECS,
                accept_timeout_secs: crate::ftp::PASSIVE_ACCEPT_TIMEOUT_SECS,
            },
        )))
    }

    /// The task runner's own pool: one connection per concurrent task plus
    /// one for claiming and lease renewals.
    pub fn task_pool_size(&self) -> u32 {
        u32::try_from(self.task_concurrency.max(1))
            .unwrap_or(u32::MAX)
            .saturating_add(1)
    }

    /// The web runtime's pool: [`Self::db_max_connections`] minus
    /// [`Self::task_pool_size`].
    pub fn web_pool_size(&self) -> u32 {
        self.db_max_connections
            .saturating_sub(self.task_pool_size())
    }

    /// Worker threads for the web runtime: [`Self::worker_threads`], else
    /// one per CPU.
    pub fn web_worker_threads(&self) -> usize {
        self.worker_threads.unwrap_or_else(|| {
            std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get)
        })
    }
}

/// Read `env` into `T`; errors name the setting, never a secret value.
fn deserialize_source<T: serde::de::DeserializeOwned>(env: Environment) -> anyhow::Result<T> {
    config::Config::builder()
        .add_source(env)
        .build()
        .context("failed to read configuration")?
        .try_deserialize()
        .context("invalid configuration")
}

/// A fixed, valid `BYTEBURROW__SECRET_KEY` (32 x `A`) for tests. Never use
/// it outside tests.
pub const TEST_SECRET_KEY: &str = "QUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUE=";

#[cfg(test)]
mod tests;
