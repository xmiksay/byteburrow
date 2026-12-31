//! `byteburrow serve` (the default command): migrations, then the web
//! server, the inotify reconciler, the task runner and — when
//! `BYTEBURROW__FTP_ADDR` is set — the FTP drop server and — when
//! `BYTEBURROW__DLNA_ADDR` is set — the UPnP/DLNA media server.

use crate::{inotify::InotifyHandler, job::TaskRunner, migration::Migrator};
use anyhow::Context;
use sea_orm_migration::MigratorTrait;
use std::sync::Arc;
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};

/// The log filter without `RUST_LOG`. libunftp's records come through
/// `ftp::log` under their own target, never naming the raw FTP username;
/// libunftp's spans carry it in their fields, so they stay off (#129).
pub const DEFAULT_LOG_FILTER: &str = "byteburrow=debug,tower_http=debug,sea_orm=info,sqlx=warn,\
     libunftp=off,byteburrow::ftp::libunftp=info";

pub async fn run(config: crate::config::Config) -> anyhow::Result<()> {
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| DEFAULT_LOG_FILTER.into()),
        )
        .with(tracing_subscriber::fmt::layer())
        .init();

    tracing::info!(
        worker_threads = config.web_worker_threads(),
        db_max_connections = config.db_max_connections,
        web_pool = config.web_pool_size(),
        task_pool = config.task_pool_size(),
        "Runtime and pool sizes"
    );
    // The web runtime's pool; the task runner opens its own (see below).
    let db = super::connect(&config.database_url, config.web_pool_size()).await?;

    crate::migration::ensure_not_pre_baseline(&db)
        .await
        .context("failed to run migrations")?;
    Migrator::up(&db, None)
        .await
        .context("failed to run migrations")?;

    // New images get `faces` tasks for every queued model; a model queued
    // for the first time (or again, after a run without it) also gets them
    // for the images already stored.
    crate::face::set_queued_models(config.face.queued.clone());
    crate::job::queue::forget_face_backfills(&db, &config.face.queued)
        .await
        .context("dropping the backfills of unqueued face models")?;
    for model in &config.face.queued {
        crate::job::queue::enqueue_face_backfill(&db, model)
            .await
            .context("queueing the face task backfill")?;
    }
    // Images stored before `analyze` existed (#121), and audio and video
    // stored before `audio_meta` (#99), get it once.
    for kind in [
        crate::job::queue::KIND_ANALYZE_BACKFILL,
        crate::job::queue::KIND_AUDIO_META_BACKFILL,
    ] {
        crate::job::queue::enqueue_backfill(&db, kind)
            .await
            .with_context(|| format!("queueing the {kind} task"))?;
    }
    tracing::info!(active = %config.face.active.key(), params = ?config.face.params,
                   "Face recognition model");

    // Rehydrate the in-memory WebDAV lock map from the persisted `dav_lock`
    // table so locks survive a restart (C4 Part C).
    if let Err(e) = crate::web::dav::lock::load_active_locks(&db).await {
        tracing::warn!("Failed to reload WebDAV locks from DB: {e}");
    }

    // Chunked uploads abandoned while the server was down or idle.
    crate::web::nextcloud::chunk_store::spawn_sweep(db.clone());
    // Objects an overwriting S3 move set aside before a crash (ADR 0021).
    crate::storage::s3::spawn_recover(db.clone());

    // FTP drops (ADR 0018, #96): bound before anything else starts, so a
    // taken port is a startup error.
    let ftp = match config.ftp()? {
        Some((addr, settings)) => Some((crate::ftp::bind(&addr).await?, settings)),
        None => None,
    };
    let ftp_db = db.clone();
    let ftp_server = async move {
        match ftp {
            Some((listener, settings)) => {
                let limiter = crate::web::rate_limit::auth_failure_limiter();
                crate::ftp::serve(listener, settings, ftp_db, limiter).await
            }
            None => std::future::pending().await,
        }
    };

    // The UPnP/DLNA server (ADR 0022, #99): bound here too, so a taken
    // port is a startup error.
    let dlna = match config.dlna()? {
        Some(settings) => Some((crate::dlna::bind(&settings).await?, settings)),
        None => None,
    };
    let dlna_db = db.clone();
    let thumbnail_dir = std::path::PathBuf::from(&config.thumbnail_storage);
    let dlna_server = async move {
        match dlna {
            Some((bound, settings)) => {
                crate::dlna::serve(bound, settings, dlna_db, thumbnail_dir).await
            }
            None => std::future::pending().await,
        }
    };

    let notify_reload = Arc::new(tokio::sync::Notify::new());
    let inotify_handler = InotifyHandler::new(db.clone(), notify_reload.clone());

    // Run the task runner on a dedicated OS thread — it owns its own
    // low-priority current-thread tokio runtime and its own DB pool, and
    // claims tasks from the durable queue, so a busy runner never occupies a
    // web worker or a web connection.
    let runner = TaskRunner::new(
        config.database_url.clone(),
        config.task_pool_size(),
        config.task_concurrency,
    )
    .worker_grace(std::time::Duration::from_secs(config.worker_grace_secs))
    .spawn()
    .await?;

    // The main tokio runtime handles only the web server, the inotify
    // watcher, the FTP server and the DLNA server, keeping request handling
    // at normal OS priority. Any arm ending — the runner thread dying
    // included — is a failure, so a supervisor (procd respawn,
    // Restart=on-failure) restarts the server; only SIGTERM/SIGINT end it
    // cleanly, dropping the other arms (the DLNA server says SSDP byebye).
    tokio::select! {
        signal = shutdown_signal() => {
            tracing::info!(signal, "Shutting down");
            Ok(())
        }
        cause = runner.exited() => {
            tracing::error!(%cause, "Task runner exited");
            anyhow::bail!("task runner exited: {cause}")
        }
        _ = inotify_handler.run() => anyhow::bail!("inotify handler exited"),
        res = ftp_server => {
            res.context("FTP server failed")?;
            anyhow::bail!("FTP server exited")
        }
        res = dlna_server => {
            res.context("DLNA server failed")?;
            anyhow::bail!("DLNA server exited")
        }
        res = crate::web::run(config, db, notify_reload) => {
            res.context("web server failed")?;
            anyhow::bail!("web server exited")
        }
    }
}

/// The first SIGTERM or SIGINT (Ctrl-C), by name.
async fn shutdown_signal() -> &'static str {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => tokio::select! {
                _ = term.recv() => "SIGTERM",
                _ = tokio::signal::ctrl_c() => "SIGINT",
            },
            Err(e) => {
                tracing::warn!(error = %e, "cannot listen for SIGTERM");
                let _ = tokio::signal::ctrl_c().await;
                "SIGINT"
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
        "SIGINT"
    }
}
