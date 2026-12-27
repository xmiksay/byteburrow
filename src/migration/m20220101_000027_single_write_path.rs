use sea_orm_migration::prelude::*;

/// Single write path + durable task queue (issue #89, ADR 0011 / ADR 0010).
///
/// - `entry`: duplicate `(storage_id, path)` rows are merged into the oldest
///   one (shares, children and the notify flag are re-pointed first; the
///   per-content data of hashes only a dropped duplicate held goes), then
///   `(storage_id, path)` becomes unique and `parent_id` gets an index; the
///   unused `skip_plugins` column is dropped.
/// - `face_reference`: duplicate `(hash, face_index)` rows are dropped (a
///   confirmed/pinned row wins) and the pair becomes unique.
/// - `task`: the durable processing queue with leases.
#[derive(DeriveMigrationName)]
pub struct Migration;

const DEDUP_ENTRY: &str = r#"
CREATE TEMP TABLE entry_dup ON COMMIT DROP AS
    SELECT id, keep FROM (
        SELECT id, first_value(id) OVER (PARTITION BY storage_id, path ORDER BY id) AS keep
        FROM entry
    ) ranked
    WHERE id <> keep;
UPDATE shared s SET path_id = d.keep FROM entry_dup d WHERE s.path_id = d.id;
UPDATE entry e SET parent_id = d.keep FROM entry_dup d WHERE e.parent_id = d.id;
UPDATE entry k SET notify = true
    FROM entry_dup d JOIN entry x ON x.id = d.id
    WHERE k.id = d.keep AND x.notify;
CREATE TEMP TABLE entry_dup_hash ON COMMIT DROP AS
    SELECT DISTINCT x.hash FROM entry_dup d JOIN entry x ON x.id = d.id
    WHERE x.hash IS NOT NULL;
DELETE FROM entry e USING entry_dup d WHERE e.id = d.id;
-- Per-content data only a dropped duplicate referenced (ADR 0011 decision 6).
DELETE FROM entry_dup_hash h WHERE EXISTS (SELECT 1 FROM entry e WHERE e.hash = h.hash);
DELETE FROM meta WHERE hash IN (SELECT hash FROM entry_dup_hash);
DELETE FROM photo WHERE hash IN (SELECT hash FROM entry_dup_hash);
DELETE FROM face_reference WHERE hash IN (SELECT hash FROM entry_dup_hash);
"#;

const DEDUP_FACE_REFERENCE: &str = r#"
DELETE FROM face_reference f USING (
    SELECT id, row_number() OVER (
        PARTITION BY hash, face_index ORDER BY confirmed DESC, pinned DESC, id
    ) AS rn
    FROM face_reference
) ranked
WHERE f.id = ranked.id AND ranked.rn > 1;
"#;

const CREATE_TASK: &str = r#"
CREATE TABLE task (
    id BIGSERIAL PRIMARY KEY,
    hash BYTEA NOT NULL,
    kind TEXT NOT NULL,
    params JSONB NOT NULL DEFAULT '{}'::jsonb,
    params_key TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL DEFAULT 'pending',
    lease_until TIMESTAMPTZ,
    attempts INTEGER NOT NULL DEFAULT 0,
    next_attempt_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    last_error TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT ux_task_hash_kind_params UNIQUE (hash, kind, params_key)
);
CREATE INDEX idx_task_due ON task (status, next_attempt_at);
"#;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        db.execute_unprepared(DEDUP_ENTRY).await?;
        db.execute_unprepared(
            "CREATE UNIQUE INDEX ux_entry_storage_path ON entry (storage_id, path);
             CREATE INDEX idx_entry_parent_id ON entry (parent_id);
             ALTER TABLE entry DROP COLUMN skip_plugins;",
        )
        .await?;
        db.execute_unprepared(DEDUP_FACE_REFERENCE).await?;
        db.execute_unprepared(
            "DROP INDEX IF EXISTS idx_face_reference_hash_face_index;
             CREATE UNIQUE INDEX ux_face_reference_hash_face_index
                 ON face_reference (hash, face_index);",
        )
        .await?;
        db.execute_unprepared(CREATE_TASK).await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "DROP TABLE IF EXISTS task;
                 DROP INDEX IF EXISTS ux_face_reference_hash_face_index;
                 CREATE INDEX idx_face_reference_hash_face_index
                     ON face_reference (hash, face_index);
                 ALTER TABLE entry ADD COLUMN skip_plugins BOOLEAN NOT NULL DEFAULT false;
                 DROP INDEX IF EXISTS idx_entry_parent_id;
                 DROP INDEX IF EXISTS ux_entry_storage_path;",
            )
            .await?;
        Ok(())
    }
}
