//! The worker's own configuration, from `BYTEBURROW_WORKER__*` environment
//! variables (and a `.env` file). The worker needs no core config: only
//! where core is and its own token (ADR 0010 decision 3).

use std::time::Duration;

use anyhow::{Context, bail};
use secrecy::{ExposeSecret, SecretString};

use crate::api::{TOKEN_PREFIX, WS_PATH};
use crate::llm::LlmSettings;
use std::path::PathBuf;

use crate::ops::{FaceSettings, ThumbnailSettings};

const PREFIX: &str = "BYTEBURROW_WORKER__";

/// Defaults.
const DEFAULT_CAPACITY: u32 = 2;
const MAX_CAPACITY: u32 = 64;
const DEFAULT_RECONNECT_MIN_SECS: u64 = 1;
const DEFAULT_RECONNECT_MAX_SECS: u64 = 60;
const DEFAULT_LLM_TIMEOUT_SECS: u64 = 60;

/// Parsed worker configuration. The token is a [`SecretString`]: `Debug`
/// redacts it and nothing logs it.
pub struct WorkerConfig {
    /// `ws://…` / `wss://…` URL of core's control channel.
    pub ws_url: String,
    /// `http://…` / `https://…` base URL for the data requests.
    pub http_base: String,
    pub token: SecretString,
    /// Tasks run at once (`CAPACITY`, default 2, 1–64).
    pub capacity: u32,
    /// Reconnect backoff: doubles from `min` up to `max`.
    pub reconnect_min: Duration,
    pub reconnect_max: Duration,
    /// The `thumbnails` op's pixel limit and WebP quality
    /// (`THUMBNAIL_MAX_PIXELS`, default 100 000 000; `THUMBNAIL_QUALITY`,
    /// 1–100, default 80).
    pub thumbnails: ThumbnailSettings,
    /// The `faces` op's model files (`MODEL_DIR`, default
    /// `$XDG_CACHE_HOME/byteburrow-worker/models`, else
    /// `~/.cache/byteburrow-worker/models`; `FACE_DETECT_MODEL`,
    /// `FACE_EMBED_MODEL`, `FACEONNX_MODEL` override single files).
    pub faces: FaceSettings,
    /// The `analyze` op's keyword LLM (`LLM_URL` — unset: colours only —,
    /// `LLM_MODEL`, `LLM_API_KEY`, `LLM_TIMEOUT_SECS`, default 60).
    pub llm: Option<LlmSettings>,
}

impl std::fmt::Debug for WorkerConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkerConfig")
            .field("ws_url", &self.ws_url)
            .field("http_base", &self.http_base)
            .field("token", &"[REDACTED]")
            .field("capacity", &self.capacity)
            .field("reconnect_min", &self.reconnect_min)
            .field("reconnect_max", &self.reconnect_max)
            .field("thumbnails", &self.thumbnails)
            .field("faces", &self.faces)
            .field("llm", &self.llm)
            .finish()
    }
}

impl WorkerConfig {
    /// Read the process environment (after loading `.env`).
    pub fn from_env() -> anyhow::Result<Self> {
        dotenvy::dotenv().ok();
        Self::from_vars(std::env::vars())
    }

    /// Read `BYTEBURROW_WORKER__<NAME>` entries of `vars`; others are ignored.
    pub fn from_vars(vars: impl IntoIterator<Item = (String, String)>) -> anyhow::Result<Self> {
        let mut core_url = None;
        let mut token = None;
        let mut capacity = DEFAULT_CAPACITY;
        let mut min = DEFAULT_RECONNECT_MIN_SECS;
        let mut max = DEFAULT_RECONNECT_MAX_SECS;
        let mut thumbnails = ThumbnailSettings::default();
        let mut quality = thumbnails.quality as u32;
        let (mut model_dir, mut xdg_cache, mut home) = (None, None, None);
        let (mut detect_model, mut embed_model, mut faceonnx_model) = (None, None, None);
        let (mut llm_url, mut llm_model, mut llm_key) = (None, None, None);
        let mut llm_timeout = DEFAULT_LLM_TIMEOUT_SECS;
        for (key, value) in vars {
            match key.as_str() {
                "XDG_CACHE_HOME" => xdg_cache = Some(PathBuf::from(&value)),
                "HOME" => home = Some(PathBuf::from(&value)),
                _ => {}
            }
            let Some(name) = key.strip_prefix(PREFIX) else {
                continue;
            };
            match name {
                "CORE_URL" => core_url = Some(value),
                "TOKEN" => token = Some(SecretString::from(value)),
                "CAPACITY" => capacity = number(name, &value)?,
                "RECONNECT_MIN_SECS" => min = number(name, &value)?,
                "RECONNECT_MAX_SECS" => max = number(name, &value)?,
                "THUMBNAIL_MAX_PIXELS" => thumbnails.max_pixels = number(name, &value)?,
                "THUMBNAIL_QUALITY" => quality = number(name, &value)?,
                "MODEL_DIR" => model_dir = path(&value),
                "FACE_DETECT_MODEL" => detect_model = path(&value),
                "FACE_EMBED_MODEL" => embed_model = path(&value),
                "FACEONNX_MODEL" => faceonnx_model = path(&value),
                "LLM_URL" => llm_url = non_empty(&value),
                "LLM_MODEL" => llm_model = non_empty(&value),
                "LLM_API_KEY" => {
                    llm_key = non_empty(&value).map(SecretString::from);
                }
                "LLM_TIMEOUT_SECS" => llm_timeout = number(name, &value)?,
                // The value is not echoed: it could be a misplaced secret.
                _ => bail!("unknown setting {PREFIX}{name}"),
            }
        }
        let core_url = core_url.with_context(|| format!("{PREFIX}CORE_URL is required"))?;
        let token = token.with_context(|| format!("{PREFIX}TOKEN is required"))?;
        if !token.expose_secret().starts_with(TOKEN_PREFIX) {
            bail!("{PREFIX}TOKEN is not a worker token (expected the {TOKEN_PREFIX} prefix)");
        }
        if !(1..=MAX_CAPACITY).contains(&capacity) {
            bail!("{PREFIX}CAPACITY must be 1–{MAX_CAPACITY}");
        }
        if min == 0 || max < min {
            bail!("{PREFIX}RECONNECT_MIN_SECS must be ≥ 1 and ≤ RECONNECT_MAX_SECS");
        }
        if thumbnails.max_pixels == 0 {
            bail!("{PREFIX}THUMBNAIL_MAX_PIXELS must be ≥ 1");
        }
        if !(1..=100).contains(&quality) {
            bail!("{PREFIX}THUMBNAIL_QUALITY must be 1–100");
        }
        if llm_timeout == 0 {
            bail!("{PREFIX}LLM_TIMEOUT_SECS must be ≥ 1");
        }
        thumbnails.quality = quality as f32;
        let llm = llm_url
            .map(|url| {
                if !url.starts_with("http://") && !url.starts_with("https://") {
                    bail!("{PREFIX}LLM_URL must start with http:// or https://");
                }
                Ok(LlmSettings {
                    url,
                    model: llm_model,
                    api_key: llm_key,
                    timeout: Duration::from_secs(llm_timeout),
                })
            })
            .transpose()?;
        let (ws_url, http_base) = urls(&core_url)?;
        // No directory at all only costs the `faces` op (it reports why).
        let model_dir = model_dir
            .or_else(|| {
                xdg_cache
                    .filter(|p| p.is_absolute())
                    .map(|p| p.join(CACHE_SUBDIR))
            })
            .or_else(|| home.map(|h| h.join(".cache").join(CACHE_SUBDIR)));
        let faces = FaceSettings {
            model_dir,
            detect_model,
            embed_model,
            faceonnx_model,
            max_pixels: thumbnails.max_pixels,
        };
        Ok(Self {
            ws_url,
            http_base,
            token,
            capacity,
            reconnect_min: Duration::from_secs(min),
            reconnect_max: Duration::from_secs(max),
            thumbnails,
            faces,
            llm,
        })
    }
}

/// The model cache below the XDG cache directory.
const CACHE_SUBDIR: &str = "byteburrow-worker/models";

/// A text setting; empty = unset.
fn non_empty(value: &str) -> Option<String> {
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_string())
}

/// A path setting; empty = unset.
fn path(value: &str) -> Option<PathBuf> {
    let value = value.trim();
    (!value.is_empty()).then(|| PathBuf::from(value))
}

fn number<T: std::str::FromStr>(name: &str, value: &str) -> anyhow::Result<T> {
    value
        .trim()
        .parse()
        .ok()
        .with_context(|| format!("{PREFIX}{name} must be a non-negative integer"))
}

/// The control-channel URL and the data base URL for a core URL given as
/// `http(s)://` or `ws(s)://` (TLS on both channels or on neither).
fn urls(core_url: &str) -> anyhow::Result<(String, String)> {
    let core_url = core_url.trim().trim_end_matches('/');
    let (tls, rest) = if let Some(rest) = core_url.strip_prefix("https://") {
        (true, rest)
    } else if let Some(rest) = core_url.strip_prefix("wss://") {
        (true, rest)
    } else if let Some(rest) = core_url.strip_prefix("http://") {
        (false, rest)
    } else if let Some(rest) = core_url.strip_prefix("ws://") {
        (false, rest)
    } else {
        bail!("{PREFIX}CORE_URL must start with http://, https://, ws:// or wss://");
    };
    if rest.is_empty() {
        bail!("{PREFIX}CORE_URL has no host");
    }
    let (ws, http) = if tls {
        ("wss", "https")
    } else {
        ("ws", "http")
    };
    Ok((
        format!("{ws}://{rest}{WS_PATH}"),
        format!("{http}://{rest}"),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars(extra: &[(&str, &str)]) -> Vec<(String, String)> {
        let mut v = vec![
            (format!("{PREFIX}CORE_URL"), "https://core.lan:3000/".into()),
            (format!("{PREFIX}TOKEN"), "bbwrk_supersecret".into()),
            ("UNRELATED".into(), "x".into()),
            ("HOME".into(), "/home/w".into()),
        ];
        v.extend(
            extra
                .iter()
                .map(|(k, val)| (format!("{PREFIX}{k}"), val.to_string())),
        );
        v
    }

    #[test]
    fn defaults_and_tls_urls() {
        let c = WorkerConfig::from_vars(vars(&[])).unwrap();
        assert_eq!(c.ws_url, "wss://core.lan:3000/api/worker/ws");
        assert_eq!(c.http_base, "https://core.lan:3000");
        assert_eq!(c.capacity, DEFAULT_CAPACITY);
        assert_eq!(c.reconnect_min, Duration::from_secs(1));
        assert_eq!(c.reconnect_max, Duration::from_secs(60));
        assert_eq!(c.thumbnails, ThumbnailSettings::default());
        let tuned = WorkerConfig::from_vars(vars(&[
            ("THUMBNAIL_MAX_PIXELS", "4000000"),
            ("THUMBNAIL_QUALITY", "65"),
        ]))
        .unwrap();
        assert_eq!(tuned.thumbnails.max_pixels, 4_000_000);
        assert_eq!(tuned.thumbnails.quality, 65.0);
    }

    #[test]
    fn face_models_default_to_the_cache_and_take_overrides() {
        let c = WorkerConfig::from_vars(vars(&[])).unwrap();
        let cache = PathBuf::from("/home/w/.cache/byteburrow-worker/models");
        assert_eq!(c.faces.model_dir, Some(cache));
        assert_eq!(c.faces.faceonnx_model, None);
        let mut xdg = vars(&[("FACEONNX_MODEL", "/m/resnet27.onnx")]);
        xdg.push(("XDG_CACHE_HOME".into(), "/var/cache".into()));
        let c = WorkerConfig::from_vars(xdg).unwrap();
        assert_eq!(
            c.faces.model_dir,
            Some(PathBuf::from("/var/cache/byteburrow-worker/models"))
        );
        assert_eq!(
            c.faces.faceonnx_model,
            Some(PathBuf::from("/m/resnet27.onnx"))
        );
        let c = WorkerConfig::from_vars(vars(&[
            ("MODEL_DIR", "/models"),
            ("FACE_DETECT_MODEL", "/own/yunet.onnx"),
            ("FACE_EMBED_MODEL", ""),
        ]))
        .unwrap();
        assert_eq!(c.faces.model_dir, Some(PathBuf::from("/models")));
        assert_eq!(c.faces.detect_model, Some(PathBuf::from("/own/yunet.onnx")));
        assert_eq!(c.faces.embed_model, None, "empty is unset");
        let homeless: Vec<_> = vars(&[]).into_iter().filter(|(k, _)| k != "HOME").collect();
        let c = WorkerConfig::from_vars(homeless).unwrap();
        assert_eq!(c.faces.model_dir, None, "only the faces op needs it");
    }

    #[test]
    fn the_llm_is_optional_and_its_key_never_shows() {
        assert!(WorkerConfig::from_vars(vars(&[])).unwrap().llm.is_none());
        let c = WorkerConfig::from_vars(vars(&[
            ("LLM_URL", "http://127.0.0.1:8080/v1"),
            ("LLM_API_KEY", "sk-llm-secret"),
        ]))
        .unwrap();
        let llm = c.llm.as_ref().expect("configured");
        assert_eq!(llm.url, "http://127.0.0.1:8080/v1");
        assert_eq!(llm.model, None);
        assert_eq!(llm.timeout, Duration::from_secs(60));
        assert_eq!(
            llm.api_key.as_ref().unwrap().expose_secret(),
            "sk-llm-secret"
        );
        assert!(!format!("{c:?}").contains("sk-llm-secret"));
        let c = WorkerConfig::from_vars(vars(&[
            ("LLM_URL", "https://llm.lan/v1"),
            ("LLM_MODEL", "qwen2.5-vl"),
            ("LLM_TIMEOUT_SECS", "15"),
            ("LLM_API_KEY", ""),
        ]))
        .unwrap();
        let llm = c.llm.expect("configured");
        assert_eq!(llm.model.as_deref(), Some("qwen2.5-vl"));
        assert_eq!(llm.timeout, Duration::from_secs(15));
        assert!(llm.api_key.is_none(), "empty is unset");
        assert!(
            WorkerConfig::from_vars(vars(&[("LLM_URL", "")]))
                .unwrap()
                .llm
                .is_none()
        );
        for bad in [
            vars(&[("LLM_URL", "llm.lan:8080")]),
            vars(&[("LLM_URL", "http://h/v1"), ("LLM_TIMEOUT_SECS", "0")]),
            vars(&[("LLM_TIMEOUT_SECS", "soon")]),
            vars(&[("LLM_API_KEY_FILE", "/run/secrets/k")]),
        ] {
            assert!(WorkerConfig::from_vars(bad).is_err());
        }
    }

    #[test]
    fn plain_and_ws_schemes_map_to_each_other() {
        assert_eq!(
            urls("ws://10.0.0.1:3000").unwrap(),
            (
                "ws://10.0.0.1:3000/api/worker/ws".into(),
                "http://10.0.0.1:3000".into()
            )
        );
        assert_eq!(urls("wss://h").unwrap().1, "https://h");
        assert!(urls("ftp://h").is_err());
        assert!(urls("http://").is_err());
    }

    #[test]
    fn invalid_values_are_rejected() {
        for bad in [
            vars(&[("CAPACITY", "0")]),
            vars(&[("CAPACITY", "65")]),
            vars(&[("CAPACITY", "many")]),
            vars(&[("RECONNECT_MIN_SECS", "0")]),
            vars(&[("RECONNECT_MIN_SECS", "10"), ("RECONNECT_MAX_SECS", "5")]),
            vars(&[("TOKN", "typo")]),
            vars(&[("THUMBNAIL_MAX_PIXELS", "0")]),
            vars(&[("THUMBNAIL_QUALITY", "0")]),
            vars(&[("THUMBNAIL_QUALITY", "101")]),
            vars(&[("TOKEN", "bbapp_not-a-worker-token")]),
        ] {
            assert!(WorkerConfig::from_vars(bad).is_err());
        }
        let missing = vec![(format!("{PREFIX}TOKEN"), "bbwrk_x".to_string())];
        assert!(WorkerConfig::from_vars(missing).is_err());
    }

    #[test]
    fn debug_and_errors_never_show_the_token() {
        let c = WorkerConfig::from_vars(vars(&[])).unwrap();
        assert!(!format!("{c:?}").contains("supersecret"));
        let err = WorkerConfig::from_vars(vars(&[("TOKEN", "leaked-value")])).unwrap_err();
        assert!(!format!("{err:#}").contains("leaked-value"));
    }
}
