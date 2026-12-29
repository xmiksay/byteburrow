//! `byteburrow-worker`: connect to core and run what it assigns.
//! Configuration: `BYTEBURROW_WORKER__*` (see `worker/README.md`).

use std::process::ExitCode;
use std::sync::Arc;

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
    // The face models load (downloading them on first start) off the
    // runtime, while the worker already serves its other ops; `faces` is
    // announced once they are ready. A worker without them keeps the rest.
    let llm = config.llm.as_ref().map(|settings| {
        tracing::info!("Keywords from the configured LLM");
        Arc::new(byteburrow_worker::llm::Llm::new(settings))
    });
    if llm.is_none() {
        tracing::info!("No LLM configured; analyze returns colours only");
    }
    let base = ops::all(config.thumbnails, llm, None);
    let (ops_tx, ops_rx) = tokio::sync::watch::channel(base.clone());
    let face_settings = config.faces.clone();
    std::thread::spawn(move || match ops::Faces::load(&face_settings) {
        Ok(faces) => {
            let mut ops = base;
            ops.push(Arc::new(faces));
            tracing::info!("Face models loaded; serving faces");
            let _ = ops_tx.send(ops);
        }
        Err(e) => {
            tracing::error!(error = %format!("{e:#}"), "Face models unavailable; not serving faces");
        }
    });
    runtime.block_on(client::run_watched(config, ops_rx));
    ExitCode::SUCCESS
}
