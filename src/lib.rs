use sea_orm::{Database, DatabaseConnection};
use secrecy::ExposeSecret;

pub mod auth;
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
pub mod plugin;
pub mod storage;
pub mod web;
pub mod xml;

#[cfg(test)]
mod test_db_guard;
#[cfg(test)]
pub mod test_support;

pub async fn db_connect(config: &config::Config) -> Result<DatabaseConnection, sea_orm::DbErr> {
    Database::connect(config.database_url.expose_secret()).await
}
