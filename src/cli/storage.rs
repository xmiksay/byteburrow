//! `byteburrow storage add|list` — storages, the CLI twin of
//! `POST/GET /api/storage` (ADR 0021): a local directory or an S3 bucket.
//! An S3 secret access key is read from a hidden prompt (or one stdin
//! line), never from an argument, and never printed.

use anyhow::{Context, anyhow};
use clap::Subcommand;
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder};
use uuid::Uuid;

use super::ftp::{api_err, find_user};
use crate::entity::storage::StorageBackend;
use crate::entity::{group, storage};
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
    },
    /// List the storages
    List,
}

pub async fn run(command: StorageCommand) -> anyhow::Result<()> {
    // An S3 secret is encrypted with SECRET_KEY: the full config.
    let config = super::load_config()?;
    let db = super::connect(&config.database_url, super::CLI_MAX_CONNECTIONS).await?;
    match command {
        StorageCommand::List => list(&db).await,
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
        "\n{:<36} {:<24} {:<6} {:<40}",
        "ID", "Name", "Kind", "Location"
    );
    println!("{}", "-".repeat(108));
    for s in storages {
        let (kind, location) = match S3SettingsResponse::of(&s) {
            Some(s3) => ("s3", format!("{}/{}/{}", s3.endpoint, s3.bucket, s3.prefix)),
            None => ("local", s.path.clone()),
        };
        println!(
            "{:<36} {:<24} {:<6} {:<40}",
            s.id.to_string(),
            s.name,
            kind,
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
