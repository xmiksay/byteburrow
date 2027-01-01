//! #124: the content types a worker's `thumbnails` op announces in its hello
//! decide what core queues `thumbnails` for (stored per worker, so while no
//! worker is connected too), a newly announced type is backfilled for the
//! content already stored, and a task goes only to a worker announcing the
//! content's type. Each test on a scratch database of its own: the
//! announcements are global state.

use std::collections::BTreeMap;

use byteburrow::entity::{task, worker};
use byteburrow::job::{self, queue, thumbnail_types};
use byteburrow::storage::Storage;
use byteburrow_worker::api::{CoreMessage, WorkerMessage};
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter};
use sha2::{Digest, Sha256};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

use crate::common::*;
use crate::worker_ws_integration::{
    Socket, eventually, new_worker, next, next_assign, send_msg, server,
};

const SVG: &str = "image/svg+xml";

/// A unique SVG drawing.
fn svg() -> Vec<u8> {
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="2"><!-- {} --></svg>"#,
        uniq()
    )
    .into_bytes()
}

/// A unique BMP (a raster type of the default set).
fn bmp() -> Vec<u8> {
    crate::common::image::bmp(48, 1, uniq().as_bytes())
}

async fn put(db: &DatabaseConnection, storage: &Storage, path: &str, bytes: &[u8]) -> Vec<u8> {
    storage.put_bytes(db, path, bytes).await.expect("put");
    Sha256::digest(bytes).to_vec()
}

async fn thumbnails_task(db: &DatabaseConnection, hash: &[u8]) -> Option<task::Model> {
    task::Entity::find()
        .filter(task::Column::Hash.eq(hash.to_vec()))
        .filter(task::Column::Kind.eq(queue::KIND_THUMBNAILS))
        .one(db)
        .await
        .expect("query task")
}

async fn backfills(db: &DatabaseConnection) -> Vec<task::Model> {
    task::Entity::find()
        .filter(task::Column::Kind.eq(queue::KIND_THUMBNAILS_BACKFILL))
        .all(db)
        .await
        .expect("query backfills")
}

/// A hand-driven worker running only `thumbnails`, announcing `types`.
async fn connect(addr: std::net::SocketAddr, token: &str, types: &[&str]) -> Socket {
    let mut req = format!("ws://{addr}/api/worker/ws")
        .into_client_request()
        .expect("request");
    req.headers_mut().insert(
        "authorization",
        format!("Bearer {token}").parse().expect("header"),
    );
    let (mut socket, _) = tokio_tungstenite::connect_async(req)
        .await
        .expect("connect");
    let types = types.iter().map(|t| t.to_string()).collect();
    let hello = WorkerMessage::Hello {
        ops: vec![queue::KIND_THUMBNAILS.into()],
        capacity: 4,
        worker_version: "test".into(),
        models: None,
        waits: 0,
        content_types: BTreeMap::from([(queue::KIND_THUMBNAILS.to_string(), types)]),
    };
    send_msg(&mut socket, hello).await;
    assert!(matches!(
        next(&mut socket).await,
        Some(CoreMessage::Welcome { .. })
    ));
    socket
}

#[test]
fn an_announced_type_is_queued_and_backfilled() {
    runtime().block_on(async {
        let (_scratch, db, addr, _state) = server().await;
        let owner = make_user(&db, "types", "pw").await;
        let (stor, root) = make_storage(&db, &owner).await;
        let storage = Storage::new(stor);

        // No worker announced anything: the default (raster, audio) holds.
        let old_svg = put(&db, &storage, "old.svg", &svg()).await;
        let old_bmp = put(&db, &storage, "old.bmp", &bmp()).await;
        assert!(thumbnails_task(&db, &old_svg).await.is_none());
        assert!(thumbnails_task(&db, &old_bmp).await.is_some());

        let (w, token) = new_worker(&db, "svg-renderer").await;
        let mut socket = connect(addr, &token, &["image/bmp", SVG, "image/bmp"]).await;
        let row = worker::Entity::find_by_id(w.id)
            .one(&db)
            .await
            .expect("query")
            .expect("worker row");
        assert_eq!(row.thumbnail_types, ["image/bmp", SVG], "stored, sorted");
        let queued = backfills(&db).await;
        let keys: Vec<&str> = queued.iter().map(|t| t.params_key.as_str()).collect();
        assert_eq!(keys, [SVG], "only the type the default did not cover");

        // Core's runner backfills the SVG stored before the announcement.
        let ids: Vec<_> = queued.iter().map(|t| t.id).collect();
        job::run_tasks_until_settled(&db, &ids)
            .await
            .expect("backfill");
        assert!(thumbnails_task(&db, &old_svg).await.is_some());

        // New SVGs are queued at once; an unannounced STL never.
        let new_svg = put(&db, &storage, "new.svg", &svg()).await;
        assert!(thumbnails_task(&db, &new_svg).await.is_some());
        let stl = put(&db, &storage, "cube.stl", b"solid cube\nendsolid cube\n").await;
        assert!(thumbnails_task(&db, &stl).await.is_none());

        // The worker gets the three tasks, each of a type it announced.
        let mut got = Vec::new();
        for _ in 0..3 {
            let a = next_assign(&mut socket).await;
            assert_eq!(a.kind, queue::KIND_THUMBNAILS);
            got.push(a.content_type);
        }
        got.sort();
        assert_eq!(got, ["image/bmp", SVG, SVG]);

        // Announced again it is nothing new: no backfill is re-armed.
        drop(socket);
        let again = connect(addr, &token, &[SVG]).await;
        let after = backfills(&db).await;
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].status, "done");
        drop(again);

        std::fs::remove_dir_all(root).ok();
        db.close().await.expect("close scratch db");
    });
}

#[test]
fn a_task_goes_only_to_a_worker_announcing_its_type() {
    runtime().block_on(async {
        let (_scratch, db, addr, state) = server().await;
        let owner = make_user(&db, "assign", "pw").await;
        let (stor, root) = make_storage(&db, &owner).await;
        let storage = Storage::new(stor);

        // The SVG renderer announced once and went away: its types still
        // count, so SVG content is queued while it is offline.
        let (b, b_token) = new_worker(&db, "svg-offline").await;
        drop(connect(addr, &b_token, &[SVG]).await);
        eventually("the session to end", || async {
            !state.workers.connected().contains(&b.id)
        })
        .await;
        assert_eq!(
            thumbnail_types::effective(&db).await.expect("effective"),
            [SVG],
            "the union of the announcements, the default no longer"
        );
        let drawing = put(&db, &storage, "d.svg", &svg()).await;
        assert!(thumbnails_task(&db, &drawing).await.is_some());

        // A BMP-only worker is assigned the BMP, never the SVG.
        let (_, a_token) = new_worker(&db, "bmp-only").await;
        let mut a = connect(addr, &a_token, &["image/bmp"]).await;
        let picture = put(&db, &storage, "p.bmp", &bmp()).await;
        let got = next_assign(&mut a).await;
        let bmp_task = thumbnails_task(&db, &picture).await.expect("bmp task");
        assert_eq!(
            (got.task_id, got.content_type.as_str()),
            (bmp_task.id, "image/bmp")
        );
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        let waiting = thumbnails_task(&db, &drawing).await.expect("svg task");
        assert_eq!(
            (waiting.status.as_str(), waiting.worker_id),
            ("pending", None)
        );

        // The SVG renderer back: the task is its.
        let mut b_socket = connect(addr, &b_token, &[SVG]).await;
        let got = next_assign(&mut b_socket).await;
        assert_eq!((got.task_id, got.content_type.as_str()), (waiting.id, SVG));

        // Revoked, its types no longer count.
        drop(b_socket);
        let revoked = byteburrow::web::worker::admin::revoke(&db, b.id).await;
        assert!(revoked.expect("revoke"));
        let later = put(&db, &storage, "later.svg", &svg()).await;
        assert!(thumbnails_task(&db, &later).await.is_none());
        drop(a);

        std::fs::remove_dir_all(root).ok();
        db.close().await.expect("close scratch db");
    });
}

#[test]
fn a_task_settled_unrendered_is_backfilled_when_its_type_returns() {
    runtime().block_on(async {
        let (_scratch, db, addr, state) = server().await;
        let owner = make_user(&db, "returns", "pw").await;
        let (stor, root) = make_storage(&db, &owner).await;
        let storage = Storage::new(stor);

        // Announced, then revoked: the queued SVG task has no renderer left.
        let (gone, gone_token) = new_worker(&db, "svg-gone").await;
        drop(connect(addr, &gone_token, &[SVG]).await);
        eventually("the session to end", || async {
            !state.workers.connected().contains(&gone.id)
        })
        .await;
        let drawing = put(&db, &storage, "r.svg", &svg()).await;
        let queued = thumbnails_task(&db, &drawing).await.expect("svg task");
        let revoked = byteburrow::web::worker::admin::revoke(&db, gone.id).await;
        assert!(revoked.expect("revoke"));

        // A BMP-only worker claims the orphan and core settles it unrendered.
        let (_, bmp_token) = new_worker(&db, "bmp-settler").await;
        let bmp_only = connect(addr, &bmp_token, &["image/bmp"]).await;
        eventually("the orphan to settle", || async {
            thumbnails_task(&db, &drawing)
                .await
                .is_some_and(|t| t.status == "done")
        })
        .await;

        // An SVG renderer again: its backfill re-arms the settled task.
        let (_, svg_token) = new_worker(&db, "svg-back").await;
        let mut back = connect(addr, &svg_token, &[SVG]).await;
        let ids: Vec<_> = backfills(&db).await.iter().map(|t| t.id).collect();
        job::run_tasks_until_settled(&db, &ids)
            .await
            .expect("backfill");
        let got = next_assign(&mut back).await;
        assert_eq!((got.task_id, got.content_type.as_str()), (queued.id, SVG));
        drop(bmp_only);

        std::fs::remove_dir_all(root).ok();
        db.close().await.expect("close scratch db");
    });
}

/// No write waits for a hello, and none is missed: a write that read the
/// effective set before a hello newly announced its type holds the
/// writers' marker, the announcement commits without waiting for it, later
/// writes read the new set at once, and the backfill waits for the old
/// write to end before its scan finds that write's content.
#[test]
fn an_announcement_never_stalls_writes_and_misses_none() {
    use byteburrow::entity::entry::{self, EntryType};
    use sea_orm::{ActiveModelTrait, Set, TransactionTrait};
    use std::time::Duration;
    // A safety net only: each step completes at once unless a lock blocks.
    const BLOCKED: Duration = Duration::from_secs(30);
    runtime().block_on(async {
        let (_scratch, db, _addr, _state) = server().await;
        let owner = make_user(&db, "race", "pw").await;
        let (stor, root) = make_storage(&db, &owner).await;
        let (w, _token) = new_worker(&db, "svg-announcer").await;

        // A write in flight read the old set and adds an SVG the set missed.
        let writer = db.begin().await.expect("begin");
        assert!(!thumbnail_types::wanted(&writer, SVG).await.expect("wanted"));
        let hash = Sha256::digest(svg()).to_vec();
        let now = chrono::Utc::now();
        entry::ActiveModel {
            storage_id: Set(stor.id),
            user_id: Set(owner.id),
            group_id: Set(stor.default_group),
            parent_id: Set(None),
            path: Set("in-flight.svg".into()),
            hash: Set(Some(hash.clone())),
            entry_type: Set(EntryType::File),
            notify: Set(false),
            size: Set(1),
            modified_at: Set(now),
            created_at: Set(now),
            content_type: Set(Some(SVG.into())),
            ..Default::default()
        }
        .insert(&writer)
        .await
        .expect("insert entry");

        // The hello's announcement does not wait for it.
        let svg_type = [SVG.to_string()];
        let announcing = thumbnail_types::announce(&db, w.id, &[queue::KIND_THUMBNAILS], &svg_type);
        let new = tokio::time::timeout(BLOCKED, announcing)
            .await
            .expect("the announcement waited for a writer")
            .expect("announce");
        assert_eq!(new, [SVG]);
        let queued = backfills(&db).await;
        assert_eq!(queued.len(), 1);

        // Nor does a later write, which reads the new set.
        let later = db.begin().await.expect("begin");
        let wanted = tokio::time::timeout(BLOCKED, thumbnail_types::wanted(&later, SVG))
            .await
            .expect("a write waited behind the announcement");
        assert!(wanted.expect("wanted"));
        later.commit().await.expect("commit");

        // The backfill waits for the old write.
        let backfill = tokio::spawn({
            let db = db.clone();
            async move { thumbnail_types::backfill(&db, SVG).await }
        });
        eventually("the backfill to wait for the old write", || {
            backfill_polls(&db)
        })
        .await;
        assert!(!backfill.is_finished(), "it waits while the old write runs");

        // A write begun after the backfill neither waits nor is waited for.
        let since = db_now(&db).await;
        let newest = db.begin().await.expect("begin");
        let wanted = tokio::time::timeout(BLOCKED, thumbnail_types::wanted(&newest, SVG))
            .await
            .expect("a write waited behind the backfill");
        assert!(wanted.expect("wanted"));

        writer.commit().await.expect("commit");
        tokio::time::timeout(BLOCKED, backfill)
            .await
            .expect("the backfill waited for a write begun after it")
            .expect("join")
            .expect("backfill");
        assert!(
            thumbnails_task(&db, &hash).await.is_some(),
            "the backfill found the in-flight write's content"
        );
        assert!(
            !thumbnail_types::writers_before(&db, since)
                .await
                .expect("writers"),
            "the open write began after the backfill"
        );
        newest.commit().await.expect("commit");

        std::fs::remove_dir_all(root).ok();
        db.close().await.expect("close scratch db");
    });
}

/// The database's clock now.
async fn db_now(db: &DatabaseConnection) -> chrono::DateTime<chrono::Utc> {
    use sea_orm::{ConnectionTrait, Statement};
    let row = db
        .query_one_raw(Statement::from_string(
            sea_orm::DbBackend::Postgres,
            "SELECT now() AS now",
        ))
        .await
        .expect("now")
        .expect("a row");
    row.try_get("", "now").expect("now column")
}

/// Whether another session last ran the backfill's poll for the writers
/// (`thumbnail_types::writers_before`, tagged `thumbnail_types.wait`): it
/// reached its wait loop and is polling. The tag is split here so this
/// query's own text never matches.
async fn backfill_polls(db: &DatabaseConnection) -> bool {
    use sea_orm::{ConnectionTrait, Statement};
    let row = db
        .query_one_raw(Statement::from_string(
            sea_orm::DbBackend::Postgres,
            "SELECT EXISTS (SELECT 1 FROM pg_stat_activity \
               WHERE datname = current_database() AND pid <> pg_backend_pid() \
                 AND query LIKE '%' || 'thumbnail_types' || '.wait%') AS polls",
        ))
        .await
        .expect("pg_stat_activity")
        .expect("a row");
    row.try_get("", "polls").expect("polls column")
}

/// A worker not seen within the announcement window no longer counts: its
/// types leave the effective set (the default returns) until it is back.
#[test]
fn a_worker_gone_for_longer_than_the_window_no_longer_counts() {
    use sea_orm::{ConnectionTrait, Statement};
    runtime().block_on(async {
        let (_scratch, db, addr, state) = server().await;
        let owner = make_user(&db, "lapsed", "pw").await;
        let (stor, root) = make_storage(&db, &owner).await;
        let storage = Storage::new(stor);

        let (w, token) = new_worker(&db, "svg-decommissioned").await;
        drop(connect(addr, &token, &[SVG]).await);
        eventually("the session to end", || async {
            !state.workers.connected().contains(&w.id)
        })
        .await;
        let ids: Vec<_> = backfills(&db).await.iter().map(|t| t.id).collect();
        job::run_tasks_until_settled(&db, &ids)
            .await
            .expect("backfill");
        let age = |days: i32| {
            Statement::from_sql_and_values(
                sea_orm::DbBackend::Postgres,
                "UPDATE worker SET last_seen_at = now() - make_interval(days => $1) WHERE id = $2",
                [days.into(), w.id.into()],
            )
        };
        let window = thumbnail_types::ANNOUNCEMENT_DAYS;
        db.execute_raw(age(window - 1)).await.expect("age");
        assert_eq!(
            thumbnail_types::effective(&db).await.expect("effective"),
            [SVG]
        );

        db.execute_raw(age(window + 1)).await.expect("age");
        let default: Vec<String> = thumbnail_types::DEFAULT_TYPES
            .iter()
            .map(|t| t.to_string())
            .collect();
        assert_eq!(
            thumbnail_types::effective(&db).await.expect("effective"),
            default
        );
        let drawing = put(&db, &storage, "lapsed.svg", &svg()).await;
        assert!(thumbnails_task(&db, &drawing).await.is_none());

        // Back again, it is new again: its type is backfilled.
        let back = connect(addr, &token, &[SVG]).await;
        let queued = backfills(&db).await;
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].status, "pending", "re-armed");
        let ids = [queued[0].id];
        job::run_tasks_until_settled(&db, &ids)
            .await
            .expect("backfill");
        assert!(thumbnails_task(&db, &drawing).await.is_some());
        drop(back);

        std::fs::remove_dir_all(root).ok();
        db.close().await.expect("close scratch db");
    });
}
