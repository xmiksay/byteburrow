//! `byteburrow ftp add|list|revoke` — FTP drops (#96, ADR 0018), the CLI
//! twin of `/api/user/me/ftp-drops` (across every user).

use anyhow::{Context, anyhow};
use clap::Subcommand;
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder};
use secrecy::ExposeSecret;
use std::collections::HashMap;
use uuid::Uuid;

use super::Confirm;
use crate::entity::{ftp_drop, storage, user};
use crate::ftp::credential;
use crate::web::ApiError;

#[derive(Debug, Subcommand)]
pub enum FtpCommand {
    /// Add an FTP drop and print its password (shown once). The name is
    /// also the FTP username.
    Add {
        /// Drop name = FTP username (1-32 of a-z 0-9 . _ -)
        name: String,
        /// Owner: username or id (must be able to write the folder)
        #[arg(long)]
        user: String,
        /// Storage: name or id
        #[arg(long)]
        storage: String,
        /// Folder inside the storage (`/` = its root); must exist
        #[arg(long)]
        folder: String,
    },
    /// List every FTP drop
    List,
    /// Revoke an FTP drop: its FTP sessions are refused from the next
    /// command on
    Revoke {
        /// Drop name or id
        drop: String,
        #[command(flatten)]
        confirm: Confirm,
    },
}

impl FtpCommand {
    pub(super) fn destructive(&self) -> Option<(&Confirm, String)> {
        match self {
            Self::Revoke { drop, confirm } => Some((confirm, format!("revoke FTP drop '{drop}'"))),
            _ => None,
        }
    }
}

pub async fn run(command: FtpCommand) -> anyhow::Result<()> {
    // The password hash needs SECRET_KEY: the full config.
    let config = super::load_config()?;
    let db = super::connect(&config.database_url, super::CLI_MAX_CONNECTIONS).await?;
    match command {
        FtpCommand::Add {
            name,
            user,
            storage,
            folder,
        } => add(&db, &name, &user, &storage, &folder).await,
        FtpCommand::List => list(&db).await,
        FtpCommand::Revoke { drop, .. } => {
            let found = find(&db, &drop).await?;
            ftp_drop::Entity::delete_by_id(found.id)
                .exec(&db)
                .await
                .context("revoking the FTP drop")?;
            println!("✓ FTP drop '{}' revoked", found.name);
            Ok(())
        }
    }
}

/// The message of a refused request, for the terminal.
pub(super) fn api_err(e: ApiError) -> anyhow::Error {
    match e {
        ApiError::BadRequest { msg }
        | ApiError::Forbidden { msg }
        | ApiError::Conflict { msg }
        | ApiError::NotFoundMsg { msg }
        | ApiError::Unprocessable { msg } => anyhow!(msg),
        ApiError::NotFound { entity, id } => anyhow!("{entity} {id} not found"),
        other => anyhow!("the request failed: {other:?}"),
    }
}

async fn add(
    db: &DatabaseConnection,
    name: &str,
    owner: &str,
    storage_key: &str,
    folder: &str,
) -> anyhow::Result<()> {
    let owner = find_user(db, owner).await?;
    let stor = find_storage(db, storage_key).await?;
    let (row, password) = credential::create(db, owner.id, stor.id, folder, name)
        .await
        .map_err(api_err)?;
    println!(
        "✓ FTP drop '{}' created ({}) for {} on {}:/{}",
        row.name, row.id, owner.username, stor.name, row.folder
    );
    println!("  FTP username: {}", row.name);
    println!("  FTP password (shown once — enter it in the device now):");
    println!("{}", password.expose_secret());
    Ok(())
}

async fn list(db: &DatabaseConnection) -> anyhow::Result<()> {
    let drops = ftp_drop::Entity::find()
        .order_by_asc(ftp_drop::Column::Id)
        .find_also_related(storage::Entity)
        .all(db)
        .await
        .context("listing FTP drops")?;
    if drops.is_empty() {
        println!("No FTP drops.");
        return Ok(());
    }
    let users: HashMap<Uuid, String> = user::Entity::find()
        .all(db)
        .await
        .context("listing users")?
        .into_iter()
        .map(|u| (u.id, u.username))
        .collect();
    println!(
        "\n{:<36} {:<20} {:<16} {:<30} {:<25}",
        "ID", "Name", "User", "Storage:/folder", "Last used"
    );
    println!("{}", "-".repeat(131));
    for (d, s) in drops {
        let used = d
            .last_used_at
            .map_or_else(|| "never".to_string(), |t| t.to_rfc3339());
        let owner = users.get(&d.user_id).map_or("?", String::as_str);
        let place = format!("{}:/{}", s.map(|s| s.name).unwrap_or_default(), d.folder);
        println!(
            "{:<36} {:<20} {:<16} {:<30} {:<25}",
            d.id.to_string(),
            d.name,
            owner,
            place,
            used
        );
    }
    println!();
    Ok(())
}

/// By id when `key` is a UUID naming a drop, else by name.
async fn find(db: &DatabaseConnection, key: &str) -> anyhow::Result<ftp_drop::Model> {
    if let Ok(id) = key.parse::<Uuid>()
        && let Some(found) = ftp_drop::Entity::find_by_id(id)
            .one(db)
            .await
            .context("looking the FTP drop up")?
    {
        return Ok(found);
    }
    credential::find_by_name(db, &key.trim().to_ascii_lowercase())
        .await
        .context("looking the FTP drop up")?
        .ok_or_else(|| anyhow!("FTP drop '{key}' not found"))
}

pub(super) async fn find_user(db: &DatabaseConnection, key: &str) -> anyhow::Result<user::Model> {
    if let Ok(id) = key.parse::<Uuid>()
        && let Some(found) = user::Entity::find_by_id(id)
            .one(db)
            .await
            .context("looking the user up")?
    {
        return Ok(found);
    }
    user::Entity::find()
        .filter(user::Column::Username.eq(key))
        .one(db)
        .await
        .context("looking the user up")?
        .ok_or_else(|| anyhow!("User '{key}' not found"))
}

pub(super) async fn find_storage(
    db: &DatabaseConnection,
    key: &str,
) -> anyhow::Result<storage::Model> {
    if let Ok(id) = key.parse::<Uuid>()
        && let Some(found) = storage::Entity::find_by_id(id)
            .one(db)
            .await
            .context("looking the storage up")?
    {
        return Ok(found);
    }
    storage::Entity::find()
        .filter(storage::Column::Name.eq(key))
        .one(db)
        .await
        .context("looking the storage up")?
        .ok_or_else(|| anyhow!("Storage '{key}' not found"))
}
