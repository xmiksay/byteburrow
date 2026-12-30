//! The `byteburrow` command line (#108): one binary that runs the server by
//! default and carries the migration and administration subcommands.
//!
//! Each command loads only the configuration it needs: `openapi` none at
//! all (it runs in the frontend build), `migrate`, `db`, `user` and
//! `fixtures` only `BYTEBURROW__DATABASE_URL`, `serve`, `face`, `photo`,
//! `worker`, `ftp` and `storage` the full [`crate::config::Config`].

use anyhow::Context;
use clap::{Parser, Subcommand};

mod confirm;
mod db;
mod face;
mod ftp;
mod migrate;
mod photo;
mod serve;
mod storage;
mod user;
mod worker;

pub use confirm::Confirm;

#[derive(Debug, Parser)]
#[command(
    name = "byteburrow",
    version,
    about = "ByteBurrow - personal cloud server and admin CLI"
)]
pub struct Cli {
    /// Defaults to `serve`.
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Run the server (the default): web server, inotify reconciler and task
    /// runner. Applies pending migrations first.
    Serve,
    /// Database migrations (default: `up`)
    Migrate {
        #[command(subcommand)]
        command: Option<migrate::MigrateCommand>,
    },
    /// User management
    User {
        #[command(subcommand)]
        command: user::UserCommand,
    },
    /// Face references and matching
    Face {
        #[command(subcommand)]
        command: face::FaceCommand,
    },
    /// Photo library maintenance
    Photo {
        #[command(subcommand)]
        command: photo::PhotoCommand,
    },
    /// Processing-worker credentials
    Worker {
        #[command(subcommand)]
        command: worker::WorkerCommand,
    },
    /// FTP drops: upload-only FTP credentials for scanners (ADR 0018)
    Ftp {
        #[command(subcommand)]
        command: ftp::FtpCommand,
    },
    /// Storages: a local directory or an S3 bucket (ADR 0021)
    Storage {
        #[command(subcommand)]
        command: storage::StorageCommand,
    },
    /// Database checks
    Db {
        #[command(subcommand)]
        command: db::DbCommand,
    },
    /// Print the OpenAPI spec (JSON) to stdout — source for the TS client
    Openapi,
    /// Drop every table, reapply the migrations and seed the admin user +
    /// admin group (password `admin`). Destroys all data.
    Fixtures {
        #[command(flatten)]
        confirm: Confirm,
    },
}

/// Run the parsed command line on the runtime it needs: `serve` on a
/// multi-thread runtime sized by `BYTEBURROW__WORKER_THREADS`, every other
/// command on a current-thread one.
pub fn main(cli: Cli) -> anyhow::Result<()> {
    let command = cli.command.unwrap_or(Command::Serve);
    if let Some((confirm, action)) = command.destructive() {
        confirm.check(&action)?;
    }
    if matches!(command, Command::Serve) {
        // Config errors never carry secret values (see `Config::from_env`).
        let config = load_config().context("configuration error")?;
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(config.web_worker_threads())
            .thread_name("byteburrow-web")
            .enable_all()
            .build()
            .context("failed to create the web runtime")?;
        let result = runtime.block_on(serve::run(config));
        // A clean stop (SIGTERM) must not hang on a blocking task.
        runtime.shutdown_timeout(std::time::Duration::from_secs(5));
        return result;
    }
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("failed to create the runtime")?
        .block_on(run(command))
}

async fn run(command: Command) -> anyhow::Result<()> {
    match command {
        Command::Serve => anyhow::bail!("`serve` runs on its own runtime (see `main`)"),
        Command::Migrate { command } => migrate::run(command.unwrap_or_default()).await,
        Command::User { command } => user::run(command).await,
        Command::Face { command } => face::run(command).await,
        Command::Photo { command } => photo::run(command).await,
        Command::Worker { command } => worker::run(command).await,
        Command::Ftp { command } => ftp::run(command).await,
        Command::Storage { command } => storage::run(command).await,
        Command::Db { command } => db::run(command).await,
        Command::Openapi => {
            println!("{}", crate::web::openapi_json());
            Ok(())
        }
        Command::Fixtures { .. } => db::fixtures().await,
    }
}

impl Command {
    /// The single list of commands that need `--yes` (or a typed `yes` on a
    /// terminal): `fixtures`, the data-dropping migrations, `worker
    /// revoke` and `ftp revoke`. Returns the gate and a description of what
    /// it guards.
    pub(crate) fn destructive(&self) -> Option<(&Confirm, String)> {
        match self {
            Self::Fixtures { confirm } => Some((
                confirm,
                "drop every table and reseed the database with fixtures".into(),
            )),
            Self::Migrate { command: Some(m) } => m.destructive(),
            Self::Worker { command } => command.destructive(),
            Self::Ftp { command } => command.destructive(),
            _ => None,
        }
    }
}

/// Pool size of the one-shot admin commands: they query sequentially.
const CLI_MAX_CONNECTIONS: u32 = 2;

/// A database connection: DB-only commands pass
/// [`crate::config::Config::database_url_from_env`] (no `SECRET_KEY` or
/// other settings needed), the rest `&config.database_url`; `serve` passes
/// its configured pool size, the admin commands [`CLI_MAX_CONNECTIONS`].
async fn connect(
    url: &secrecy::SecretString,
    max_connections: u32,
) -> anyhow::Result<sea_orm::DatabaseConnection> {
    crate::connect(url, max_connections)
        .await
        .context("failed to connect to the database")
}

/// DB-only connection from `BYTEBURROW__DATABASE_URL` alone.
async fn connect_from_env() -> anyhow::Result<sea_orm::DatabaseConnection> {
    connect(
        &crate::config::Config::database_url_from_env()?,
        CLI_MAX_CONNECTIONS,
    )
    .await
}

/// The full configuration, also installed as the process-wide `Config`
/// (library code such as the job helpers reads it).
fn load_config() -> anyhow::Result<crate::config::Config> {
    let config = crate::config::Config::from_env()?;
    crate::config::Config::set(std::sync::Arc::new(config.clone()));
    Ok(config)
}

#[cfg(test)]
mod tests;
