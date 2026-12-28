//! `byteburrow migrate`. Connects with `BYTEBURROW__DATABASE_URL` directly —
//! sea-orm-migration's stock `run_cli` would need the URL in a process-wide
//! `DATABASE_URL` env var (and prints env values in `--help`).

use super::Confirm;
use crate::migration::Migrator;
use anyhow::Context;
use clap::Subcommand;
use sea_orm_migration::MigratorTrait;

#[derive(Debug, Subcommand)]
pub enum MigrateCommand {
    /// Apply pending migrations (all, or the next NUM)
    Up {
        #[arg(short, long)]
        num: Option<u32>,
    },
    /// Roll back applied migrations (the last NUM, default 1); drops their
    /// tables/columns
    Down {
        #[arg(short, long, default_value_t = 1)]
        num: u32,
        #[command(flatten)]
        confirm: Confirm,
    },
    /// Show the status of every migration
    Status,
    /// Drop all tables, then reapply every migration
    Fresh {
        #[command(flatten)]
        confirm: Confirm,
    },
    /// Roll back every migration, then reapply them
    Refresh {
        #[command(flatten)]
        confirm: Confirm,
    },
    /// Roll back every migration
    Reset {
        #[command(flatten)]
        confirm: Confirm,
    },
}

impl Default for MigrateCommand {
    fn default() -> Self {
        Self::Up { num: None }
    }
}

impl MigrateCommand {
    /// The confirmation gate and what it guards, for the data-dropping
    /// commands; `None` for `up` and `status`.
    pub(super) fn destructive(&self) -> Option<(&Confirm, String)> {
        match self {
            Self::Up { .. } | Self::Status => None,
            Self::Down { num, confirm } => {
                Some((confirm, format!("roll back the last {num} migration(s)")))
            }
            Self::Fresh { confirm } => Some((confirm, "drop every table".into())),
            Self::Refresh { confirm } | Self::Reset { confirm } => {
                Some((confirm, "roll back every migration".into()))
            }
        }
    }
}

pub async fn run(command: MigrateCommand) -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter("sea_orm_migration=info")
        .without_time()
        .init();

    // The `--yes` gate already ran in `cli::main` (`Command::destructive`).
    let db = super::connect_from_env().await?;
    // `fresh` drops everything first, so it is the way out of an old schema.
    if !matches!(command, MigrateCommand::Fresh { .. }) {
        crate::migration::ensure_not_pre_baseline(&db)
            .await
            .context("migration failed")?;
    }
    match command {
        MigrateCommand::Up { num } => Migrator::up(&db, num).await,
        MigrateCommand::Down { num, .. } => Migrator::down(&db, Some(num)).await,
        MigrateCommand::Status => Migrator::status(&db).await,
        MigrateCommand::Fresh { .. } => Migrator::fresh(&db).await,
        MigrateCommand::Refresh { .. } => Migrator::refresh(&db).await,
        MigrateCommand::Reset { .. } => Migrator::reset(&db).await,
    }
    .context("migration failed")
}
