//! UPnP/DLNA (#99, ADR 0022): the per-storage `dlna` opt-in (off by
//! default) and the library data of the `audio_meta` op — `audio` (tags) and
//! `video` (container probe), keyed by content hash like `photo`, with the
//! indexes the Music (artist, album, genre) and Movies (date) containers
//! browse by.

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

const UP: &str = r#"
ALTER TABLE storage ADD COLUMN dlna boolean NOT NULL DEFAULT false;

CREATE TABLE audio (
    hash bytea NOT NULL CONSTRAINT pk_audio PRIMARY KEY,
    title text,
    artist text,
    album text,
    album_artist text,
    track integer,
    disc integer,
    genre text,
    year integer,
    duration_ms bigint,
    has_cover boolean NOT NULL DEFAULT false
);
CREATE INDEX idx_audio_artist_album ON audio (artist, album);
CREATE INDEX idx_audio_album ON audio (album);
CREATE INDEX idx_audio_genre ON audio (genre);

CREATE TABLE video (
    hash bytea NOT NULL CONSTRAINT pk_video PRIMARY KEY,
    container text NOT NULL,
    duration_ms bigint,
    width integer,
    height integer,
    recorded_at timestamptz
);
CREATE INDEX idx_video_recorded_at ON video (recorded_at);
"#;

const DOWN: &str = r#"
DROP TABLE IF EXISTS video;
DROP TABLE IF EXISTS audio;
ALTER TABLE storage DROP COLUMN IF EXISTS dlna;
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
