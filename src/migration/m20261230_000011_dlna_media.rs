//! UPnP/DLNA (#99, ADR 0022): the per-storage `dlna` opt-in (off by
//! default) and the library data of the `audio_meta` op — `audio` (tags) and
//! `video` (container probe), keyed by content hash like `photo`, with the
//! indexes the libraries browse by. Artists and albums go by the album
//! artist (the tag, else the track artist), hence the expression index;
//! Photos by year and month range over `photo.date`. Every library `Browse`
//! lists the files of one media family (`src/dlna/library/sql.rs`), so each
//! family gets a partial `entry` index whose predicate is exactly the
//! query's constant condition — the planner reads only that family's
//! entries instead of the whole table —, over the base name the by-name
//! listings sort on (All tracks' fallback, Movies by name, Undated photos);
//! videos also over `modified_at`, the date of Movies by date without a
//! container date. Playlists (`.m3u`, `.pls`, … typed audio or video by
//! extension) are no media and outside every family.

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
CREATE INDEX idx_audio_album_artist_album ON audio ((COALESCE(album_artist, artist)), album);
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

CREATE INDEX idx_photo_date ON photo (date);

CREATE INDEX idx_entry_image_name ON entry ((lower(regexp_replace(path, '^.*/', ''))), id)
    WHERE entry_type = 'file' AND content_type LIKE 'image/%';
CREATE INDEX idx_entry_audio_name ON entry ((lower(regexp_replace(path, '^.*/', ''))), id)
    WHERE entry_type = 'file' AND content_type LIKE 'audio/%' AND content_type NOT IN ('audio/mpegurl',
        'audio/x-mpegurl', 'audio/scpls', 'audio/x-scpls', 'audio/x-ms-wax');
CREATE INDEX idx_entry_video_name ON entry ((lower(regexp_replace(path, '^.*/', ''))), id)
    WHERE entry_type = 'file' AND content_type LIKE 'video/%' AND content_type <> 'video/vnd.mpegurl';
CREATE INDEX idx_entry_video_modified_at ON entry (modified_at)
    WHERE entry_type = 'file' AND content_type LIKE 'video/%' AND content_type <> 'video/vnd.mpegurl';
"#;

const DOWN: &str = r#"
DROP INDEX IF EXISTS idx_entry_video_modified_at;
DROP INDEX IF EXISTS idx_entry_video_name;
DROP INDEX IF EXISTS idx_entry_audio_name;
DROP INDEX IF EXISTS idx_entry_image_name;
DROP INDEX IF EXISTS idx_photo_date;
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
