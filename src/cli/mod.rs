//! The `byteburrow` command line (#108): one binary that runs the server by
//! default and carries the migration and administration subcommands.
//!
//! Each command loads only the configuration it needs: `openapi` none at
//! all (it runs in the frontend build), `migrate`, `db`, `user` and
//! `fixtures` only `BYTEBURROW__DATABASE_URL`, `serve`, `face` and `photo`
//! the full [`crate::config::Config`].

use clap::{Parser, Subcommand};

mod confirm;
mod db;
mod face;
mod migrate;
mod photo;
mod serve;
mod user;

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

/// Run the parsed command line.
pub async fn run(cli: Cli) -> anyhow::Result<()> {
    let command = cli.command.unwrap_or(Command::Serve);
    if let Some((confirm, action)) = command.destructive() {
        confirm.check(&action)?;
    }
    match command {
        Command::Serve => serve::run().await,
        Command::Migrate { command } => migrate::run(command.unwrap_or_default()).await,
        Command::User { command } => user::run(command).await,
        Command::Face { command } => face::run(command).await,
        Command::Photo { command } => photo::run(command).await,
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
    /// terminal): `fixtures` and the data-dropping migrations. Returns the
    /// gate and a description of what it guards.
    pub(crate) fn destructive(&self) -> Option<(&Confirm, String)> {
        match self {
            Self::Fixtures { confirm } => Some((
                confirm,
                "drop every table and reseed the database with fixtures".into(),
            )),
            Self::Migrate { command: Some(m) } => m.destructive(),
            _ => None,
        }
    }
}

/// A database connection: DB-only commands pass
/// [`crate::config::Config::database_url_from_env`] (no `SECRET_KEY` or
/// other settings needed), the rest `&config.database_url`.
async fn connect(url: &secrecy::SecretString) -> anyhow::Result<sea_orm::DatabaseConnection> {
    use anyhow::Context;
    crate::connect(url)
        .await
        .context("failed to connect to the database")
}

/// DB-only connection from `BYTEBURROW__DATABASE_URL` alone.
async fn connect_from_env() -> anyhow::Result<sea_orm::DatabaseConnection> {
    connect(&crate::config::Config::database_url_from_env()?).await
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
