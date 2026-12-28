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
    match cli.command.unwrap_or(Command::Serve) {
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
        Command::Fixtures { confirm } => {
            confirm.check("drop every table and reseed the database with fixtures")?;
            db::fixtures().await
        }
    }
}

/// A connection for the DB-only commands, from `BYTEBURROW__DATABASE_URL`
/// alone (no `SECRET_KEY` or other settings needed).
async fn connect_db_only() -> anyhow::Result<sea_orm::DatabaseConnection> {
    use anyhow::Context;
    let url = crate::config::Config::database_url_from_env()?;
    crate::connect(&url)
        .await
        .context("failed to connect to the database")
}

/// A connection from the full configuration (see [`load_config`]).
async fn connect(config: &crate::config::Config) -> anyhow::Result<sea_orm::DatabaseConnection> {
    use anyhow::Context;
    crate::db_connect(config)
        .await
        .context("failed to connect to the database")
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
