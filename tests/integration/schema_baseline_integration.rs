//! The baseline migration (#93): it applies on an empty database and `down`
//! reverts it, every surrogate key is a Rust-generated UUIDv7, and the schema
//! follows its conventions (timestamptz, named constraints, an index behind
//! every FK column).

use crate::common;
use common::{make_storage, make_user, runtime, test_db, uniq};

use byteburrow::entity::{contact, face_reference, group_user, storage, tag};
use byteburrow::job::queue;
use byteburrow::migration::Migrator;
use byteburrow::storage::Storage;
use byteburrow::web::dav::lock::persist_lock;
use sea_orm::sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sea_orm::{
    ActiveModelTrait, ConnectionTrait, DatabaseConnection, EntityTrait, FromQueryResult, Set,
    SqlxPostgresConnector, Statement,
};
use sea_orm_migration::MigratorTrait;
use std::str::FromStr;

const TABLES: [&str; 15] = [
    "app_password",
    "contact",
    "dav_lock",
    "entry",
    "face_reference",
    "group",
    "group_user",
    "meta",
    "photo",
    "shared",
    "storage",
    "tag",
    "task",
    "token",
    "user",
];

async fn strings(db: &impl ConnectionTrait, sql: &str) -> Vec<String> {
    #[derive(FromQueryResult)]
    struct Row {
        v: String,
    }
    Row::find_by_statement(Statement::from_string(db.get_database_backend(), sql))
        .all(db)
        .await
        .expect("catalog query")
        .into_iter()
        .map(|r| r.v)
        .collect()
}

async fn app_tables(db: &impl ConnectionTrait) -> Vec<String> {
    strings(
        db,
        "SELECT table_name::text AS v FROM information_schema.tables \
         WHERE table_schema = current_schema() AND table_name <> 'seaql_migrations' \
         ORDER BY 1",
    )
    .await
}

async fn enum_types(db: &impl ConnectionTrait) -> Vec<String> {
    strings(
        db,
        "SELECT t.typname::text AS v FROM pg_type t \
         JOIN pg_namespace n ON n.oid = t.typnamespace \
         WHERE n.nspname = current_schema() AND t.typtype = 'e'",
    )
    .await
}

async fn has_vector(db: &impl ConnectionTrait) -> bool {
    !strings(
        db,
        "SELECT extname::text AS v FROM pg_extension WHERE extname = 'vector'",
    )
    .await
    .is_empty()
}

/// A fresh scratch database (name ends in `_test`, like the guard requires).
/// The returned guard drops it again, also when an assertion panics.
async fn scratch_db(admin: &DatabaseConnection) -> (ScratchDb, DatabaseConnection) {
    let name = format!("bb_baseline_{}_test", uniq());
    admin
        .execute_unprepared(&format!("CREATE DATABASE \"{name}\""))
        .await
        .expect("create scratch database");
    let guard = ScratchDb(name.clone());
    let opts = PgConnectOptions::from_str(&common::test_database_url())
        .expect("test url")
        .database(&name);
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(opts)
        .await
        .expect("connect scratch database");
    (guard, SqlxPostgresConnector::from_sqlx_postgres_pool(pool))
}

/// Drops the scratch database on scope exit. `Drop` runs inside the test's
/// `block_on` (or while unwinding from it), so it uses its own thread and
/// runtime; `WITH (FORCE)` ends the scratch connection still open on a panic.
struct ScratchDb(String);

impl Drop for ScratchDb {
    fn drop(&mut self) {
        let sql = format!("DROP DATABASE IF EXISTS \"{}\" WITH (FORCE)", self.0);
        let dropped = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("build drop runtime");
            rt.block_on(async {
                let pool = PgPoolOptions::new()
                    .max_connections(1)
                    .connect(&common::test_database_url())
                    .await
                    .map_err(|e| e.to_string())?;
                SqlxPostgresConnector::from_sqlx_postgres_pool(pool)
                    .execute_unprepared(&sql)
                    .await
                    .map(|_| ())
                    .map_err(|e| e.to_string())
            })
        })
        .join();
        if !matches!(dropped, Ok(Ok(()))) {
            eprintln!("could not drop scratch database {}: {dropped:?}", self.0);
        }
    }
}

/// `up` on an empty database creates the whole schema (tables, the entry
/// type enum, the `vector` extension); `down` drops every table and type it
/// created. The extension stays (see the migration's module docs).
#[test]
fn baseline_applies_on_an_empty_database_and_down_reverts_it() {
    runtime().block_on(async {
        let admin = test_db().await;
        let (_scratch, db) = scratch_db(admin).await;

        assert!(app_tables(&db).await.is_empty());
        Migrator::up(&db, None).await.expect("up");
        assert_eq!(app_tables(&db).await, TABLES);
        assert_eq!(enum_types(&db).await, ["entry_type_enum"]);
        assert!(
            has_vector(&db).await,
            "baseline creates the vector extension"
        );

        Migrator::down(&db, None).await.expect("down");
        assert!(app_tables(&db).await.is_empty(), "down leaves no table");
        assert!(enum_types(&db).await.is_empty(), "down leaves no type");
        assert!(has_vector(&db).await, "down keeps the extension");

        // Re-applying after a full revert works (`migrate refresh`).
        Migrator::up(&db, None).await.expect("up again");
        assert_eq!(app_tables(&db).await, TABLES);

        db.close().await.expect("close scratch database");
    });
}

/// Every `id` is a `uuid` without a database default, every FK and id array
/// is `uuid`/`uuid[]` (`face_reference.model_id` names an embedding model,
/// it is no row id), and every row of every table with an `id` is a UUIDv7:
/// one row per table is written through its real insert path (ActiveModel
/// `before_save`, the entry upsert SQL of the scan, the queue SQL,
/// `app_password::create`, `persist_lock`). The suite DB is shared, so the
/// check also covers every row the other suites wrote.
#[test]
fn every_id_is_a_rust_generated_uuid_v7() {
    runtime().block_on(async {
        let db = test_db().await;
        let bad = strings(
            db,
            "SELECT table_name || '.' || column_name || ' ' || udt_name || \
                 coalesce(' default ' || column_default, '') AS v \
             FROM information_schema.columns \
             WHERE table_schema = current_schema() AND table_name <> 'seaql_migrations' \
               AND column_name <> 'model_id' \
               AND (column_name = 'id' OR column_name LIKE '%\\_id' \
                    OR column_name IN ('default_user', 'default_group') \
                    OR column_name IN ('user_ids', 'group_ids', 'tags')) \
               AND NOT ((udt_name = 'uuid' AND column_default IS NULL) \
                        OR (udt_name = '_uuid' AND column_name <> 'id'))",
        )
        .await;
        assert!(bad.is_empty(), "non-uuid id columns: {bad:?}");

        let owner = make_user(db, "uuidv7", "pw").await;
        let (stor, root) = make_storage(db, &owner).await;
        std::fs::write(root.join("f.txt"), b"x").expect("write");
        Storage::new(stor.clone()).scan(db, "").await.expect("scan");
        common::share_dir(db, &stor, "v7dir", &owner, false).await;
        common::app_password_basic(db, &owner).await;
        queue::enqueue_content(db, format!("uuidv7-{}", uniq()).as_bytes())
            .await
            .expect("enqueue");
        group_user::ActiveModel {
            user_id: Set(owner.id),
            group_id: Set(stor.default_group),
            admin: Set(false),
            ..Default::default()
        }
        .insert(db)
        .await
        .expect("insert membership");
        tag::ActiveModel {
            name: Set(format!("v7_tag_{}", uniq())),
            description: Set(None),
            ..Default::default()
        }
        .insert(db)
        .await
        .expect("insert tag");
        contact::ActiveModel {
            name: Set(format!("v7_contact_{}", uniq())),
            ..Default::default()
        }
        .insert(db)
        .await
        .expect("insert contact");
        face_reference::ActiveModel {
            contact_id: Set(None),
            hash: Set(format!("v7-face-{}", uniq()).into_bytes()),
            face_index: Set(0),
            bbox_x: Set(0),
            bbox_y: Set(0),
            bbox_w: Set(1),
            bbox_h: Set(1),
            embedding: Set(vec![0; 4]),
            model_id: Set(format!("v7-{}", uniq())),
            model_version: Set("1".into()),
            dim: Set(1),
            confirmed: Set(false),
            pinned: Set(false),
            ..Default::default()
        }
        .insert(db)
        .await
        .expect("insert face");
        let expires = std::time::SystemTime::now() + std::time::Duration::from_secs(60);
        let lock_token = format!("opaquelocktoken:v7-{}", uniq());
        persist_lock(
            db,
            stor.id,
            "v7dir",
            0,
            "v7",
            owner.id,
            expires,
            &lock_token,
        )
        .await;

        let tables = strings(
            db,
            "SELECT table_name::text AS v FROM information_schema.columns \
             WHERE table_schema = current_schema() AND column_name = 'id' ORDER BY 1",
        )
        .await;
        let keyless = ["meta", "photo", "token"];
        assert_eq!(tables.len() + keyless.len(), TABLES.len(), "{tables:?}");
        for table in tables {
            let counts = strings(
                db,
                &format!(
                    "SELECT count(*) || '/' || count(*) FILTER \
                         (WHERE get_byte(uuid_send(id), 6) >> 4 IS DISTINCT FROM 7) AS v \
                     FROM \"{table}\""
                ),
            )
            .await;
            let (rows, non_v7) = counts[0].split_once('/').expect("count pair");
            assert_ne!(rows, "0", "{table} has no row to check");
            assert_eq!(non_v7, "0", "{table} holds non-v7 ids ({rows} rows)");
        }

        let stored = storage::Entity::find_by_id(stor.id)
            .one(db)
            .await
            .expect("query storage");
        assert_eq!(stored.as_ref(), Some(&stor), "storage round-trips");
        let _ = std::fs::remove_dir_all(root);
    });
}

/// Conventions the migration promises: timestamps are `timestamptz`, every
/// constraint and index is named `pk_`/`fk_`/`uq_`/`idx_`/`ck_` + table, and
/// every FK column leads some index (deletes of the parent and the
/// per-owner lookups never scan the child table).
#[test]
fn schema_follows_the_baseline_conventions() {
    runtime().block_on(async {
        let db = test_db().await;
        let naive = strings(
            db,
            "SELECT table_name || '.' || column_name AS v FROM information_schema.columns \
             WHERE table_schema = current_schema() AND table_name <> 'seaql_migrations' \
               AND data_type IN ('timestamp without time zone', 'date', 'time without time zone')",
        )
        .await;
        assert!(naive.is_empty(), "non-timestamptz columns: {naive:?}");

        let misnamed = strings(
            db,
            "SELECT c.conname::text AS v FROM pg_constraint c \
             JOIN pg_class t ON t.oid = c.conrelid \
             JOIN pg_namespace n ON n.oid = t.relnamespace \
             WHERE n.nspname = current_schema() AND t.relname <> 'seaql_migrations' \
               AND c.contype IN ('p', 'f', 'u', 'c') \
               AND c.conname::text NOT LIKE \
                   (CASE c.contype WHEN 'p' THEN 'pk' WHEN 'f' THEN 'fk' \
                                   WHEN 'u' THEN 'uq' ELSE 'ck' END) \
                   || '\\_' || t.relname || '\\_%' \
               AND NOT (c.contype = 'p' AND c.conname::text = 'pk_' || t.relname) \
             UNION ALL \
             SELECT i.indexname::text FROM pg_indexes i \
             WHERE i.schemaname = current_schema() AND i.tablename <> 'seaql_migrations' \
               AND i.indexname::text NOT LIKE 'idx\\_' || i.tablename || '\\_%' \
               AND i.indexname::text NOT LIKE 'uq\\_' || i.tablename || '\\_%' \
               AND i.indexname::text <> 'pk_' || i.tablename",
        )
        .await;
        assert!(misnamed.is_empty(), "unconventional names: {misnamed:?}");

        let unindexed = strings(
            db,
            "SELECT t.relname || '.' || a.attname AS v FROM pg_constraint c \
             JOIN pg_class t ON t.oid = c.conrelid \
             JOIN pg_namespace n ON n.oid = t.relnamespace \
             JOIN pg_attribute a ON a.attrelid = c.conrelid AND a.attnum = c.conkey[1] \
             WHERE n.nspname = current_schema() AND c.contype = 'f' \
               AND NOT EXISTS (SELECT 1 FROM pg_index i \
                               WHERE i.indrelid = c.conrelid AND i.indkey[0] = c.conkey[1])",
        )
        .await;
        assert!(
            unindexed.is_empty(),
            "FK columns without an index: {unindexed:?}"
        );
    });
}

/// A database still carrying the pre-#93 migration history is refused with a
/// pointer to recreating it, not SeaORM's bare "migration file is missing";
/// an empty database and the baseline's own history pass.
#[test]
fn a_pre_baseline_database_is_refused_with_a_recreate_hint() {
    runtime().block_on(async {
        let admin = test_db().await;
        let (_scratch, db) = scratch_db(admin).await;

        byteburrow::migration::ensure_not_pre_baseline(&db)
            .await
            .expect("an empty database passes");
        Migrator::up(&db, None).await.expect("up");
        byteburrow::migration::ensure_not_pre_baseline(&db)
            .await
            .expect("the baseline's own history passes");

        db.execute_unprepared(
            "INSERT INTO seaql_migrations (version, applied_at) \
             VALUES ('m20220101_000001_user', 0)",
        )
        .await
        .expect("fake an old history row");
        let err = byteburrow::migration::ensure_not_pre_baseline(&db)
            .await
            .expect_err("an old history is refused");
        assert!(err.to_string().contains("pre-#93 schema"), "{err}");
        assert!(err.to_string().contains("fixtures --yes"), "{err}");

        db.close().await.expect("close scratch database");
    });
}
