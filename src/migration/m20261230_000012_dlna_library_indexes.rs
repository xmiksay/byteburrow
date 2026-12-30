//! UPnP/DLNA library indexes (#99, ADR 0022). Every library `Browse` lists
//! the files of one media family (`src/dlna/library/sql.rs`), so each
//! family gets a partial `entry` index whose predicate is exactly the
//! query's constant condition — the planner reads only that family's
//! entries instead of the whole table —, over the base name the by-name
//! listings sort on (All tracks' fallback, Movies by name, Undated photos);
//! videos also over `modified_at`, the date of Movies by date without a
//! container date. Artists and albums go by the album artist (the tag,
//! else the track artist), so the `(artist, album)` index of 000011 gives
//! way to one over that expression.

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

const UP: &str = r#"
CREATE INDEX idx_entry_image_name ON entry ((lower(regexp_replace(path, '^.*/', ''))), id)
    WHERE entry_type = 'file' AND content_type LIKE 'image/%';
CREATE INDEX idx_entry_audio_name ON entry ((lower(regexp_replace(path, '^.*/', ''))), id)
    WHERE entry_type = 'file' AND content_type LIKE 'audio/%';
CREATE INDEX idx_entry_video_name ON entry ((lower(regexp_replace(path, '^.*/', ''))), id)
    WHERE entry_type = 'file' AND content_type LIKE 'video/%';
CREATE INDEX idx_entry_video_modified_at ON entry (modified_at)
    WHERE entry_type = 'file' AND content_type LIKE 'video/%';

DROP INDEX IF EXISTS idx_audio_artist_album;
CREATE INDEX idx_audio_album_artist_album ON audio ((COALESCE(album_artist, artist)), album);
"#;

const DOWN: &str = r#"
DROP INDEX IF EXISTS idx_audio_album_artist_album;
CREATE INDEX IF NOT EXISTS idx_audio_artist_album ON audio (artist, album);
DROP INDEX IF EXISTS idx_entry_video_modified_at;
DROP INDEX IF EXISTS idx_entry_video_name;
DROP INDEX IF EXISTS idx_entry_audio_name;
DROP INDEX IF EXISTS idx_entry_image_name;
"#;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection().execute_unprepared(UP).await.map(drop)
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection().execute_unprepared(DOWN).await.map(drop)
    }
}
