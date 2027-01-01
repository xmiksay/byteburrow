//! `byteburrow storage add|list|dlna|follow-symlinks` — storages, the CLI
//! twin of `POST/GET/PUT /api/storage` (ADR 0021): a local directory or an
//! S3 bucket, optionally exposed over UPnP/DLNA (ADR 0022); a local one may
//! follow symlinks leaving its root (ADR 0023).
//! An S3 secret access key is read from a hidden prompt (or one stdin
//! line), never from an argument, and never printed.

use anyhow::{Context, anyhow};
use clap::{Subcommand, ValueEnum};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder, Set,
};
use uuid::Uuid;

use super::ftp::{api_err, find_storage, find_user};
use crate::entity::storage::StorageBackend;
use crate::entity::{group, storage};
use crate::storage::Storage;
use crate::web::storage::CreateStorageRequest;
use crate::web::storage::s3::{S3SettingsRequest, S3SettingsResponse};

// Parsed once per run: the size of the `Add` variant does not matter.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Subcommand)]
pub enum StorageCommand {
    /// Add a storage: a local directory (`--path`) or an S3 bucket
    /// (`--endpoint` …; the secret access key is asked for, or read as one
    /// line from stdin). An S3 storage is checked against the server first.
    Add {
        /// Unique storage name
        name: String,
        /// Owner (default user): username or id
        #[arg(long)]
        user: String,
        /// Default group: name or id
        #[arg(long)]
        group: String,
        #[arg(long)]
        description: Option<String>,
        /// Local directory (a local storage)
        #[arg(
            long,
            conflicts_with = "endpoint",
            required_unless_present = "endpoint"
        )]
        path: Option<String>,
        /// S3 endpoint, `http(s)://host[:port]` (an S3 storage: MinIO, Garage)
        #[arg(long, requires_all = ["bucket", "access_key_id"])]
        endpoint: Option<String>,
        /// S3 bucket
        #[arg(long)]
        bucket: Option<String>,
        /// Key prefix inside the bucket (default: the whole bucket)
        #[arg(long, default_value = "")]
        prefix: String,
        /// S3 region (default: garage)
        #[arg(long)]
        region: Option<String>,
        /// S3 access key id
        #[arg(long)]
        access_key_id: Option<String>,
        /// Expose it read-only to the LAN over UPnP/DLNA (no login there)
        #[arg(long)]
        dlna: bool,
        /// Follow symlinks leaving the storage root, read and write (a local
        /// storage only) — exposes everything the server user can read and
        /// write
        #[arg(long, conflicts_with = "endpoint")]
        follow_external_symlinks: bool,
    },
    /// List the storages
    List,
    /// Expose a storage read-only over UPnP/DLNA, or stop exposing it
    Dlna {
        /// Storage name or id
        storage: String,
        state: Switch,
    },
    /// Follow symlinks leaving a local storage's root (read and write —
    /// exposes everything the server user can read and write), or stop
    /// (dropping the rows indexed behind such links)
    FollowSymlinks {
        /// Storage name or id
        storage: String,
        state: Switch,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Switch {
    On,
    Off,
}

pub async fn run(command: StorageCommand) -> anyhow::Result<()> {
    // An S3 secret is encrypted with SECRET_KEY: the full config.
    let config = super::load_config()?;
    let db = super::connect(&config.database_url, super::CLI_MAX_CONNECTIONS).await?;
    match command {
        StorageCommand::List => list(&db).await,
        StorageCommand::Dlna { storage, state } => {
            let found = find_storage(&db, &storage).await?;
            let name = found.name.clone();
            let mut row: storage::ActiveModel = found.into();
            row.dlna = Set(state == Switch::On);
            row.update(&db).await.context("updating the storage")?;
            let verb = if state == Switch::On {
                "exposed"
            } else {
                "not exposed"
            };
            println!("✓ Storage '{name}' is {verb} over UPnP/DLNA");
            Ok(())
        }
        StorageCommand::FollowSymlinks { storage, state } => {
            let found = find_storage(&db, &storage).await?;
            anyhow::ensure!(
                !(found.is_s3() && state == Switch::On),
                "An S3 storage has no symlinks to follow"
            );
            let name = found.name.clone();
            let mut row: storage::ActiveModel = found.into();
            row.follow_external_symlinks = Set(state == Switch::On);
            let updated = row.update(&db).await.context("updating the storage")?;
            let dropped = Storage::new(updated)
                .forget_escaping(&db)
                .await
                .context("dropping the rows behind symlinks leaving the root")?;
            if !dropped.is_empty() {
                println!(
                    "Dropped the rows below {} outside symlink(s)",
                    dropped.len()
                );
            }
            let verb = if state == Switch::On {
                "follows"
            } else {
                "does not follow"
            };
            println!("✓ Storage '{name}' {verb} symlinks leaving its root");
            Ok(())
        }
        StorageCommand::Add {
            name,
            user,
            group,
            description,
            path,
            endpoint,
            bucket,
            prefix,
            region,
            access_key_id,
            dlna,
            follow_external_symlinks,
        } => {
            let owner = find_user(&db, &user).await?;
            let group = find_group(&db, &group).await?;
            let s3 = match endpoint {
                None => None,
                Some(endpoint) => Some(S3SettingsRequest {
                    endpoint,
                    bucket: bucket.unwrap_or_default(),
                    prefix,
                    region,
                    access_key_id: access_key_id.unwrap_or_default(),
                    secret_access_key: Some(crate::password_input::read_secret(
                        "S3 secret access key: ",
                    )?),
                }),
            };
            let request = CreateStorageRequest {
                name,
                description,
                path: path.unwrap_or_default(),
                default_user: owner.id,
                default_group: group.id,
                ignore_patterns: None,
                backend: match s3 {
                    Some(_) => StorageBackend::S3,
                    None => StorageBackend::Local,
                },
                s3,
                dlna,
                follow_external_symlinks,
            };
            let created = crate::web::storage::create(&db, &config, request)
                .await
                .map_err(api_err)?;
            println!("✓ Storage '{}' created ({})", created.name, created.id);
            Ok(())
        }
    }
}

async fn list(db: &DatabaseConnection) -> anyhow::Result<()> {
    let storages = storage::Entity::find()
        .order_by_asc(storage::Column::Name)
        .all(db)
        .await
        .context("listing storages")?;
    if storages.is_empty() {
        println!("No storages.");
        return Ok(());
    }
    println!(
        "\n{:<36} {:<24} {:<6} {:<5} {:<8} {:<40}",
        "ID", "Name", "Kind", "DLNA", "Symlinks", "Location"
    );
    println!("{}", "-".repeat(123));
    for s in storages {
        let (kind, location) = match S3SettingsResponse::of(&s) {
            Some(s3) => ("s3", format!("{}/{}/{}", s3.endpoint, s3.bucket, s3.prefix)),
            None => ("local", s.path.clone()),
        };
        println!(
            "{:<36} {:<24} {:<6} {:<5} {:<8} {:<40}",
            s.id.to_string(),
            s.name,
            kind,
            if s.dlna { "yes" } else { "no" },
            if s.follow_external_symlinks {
                "follow"
            } else {
                "inside"
            },
            location
        );
    }
    println!();
    Ok(())
}

/// By id when `key` is a UUID naming a group, else by name.
async fn find_group(db: &DatabaseConnection, key: &str) -> anyhow::Result<group::Model> {
    if let Ok(id) = key.parse::<Uuid>()
        && let Some(found) = group::Entity::find_by_id(id)
            .one(db)
            .await
            .context("looking the group up")?
    {
        return Ok(found);
    }
    group::Entity::find()
        .filter(group::Column::Name.eq(key))
        .one(db)
        .await
        .context("looking the group up")?
        .ok_or_else(|| anyhow!("Group '{key}' not found"))
}
