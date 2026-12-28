use sea_orm::{Database, DatabaseConnection};
use secrecy::{ExposeSecret, SecretString};

pub mod auth;
pub mod cli;
pub mod config;
pub mod crypto;
pub mod entity;
pub mod face_match;
pub mod geo;
pub mod ignore;
pub mod inotify;
pub mod job;
pub mod migration;
pub mod password_input;
pub mod storage;
pub mod web;
pub mod xml;

#[cfg(test)]
mod test_db_guard;
#[cfg(test)]
pub mod test_support;

/// Connect to the database at `url` (the one connect helper; the CLI wraps it
/// with error context).
pub async fn connect(url: &SecretString) -> Result<DatabaseConnection, sea_orm::DbErr> {
    Database::connect(url.expose_secret()).await
}
