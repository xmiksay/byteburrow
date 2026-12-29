//! `byteburrow-worker`: connect to core and run what it assigns.
//! Configuration: `BYTEBURROW_WORKER__*` (see `worker/README.md`).

use std::process::ExitCode;

use byteburrow_worker::{client, config::WorkerConfig, ops};
use tracing_subscriber::{EnvFilter, layer::SubscriberExt, util::SubscriberInitExt};

fn main() -> ExitCode {
    tracing_subscriber::registry()
        .with(EnvFilter::try_from_default_env().unwrap_or_else(|_| "byteburrow_worker=info".into()))
        .with(tracing_subscriber::fmt::layer())
        .init();
    // rustls is built with more than one crypto provider in this workspace;
    // pick one explicitly so TLS client configs never have to guess.
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();

    let config = match WorkerConfig::from_env() {
        Ok(config) => config,
        Err(e) => {
            eprintln!("configuration error: {e:#}");
            return ExitCode::FAILURE;
        }
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            eprintln!("failed to create the runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    // A worker without its face models still serves the other ops.
    let faces = match ops::Faces::load(&config.faces) {
        Ok(faces) => Some(faces),
        Err(e) => {
            tracing::error!(error = %format!("{e:#}"), "Face models unavailable; not serving faces");
            None
        }
    };
    let ops = ops::all(config.thumbnails, faces);
    runtime.block_on(client::run(config, ops));
    ExitCode::SUCCESS
}
