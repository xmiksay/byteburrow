//! `byteburrow db check` and `byteburrow fixtures`.

use crate::{
    auth::Auth,
    entity::{group, group_user, user},
    migration::Migrator,
};
use anyhow::{Context, anyhow};
use clap::Subcommand;
use sea_orm::{ActiveModelTrait, Set};
use sea_orm_migration::MigratorTrait;

#[derive(Debug, Subcommand)]
pub enum DbCommand {
    /// Check the database connection (never prints the URL)
    Check,
}

pub async fn run(command: DbCommand) -> anyhow::Result<()> {
    match command {
        DbCommand::Check => {
            // The URL carries credentials — never print it.
            super::connect_from_env().await?;
            println!("Successfully connected to the database");
            Ok(())
        }
    }
}

/// Reset the schema and seed the admin group + admin user (no conflict
/// checks — the schema is fresh). The caller confirms first.
pub async fn fixtures() -> anyhow::Result<()> {
    let db = super::connect_from_env().await?;
    Migrator::fresh(&db).await.context("resetting the schema")?;

    let admin_group = group::ActiveModel {
        name: Set("admin".to_string()),
        description: Set(Some("Administrators".to_string())),
        ..Default::default()
    }
    .insert(&db)
    .await
    .context("inserting the admin group")?;
    println!(
        "✓ Group created: {} (id={})",
        admin_group.name, admin_group.id
    );

    let hashed = Auth::hash_password("admin")
        .await
        .map_err(|_| anyhow!("Failed to hash password"))?;
    let admin_user = user::ActiveModel {
        username: Set("admin".to_string()),
        name: Set("Administrator".to_string()),
        password: Set(hashed),
        description: Set(None),
        admin: Set(true),
        enabled: Set(true),
        ..Default::default()
    }
    .insert(&db)
    .await
    .context("inserting the admin user")?;
    println!(
        "✓ User created:  {} (id={})",
        admin_user.username, admin_user.id
    );

    group_user::ActiveModel {
        group_id: Set(admin_group.id),
        user_id: Set(admin_user.id),
        admin: Set(true),
        ..Default::default()
    }
    .insert(&db)
    .await
    .context("adding the admin user to the admin group")?;
    println!(
        "✓ User '{}' added to group '{}'",
        admin_user.username, admin_group.name
    );
    Ok(())
}
