//! `byteburrow photo geocode`.

use anyhow::{Context, bail};
use clap::Subcommand;
use secrecy::ExposeSecret;

#[derive(Debug, Subcommand)]
pub enum PhotoCommand {
    /// Backfill photo locations (#2): resolve `photo.place` for photos that
    /// have EXIF coordinates but no place yet, via the configured
    /// reverse-geocoding provider (`BYTEBURROW__REVERSE_GEOCODE_URL`).
    Geocode {
        /// Maximum number of photos to resolve in this run.
        #[arg(short, long, default_value_t = 100)]
        limit: u64,
    },
}

pub async fn run(command: PhotoCommand) -> anyhow::Result<()> {
    let PhotoCommand::Geocode { limit } = command;
    let config = super::load_config()?;
    // New photos are resolved inline during metadata extraction; this exists
    // for existing libraries and provider re-configurations.
    if config.reverse_geocode_url.is_empty() {
        bail!("Reverse geocoding is disabled (BYTEBURROW__REVERSE_GEOCODE_URL is empty).");
    }
    if config.reverse_geocode_url.contains("{key}")
        && config.reverse_geocode_api_key.expose_secret().is_empty()
    {
        bail!(
            "The configured URL template needs {{key}} but BYTEBURROW__REVERSE_GEOCODE_API_KEY is empty."
        );
    }

    let db = crate::db_connect(&config)
        .await
        .context("failed to connect to the database")?;
    println!("Resolving up to {limit} photo location(s)…");
    let filled = crate::geo::backfill_photo_places(&db, limit, &config).await?;
    println!("Done: {filled} photo location(s) resolved.");
    Ok(())
}
