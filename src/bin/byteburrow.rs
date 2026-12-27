use std::sync::Arc;

use byteburrow::{
    config::Config, db_connect, inotify::InotifyHandler, job::TaskRunner, migration::Migrator,
};
use sea_orm_migration::MigratorTrait;
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};

#[tokio::main]
async fn main() {
    // Initialize tracing
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
                "byteburrow=debug,tower_http=debug,sea_orm=info,sqlx=warn".into()
            }),
        )
        .with(tracing_subscriber::fmt::layer())
        .init();

    let config = match Config::from_env() {
        Ok(config) => config,
        Err(e) => {
            // `{:#}` prints the cause chain; config errors never carry secret
            // values (see `Config::from_env`).
            eprintln!("Configuration error: {e:#}");
            std::process::exit(1);
        }
    };
    Config::set(std::sync::Arc::new(config.clone()));
    let db = db_connect(&config)
        .await
        .expect("Failed to connect to database");

    // Run pending migrations
    Migrator::up(&db, None)
        .await
        .expect("Failed to run migrations");

    // Rehydrate the in-memory WebDAV lock map from the persisted `dav_lock`
    // table so locks survive a restart (C4 Part C).
    if let Err(e) = byteburrow::web::dav::util::load_active_locks(&db).await {
        tracing::warn!("Failed to reload WebDAV locks from DB: {e}");
    }

    let task_runner = TaskRunner::new(db.clone(), config.task_concurrency);
    let notify_reload = Arc::new(tokio::sync::Notify::new());
    let inotify_handler = InotifyHandler::new(db.clone(), notify_reload.clone());

    // Run the task runner on a dedicated OS thread — it owns its own
    // low-priority tokio runtime and claims tasks from the durable queue.
    std::thread::Builder::new()
        .name("job-runner".into())
        .spawn(move || task_runner.run())
        .expect("Failed to spawn job runner thread");

    // The main tokio runtime handles only the web server and inotify
    // watcher, keeping request handling at normal OS priority.
    tokio::select! {
        _ = inotify_handler.run() => tracing::warn!("Inotify handler exited"),
        res = byteburrow::web::run(config, db, notify_reload) => match res {
            Ok(()) => tracing::warn!("Web server exited"),
            Err(e) => tracing::error!("Web server failed: {e:#}"),
        },
    }
}
