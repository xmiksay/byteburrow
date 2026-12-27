//! Migration CLI. Connects with the configured `BYTEBURROW__DATABASE_URL`
//! directly — sea-orm-migration's stock `run_cli` would need the URL in a
//! process-wide `DATABASE_URL` env var (and prints env values in `--help`).

use anyhow::Context;
use byteburrow::{config::Config, db_connect, migration::Migrator};
use clap::{Parser, Subcommand};
use sea_orm_migration::MigratorTrait;

#[derive(Parser)]
#[command(
    name = "byteburrow_migration",
    about = "ByteBurrow database migrations"
)]
struct Cli {
    /// Defaults to `up` (apply all pending migrations).
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Apply pending migrations (all, or the next NUM)
    Up {
        #[arg(short, long)]
        num: Option<u32>,
    },
    /// Roll back applied migrations (the last NUM, default 1)
    Down {
        #[arg(short, long, default_value_t = 1)]
        num: u32,
    },
    /// Show the status of every migration
    Status,
    /// Drop all tables, then reapply every migration
    Fresh,
    /// Roll back every migration, then reapply them
    Refresh,
    /// Roll back every migration
    Reset,
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter("sea_orm_migration=info")
        .without_time()
        .init();

    if let Err(e) = run(Cli::parse()).await {
        eprintln!("Error: {e:#}");
        std::process::exit(1);
    }
}

async fn run(cli: Cli) -> anyhow::Result<()> {
    let config = Config::from_env()?;
    let db = db_connect(&config)
        .await
        .context("failed to connect to the database")?;

    match cli.command.unwrap_or(Command::Up { num: None }) {
        Command::Up { num } => Migrator::up(&db, num).await,
        Command::Down { num } => Migrator::down(&db, Some(num)).await,
        Command::Status => Migrator::status(&db).await,
        Command::Fresh => Migrator::fresh(&db).await,
        Command::Refresh => Migrator::refresh(&db).await,
        Command::Reset => Migrator::reset(&db).await,
    }
    .context("migration failed")
}
