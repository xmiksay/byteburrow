//! `byteburrow serve` (the default command): migrations, then the web
//! server, the inotify reconciler and the task runner.

use crate::{inotify::InotifyHandler, job::TaskRunner, migration::Migrator};
use anyhow::Context;
use sea_orm_migration::MigratorTrait;
use std::sync::Arc;
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};

pub async fn run(config: crate::config::Config) -> anyhow::Result<()> {
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
                "byteburrow=debug,tower_http=debug,sea_orm=info,sqlx=warn".into()
            }),
        )
        .with(tracing_subscriber::fmt::layer())
        .init();

    tracing::info!(
        worker_threads = config.web_worker_threads(),
        db_max_connections = config.db_max_connections,
        "Runtime and pool sizes"
    );
    let db = super::connect(&config.database_url, config.db_max_connections).await?;

    Migrator::up(&db, None)
        .await
        .context("failed to run migrations")?;

    // Rehydrate the in-memory WebDAV lock map from the persisted `dav_lock`
    // table so locks survive a restart (C4 Part C).
    if let Err(e) = crate::web::dav::lock::load_active_locks(&db).await {
        tracing::warn!("Failed to reload WebDAV locks from DB: {e}");
    }

    let task_runner = TaskRunner::new(db.clone(), config.task_concurrency)?;
    let notify_reload = Arc::new(tokio::sync::Notify::new());
    let inotify_handler = InotifyHandler::new(db.clone(), notify_reload.clone());

    // Run the task runner on a dedicated OS thread — it owns its own
    // low-priority current-thread tokio runtime and claims tasks from the
    // durable queue, so a busy runner never occupies a web worker (it must
    // still yield often: see the pool coupling in `TaskRunner`).
    std::thread::Builder::new()
        .name("job-runner".into())
        .spawn(move || task_runner.run())
        .context("failed to spawn the job runner thread")?;

    // The main tokio runtime handles only the web server and inotify
    // watcher, keeping request handling at normal OS priority.
    // Either arm ending is a failure, so a supervisor (Restart=on-failure)
    // restarts the server.
    tokio::select! {
        _ = inotify_handler.run() => anyhow::bail!("inotify handler exited"),
        res = crate::web::run(config, db, notify_reload) => {
            res.context("web server failed")?;
            anyhow::bail!("web server exited")
        }
    }
}
