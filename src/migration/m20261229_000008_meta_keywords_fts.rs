//! `idx_meta_keywords_tsv` (#121): full-text search over `meta.keywords`
//! for the photo listings' `?keyword=` filter, `english` configuration (the
//! keywords are English: stemming lets `beaches` find `beach`).
//!
//! An expression index, not a stored column, so it can never go stale:
//! `meta_keywords_tsv(keywords)` is an IMMUTABLE SQL wrapper —
//! `array_to_string` is only STABLE in general, but over `text[]` with the
//! fixed `'english'` configuration its result depends on nothing but the
//! input; its body is schema-qualified (`pg_catalog.…`), so no
//! `search_path` changes it. The filter (`src/web/photo/filter.rs`) calls
//! the same function, so the planner matches the index.

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let db = m.get_connection();
        // OR REPLACE: `Migrator::fresh` drops tables and types but not
        // functions, so a second fresh run finds this one still there.
        db.execute_unprepared(
            "CREATE OR REPLACE FUNCTION meta_keywords_tsv(text[]) RETURNS tsvector \
             LANGUAGE sql IMMUTABLE PARALLEL SAFE STRICT \
             AS 'SELECT pg_catalog.to_tsvector(''pg_catalog.english''::regconfig, \
                 pg_catalog.array_to_string($1, '' ''))'",
        )
        .await?;
        db.execute_unprepared(
            "CREATE INDEX idx_meta_keywords_tsv ON meta USING gin (meta_keywords_tsv(keywords))",
        )
        .await
        .map(|_| ())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let db = m.get_connection();
        db.execute_unprepared("DROP INDEX IF EXISTS idx_meta_keywords_tsv")
            .await?;
        db.execute_unprepared("DROP FUNCTION IF EXISTS meta_keywords_tsv(text[])")
            .await
            .map(|_| ())
    }
}
