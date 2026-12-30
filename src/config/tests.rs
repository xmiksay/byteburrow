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
fn pool_and_runtime_defaults_fit_the_router() {
    let config = config_with(&[]);
    assert_eq!(config.db_max_connections, 4);
    assert_eq!(config.worker_threads, None);
    assert!(config.web_worker_threads() >= 1);
    let config = config_with(&[("BYTEBURROW__WORKER_THREADS", "2")]);
    assert_eq!(config.web_worker_threads(), 2);
}

#[test]
fn worker_grace_defaults_to_two_minutes() {
    assert_eq!(config_with(&[]).worker_grace_secs, 120);
    let config = config_with(&[("BYTEBURROW__WORKER_GRACE_SECS", "0")]);
    assert_eq!(config.worker_grace_secs, 0);
    let config = config_with(&[("BYTEBURROW__WORKER_GRACE_SECS", "60")]);
    assert_eq!(config.worker_grace_secs, 60);
    // Below twice the keepalive a connected worker would look gone.
    assert!(config_error(&[("BYTEBURROW__WORKER_GRACE_SECS", "20")]).contains("worker_grace_secs"));
}

fn config_error(extra: &[(&'static str, &'static str)]) -> String {
    let mut vars = base_vars();
    vars.extend_from_slice(extra);
    format!("{:#}", Config::from_vars(vars).expect_err("invalid config"))
}

#[test]
fn the_two_pools_split_the_budget() {
    let config = config_with(&[]);
    assert_eq!((config.task_pool_size(), config.web_pool_size()), (2, 2));
    let config = config_with(&[
        ("BYTEBURROW__DB_MAX_CONNECTIONS", "10"),
        ("BYTEBURROW__TASK_CONCURRENCY", "3"),
    ]);
    assert_eq!(config.task_pool_size(), 4);
    assert_eq!(
        config.task_pool_size() + config.web_pool_size(),
        config.db_max_connections
    );
    // Concurrency 0 runs one task, so its pool is sized for one.
    let config = config_with(&[("BYTEBURROW__TASK_CONCURRENCY", "0")]);
    assert_eq!(config.task_pool_size(), 2);
}

#[test]
fn the_web_pool_must_keep_two_connections() {
    let msg = config_error(&[("BYTEBURROW__DB_MAX_CONNECTIONS", "3")]);
    assert!(msg.contains("db_max_connections (3)"), "{msg}");
    assert!(msg.contains("web pool 1"), "{msg}");
    let msg = config_error(&[
        ("BYTEBURROW__DB_MAX_CONNECTIONS", "6"),
        ("BYTEBURROW__TASK_CONCURRENCY", "4"),
    ]);
    assert!(msg.contains("task_concurrency"), "{msg}");
    let config = config_with(&[
        ("BYTEBURROW__DB_MAX_CONNECTIONS", "7"),
        ("BYTEBURROW__TASK_CONCURRENCY", "4"),
    ]);
    assert_eq!(config.web_pool_size(), MIN_WEB_CONNECTIONS);
}

#[test]
fn zero_pool_or_worker_threads_are_rejected() {
    assert!(
        config_error(&[("BYTEBURROW__DB_MAX_CONNECTIONS", "0")]).contains("db_max_connections")
    );
    assert!(config_error(&[("BYTEBURROW__WORKER_THREADS", "0")]).contains("worker_threads"));
}

#[test]
fn salt_is_no_longer_a_setting() {
    // Removed with ADR 0009; a stale variable is ignored, not required.
    let config = config_with(&[("BYTEBURROW__SALT", "old")]);
    assert!(!format!("{config:?}").contains("salt"));
}

#[test]
fn face_settings_default_to_sface_with_its_own_threshold() {
    let config = config_with(&[]);
    assert_eq!(config.face, crate::face::FaceSettings::default());
    assert_eq!(config.face.active, crate::face::SFACE);
    assert!((config.face.params.threshold - 0.363).abs() < 1e-6);
    assert_eq!(config.face.queued, vec![crate::face::SFACE]);
}

#[test]
fn face_settings_take_a_model_extra_models_and_overrides() {
    let config = config_with(&[
        ("BYTEBURROW__FACE_MODEL", "faceonnx-recognition-resnet27"),
        (
            "BYTEBURROW__FACE_MODELS",
            "sface, faceonnx-recognition-resnet27",
        ),
        ("BYTEBURROW__FACE_MATCH_MARGIN", "0.1"),
    ]);
    assert_eq!(config.face.active, crate::face::FACEONNX);
    assert_eq!(
        config.face.queued,
        vec![crate::face::FACEONNX, crate::face::SFACE]
    );
    assert!(
        (config.face.params.threshold - 0.8).abs() < 1e-6,
        "model default"
    );
    assert!((config.face.params.margin - 0.1).abs() < 1e-6, "override");

    for (key, value) in [
        ("BYTEBURROW__FACE_MODEL", "arcface"),
        ("BYTEBURROW__FACE_MODELS", "sface,nope"),
        ("BYTEBURROW__FACE_MATCH_THRESHOLD", "3"),
    ] {
        let mut vars = base_vars();
        vars.push((key, value));
        assert!(Config::from_vars(vars).is_err(), "{key}={value}");
    }
}

#[test]
fn ftp_is_off_by_default_and_configured_by_address_ports_and_host() {
    assert!(config_with(&[]).ftp().expect("valid").is_none());
    assert!(
        config_with(&[("BYTEBURROW__FTP_ADDR", " ")])
            .ftp()
            .expect("valid")
            .is_none()
    );
    let (addr, settings) = config_with(&[("BYTEBURROW__FTP_ADDR", "0.0.0.0:2121")])
        .ftp()
        .expect("valid")
        .expect("enabled");
    assert_eq!(addr, "0.0.0.0:2121");
    assert_eq!(settings.passive_ports, 50000..=50009);
    assert_eq!(settings.passive_host, None);
    let (_, settings) = config_with(&[
        ("BYTEBURROW__FTP_ADDR", "0.0.0.0:2121"),
        ("BYTEBURROW__FTP_PASSIVE_PORTS", "40000-40003"),
        ("BYTEBURROW__FTP_PASSIVE_HOST", "192.168.1.1"),
    ])
    .ftp()
    .expect("valid")
    .expect("enabled");
    assert_eq!(settings.passive_ports, 40000..=40003);
    assert_eq!(settings.passive_host.as_deref(), Some("192.168.1.1"));
    assert!(
        config_error(&[
            ("BYTEBURROW__FTP_ADDR", "0.0.0.0:2121"),
            ("BYTEBURROW__FTP_PASSIVE_PORTS", "50009-50000"),
        ])
        .contains("ftp_passive_ports")
    );
}

#[test]
fn dlna_is_off_by_default_and_validated_when_on() {
    assert!(config_with(&[]).dlna().expect("valid").is_none());
    let settings = config_with(&[("BYTEBURROW__DLNA_ADDR", "0.0.0.0:8200")])
        .dlna()
        .expect("valid")
        .expect("enabled");
    assert_eq!(settings.addr, "0.0.0.0:8200");
    assert_eq!(settings.name, "ByteBurrow");
    assert_eq!(settings.announce_ip, None);
    let settings = config_with(&[
        ("BYTEBURROW__DLNA_ADDR", "0.0.0.0:8200"),
        ("BYTEBURROW__DLNA_NAME", "Living room"),
        ("BYTEBURROW__DLNA_ANNOUNCE_IP", "192.168.1.1"),
    ])
    .dlna()
    .expect("valid")
    .expect("enabled");
    assert_eq!(settings.name, "Living room");
    assert_eq!(settings.announce_ip, Some([192, 168, 1, 1].into()));
    let mut vars = base_vars();
    vars.extend([
        ("BYTEBURROW__DLNA_ADDR", "0.0.0.0:8200"),
        ("BYTEBURROW__DLNA_ANNOUNCE_IP", "router.lan"),
    ]);
    let err = Config::from_vars(vars).expect_err("not an IPv4 address");
    assert!(format!("{err:#}").contains("dlna_announce_ip"), "{err:#}");
}
