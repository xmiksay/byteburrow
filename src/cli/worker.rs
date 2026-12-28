//! `byteburrow worker add|list|revoke` — processing-worker credentials
//! (#118), the CLI twin of `/api/admin/workers`.

use anyhow::{Context, anyhow, bail};
use clap::Subcommand;
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder};
use secrecy::ExposeSecret;
use uuid::Uuid;

use super::Confirm;
use crate::entity::worker;

#[derive(Debug, Subcommand)]
pub enum WorkerCommand {
    /// Add a worker and print its token (shown once)
    Add {
        /// Unique name of the worker (e.g. the host it runs on)
        name: String,
    },
    /// List the workers
    List,
    /// Revoke a worker: delete its token, return its tasks to the queue (a
    /// connected worker is dropped within ~30 s)
    Revoke {
        /// Worker name or id
        worker: String,
        #[command(flatten)]
        confirm: Confirm,
    },
}

impl WorkerCommand {
    pub(super) fn destructive(&self) -> Option<(&Confirm, String)> {
        match self {
            Self::Revoke { worker, confirm } => {
                Some((confirm, format!("revoke worker '{worker}'")))
            }
            _ => None,
        }
    }
}

pub async fn run(command: WorkerCommand) -> anyhow::Result<()> {
    // The token hash needs SECRET_KEY: the full config.
    let config = super::load_config()?;
    let db = super::connect(&config.database_url, super::CLI_MAX_CONNECTIONS).await?;
    match command {
        WorkerCommand::Add { name } => add(&db, name).await,
        WorkerCommand::List => list(&db).await,
        WorkerCommand::Revoke { worker, .. } => {
            let found = find(&db, &worker).await?;
            crate::web::worker::admin::revoke(&db, found.id)
                .await
                .context("revoking the worker")?;
            println!("✓ Worker '{}' revoked", found.name);
            Ok(())
        }
    }
}

async fn add(db: &DatabaseConnection, name: String) -> anyhow::Result<()> {
    let name = crate::web::app_password::validate_name(&name)
        .map_err(|_| anyhow!("Invalid name: must be 1–100 characters"))?;
    if find_by_name(db, &name).await?.is_some() {
        bail!("Worker '{name}' already exists");
    }
    let (row, token) = crate::auth::worker::create(db, name, None)
        .await
        .map_err(|e| anyhow!("creating the worker failed: {e:?}"))?;
    println!("✓ Worker '{}' created ({})", row.name, row.id);
    println!("  Token (shown once — set it as BYTEBURROW_WORKER__TOKEN):");
    println!("{}", token.expose_secret());
    Ok(())
}

async fn list(db: &DatabaseConnection) -> anyhow::Result<()> {
    let workers = worker::Entity::find()
        .order_by_asc(worker::Column::Id)
        .all(db)
        .await
        .context("listing workers")?;
    if workers.is_empty() {
        println!("No workers.");
        return Ok(());
    }
    println!("\n{:<36} {:<30} {:<25}", "ID", "Name", "Last seen");
    println!("{}", "-".repeat(92));
    for w in workers {
        let seen = w
            .last_seen_at
            .map_or_else(|| "never".to_string(), |t| t.to_rfc3339());
        println!("{:<36} {:<30} {:<25}", w.id.to_string(), w.name, seen);
    }
    println!();
    Ok(())
}

async fn find_by_name(
    db: &DatabaseConnection,
    name: &str,
) -> anyhow::Result<Option<worker::Model>> {
    worker::Entity::find()
        .filter(worker::Column::Name.eq(name))
        .one(db)
        .await
        .context("looking the worker up")
}

/// By id when `key` is a UUID naming a worker, else by name.
async fn find(db: &DatabaseConnection, key: &str) -> anyhow::Result<worker::Model> {
    if let Ok(id) = key.parse::<Uuid>()
        && let Some(found) = worker::Entity::find_by_id(id)
            .one(db)
            .await
            .context("looking the worker up")?
    {
        return Ok(found);
    }
    find_by_name(db, key)
        .await?
        .ok_or_else(|| anyhow!("Worker '{key}' not found"))
}
