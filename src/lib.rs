use sea_orm::{ConnectOptions, Database, DatabaseConnection};
use secrecy::{ExposeSecret, SecretString};
use std::time::Duration;

pub mod auth;
pub mod cli;
pub mod config;
pub mod crypto;
pub mod dlna;
pub mod entity;
pub mod face;
pub mod face_match;
pub mod ftp;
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
mod test_scratch;
#[cfg(test)]
pub mod test_support;

/// Connect to the database at `url` with a pool of at most
/// `max_connections` (the one connect helper; the CLI wraps it with error
/// context). The server opens two, splitting `BYTEBURROW__DB_MAX_CONNECTIONS`
/// (ADR 0012: every pooled connection is a Postgres backend process): the web
/// pool and the task runner's (`Config::web_pool_size`/`task_pool_size`).
pub async fn connect(
    url: &SecretString,
    max_connections: u32,
) -> Result<DatabaseConnection, sea_orm::DbErr> {
    Database::connect(pool_options(url, max_connections)).await
}

fn pool_options(url: &SecretString, max_connections: u32) -> ConnectOptions {
    let mut options = ConnectOptions::new(url.expose_secret());
    options
        .max_connections(max_connections.max(1))
        // Idle connections are closed again: a backend process costs the
        // router memory (the task runner's poll keeps one of its own warm).
        .min_connections(0)
        .idle_timeout(Duration::from_secs(300))
        .connect_timeout(Duration::from_secs(10))
        // A small pool queues requests under load instead of failing them.
        .acquire_timeout(Duration::from_secs(30));
    options
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pool_is_capped_and_idle_connections_close() {
        let options = pool_options(&SecretString::from("postgres://h/db_test"), 4);
        assert_eq!(options.get_max_connections(), Some(4));
        assert_eq!(options.get_min_connections(), Some(0));
        assert_eq!(
            options.get_idle_timeout(),
            Some(Some(Duration::from_secs(300)))
        );
    }

    #[test]
    fn pool_never_has_zero_connections() {
        let options = pool_options(&SecretString::from("postgres://h/db_test"), 0);
        assert_eq!(options.get_max_connections(), Some(1));
    }
}
