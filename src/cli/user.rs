//! `byteburrow user add|list|delete|toggle`.

use crate::{auth::Auth, entity::user};
use anyhow::{Context, anyhow, bail};
use clap::{Args, Subcommand};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder, Set,
};
use secrecy::ExposeSecret;

#[derive(Debug, Subcommand)]
pub enum UserCommand {
    /// Add a new user (password via hidden prompt on a TTY, else one stdin line)
    Add(AddUserArgs),
    /// List all users
    List,
    /// Delete a user
    Delete {
        /// Username to delete
        username: String,
    },
    /// Enable/disable a user
    Toggle {
        /// Username to enable/disable
        username: String,
    },
}

#[derive(Debug, Args)]
pub struct AddUserArgs {
    /// Username for the new user
    #[arg(short, long)]
    pub username: String,

    /// Full name of the user
    #[arg(short, long)]
    pub name: String,

    /// User description (optional)
    #[arg(short, long)]
    pub description: Option<String>,

    /// Make the user an admin
    #[arg(short, long, default_value_t = false)]
    pub admin: bool,

    /// Enable the user: `--enabled false` creates it disabled
    #[arg(short, long, action = clap::ArgAction::Set, num_args = 0..=1,
          default_value_t = true, default_missing_value = "true")]
    pub enabled: bool,
}

pub async fn run(command: UserCommand) -> anyhow::Result<()> {
    let db = super::connect_from_env().await?;
    match command {
        UserCommand::Add(args) => add(&db, args).await,
        UserCommand::List => list(&db).await,
        UserCommand::Delete { username } => {
            let user = find(&db, &username).await?;
            user::Entity::delete_by_id(user.id)
                .exec(&db)
                .await
                .context("deleting the user")?;
            println!("✓ User '{username}' deleted successfully!");
            Ok(())
        }
        UserCommand::Toggle { username } => {
            let user = find(&db, &username).await?;
            let enabled = !user.enabled;
            let mut active: user::ActiveModel = user.into();
            active.enabled = Set(enabled);
            active.update(&db).await.context("updating the user")?;
            let state = if enabled { "enabled" } else { "disabled" };
            println!("✓ User '{username}' {state} successfully!");
            Ok(())
        }
    }
}

async fn find_opt(db: &DatabaseConnection, username: &str) -> anyhow::Result<Option<user::Model>> {
    user::Entity::find()
        .filter(user::Column::Username.eq(username))
        .one(db)
        .await
        .context("looking the user up")
}

async fn find(db: &DatabaseConnection, username: &str) -> anyhow::Result<user::Model> {
    find_opt(db, username)
        .await?
        .ok_or_else(|| anyhow!("User '{username}' not found"))
}

async fn add(db: &DatabaseConnection, args: AddUserArgs) -> anyhow::Result<()> {
    if find_opt(db, &args.username).await?.is_some() {
        bail!("User '{}' already exists", args.username);
    }

    // Never a CLI argument (shell history, `ps`): hidden TTY prompt, or one
    // line on stdin for scripts.
    let password = crate::password_input::read_new_password()?;
    let hashed = Auth::hash_password(password.expose_secret())
        .await
        .map_err(|_| anyhow!("Failed to hash password"))?;

    let created = user::ActiveModel {
        username: Set(args.username),
        name: Set(args.name),
        password: Set(hashed),
        description: Set(args.description),
        admin: Set(args.admin),
        enabled: Set(args.enabled),
        ..Default::default()
    }
    .insert(db)
    .await
    .context("inserting the user")?;

    println!("✓ User created successfully!");
    println!("  ID:       {}", created.id);
    println!("  Username: {}", created.username);
    println!("  Name:     {}", created.name);
    println!("  Admin:    {}", created.admin);
    println!("  Enabled:  {}", created.enabled);
    Ok(())
}

async fn list(db: &DatabaseConnection) -> anyhow::Result<()> {
    let users = user::Entity::find()
        .order_by_asc(user::Column::Id)
        .all(db)
        .await
        .context("listing users")?;
    if users.is_empty() {
        println!("No users found.");
        return Ok(());
    }

    println!(
        "\n{:<36} {:<20} {:<30} {:<8} {:<8}",
        "ID", "Username", "Name", "Admin", "Enabled"
    );
    println!("{}", "-".repeat(110));
    let yes_no = |b: bool| if b { "Yes" } else { "No" };
    for user in users {
        println!(
            "{:<36} {:<20} {:<30} {:<8} {:<8}",
            user.id.to_string(),
            user.username,
            user.name,
            yes_no(user.admin),
            yes_no(user.enabled)
        );
    }
    println!();
    Ok(())
}
