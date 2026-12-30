//! The rustls configuration of every HTTPS bucket: the `ring` provider
//! (core's; no aws-lc-rs C build) and the system's trust store plus the
//! Mozilla roots — a private CA installed on the host (a self-hosted
//! Garage) is trusted as before #131, and a host without a CA bundle (a
//! bare router) still reaches public endpoints.

use rustls::{ClientConfig, RootCertStore};
use std::sync::{Arc, OnceLock};

use crate::{Error, Result};

static CONFIG: OnceLock<std::result::Result<ClientConfig, String>> = OnceLock::new();

/// Built once per process (the trust store is read from disk then).
pub(super) fn config() -> Result<ClientConfig> {
    CONFIG
        .get_or_init(build)
        .clone()
        .map_err(|e| Error::transport(format!("TLS setup: {e}")))
}

fn build() -> std::result::Result<ClientConfig, String> {
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let native = rustls_native_certs::load_native_certs();
    for e in &native.errors {
        tracing::debug!(error = %e, "Reading a system CA certificate failed");
    }
    let (added, _) = roots.add_parsable_certificates(native.certs);
    tracing::debug!(added, "System CA certificates trusted for S3");
    // `ring` is deprecated in rustls 0.23.48 only for lacking post-quantum
    // key exchange; it keeps this crate off aws-lc-rs.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    Ok(ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .with_root_certificates(roots)
        .with_no_client_auth())
}
