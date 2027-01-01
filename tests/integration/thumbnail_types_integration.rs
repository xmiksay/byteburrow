//! #124: the content types a worker's `thumbnails` op announces in its hello
//! decide what core queues `thumbnails` for (stored per worker, so while no
//! worker is connected too), the content already stored is backfilled — on
//! a newly announced type, once more after a delay and at every `serve`
//! start —, and a task goes only to a worker announcing the content's type.
//! Each test on a scratch database of its own: the announcements are
//! global state.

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

/// The `thumbnails_backfill` tasks, by params key (`""`, `"again"`).
async fn backfills(db: &DatabaseConnection) -> Vec<task::Model> {
    let mut tasks = task::Entity::find()
        .filter(task::Column::Kind.eq(queue::KIND_THUMBNAILS_BACKFILL))
        .all(db)
        .await
        .expect("query backfills");
    tasks.sort_by(|a, b| a.params_key.cmp(&b.params_key));
    tasks
}

/// Run the backfill pass `key` now (the delayed one made due first).
async fn run_backfill(db: &DatabaseConnection, key: &str) {
    use sea_orm::{ConnectionTrait, Statement};
    let pass = backfills(db)
        .await
        .into_iter()
        .find(|t| t.params_key == key)
        .expect("the backfill pass");
    db.execute_raw(Statement::from_sql_and_values(
        sea_orm::DbBackend::Postgres,
        "UPDATE task SET next_attempt_at = now() WHERE id = $1",
        [pass.id.into()],
    ))
    .await
    .expect("make the pass due");
    job::run_tasks_until_settled(db, &[pass.id])
        .await
        .expect("backfill");
}

/// Record `types` as announced by `worker_id` (what its hello does).
async fn announce(db: &DatabaseConnection, worker_id: uuid::Uuid, types: &[&str]) -> Vec<String> {
    let types: Vec<String> = types.iter().map(|t| t.to_string()).collect();
    thumbnail_types::announce(db, worker_id, &[queue::KIND_THUMBNAILS], &types)
        .await
        .expect("announce")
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

        // New types: a pass due now and one about ten minutes later.
        let queued = backfills(&db).await;
        let keys: Vec<&str> = queued.iter().map(|t| t.params_key.as_str()).collect();
        assert_eq!(keys, ["", thumbnail_types::AGAIN_KEY]);
        let now = db_now(&db).await;
        let delay = (queued[1].next_attempt_at - now).num_seconds();
        let again = thumbnail_types::AGAIN_SECS;
        assert!((again - 60..=again).contains(&delay), "due in {delay} s");
        assert!(queued[0].next_attempt_at <= now);

        // Core's runner backfills the SVG stored before the announcement.
        run_backfill(&db, "").await;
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

        // Announced again it is nothing new: no pass is re-armed.
        drop(socket);
        let again = connect(addr, &token, &[SVG]).await;
        let after = backfills(&db).await;
        assert_eq!(after[0].status, "done");
        assert_eq!(after[1].next_attempt_at, queued[1].next_attempt_at);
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
        let (a_row, a_token) = new_worker(&db, "bmp-only").await;
        let mut a = connect(addr, &a_token, &["image/bmp"]).await;
        let picture = put(&db, &storage, "p.bmp", &bmp()).await;
        let got = next_assign(&mut a).await;
        let bmp_task = thumbnails_task(&db, &picture).await.expect("bmp task");
        assert_eq!(
            (got.task_id, got.content_type.as_str()),
            (bmp_task.id, "image/bmp")
        );
        let kinds = [queue::KIND_THUMBNAILS];
        let bmp_types = ["image/bmp".to_string()];
        let claimed = queue::claim_for_worker(&db, &kinds, a_row.id, 10, &[], &bmp_types)
            .await
            .expect("claim");
        assert!(claimed.is_empty(), "the SVG task is not the BMP worker's");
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
fn a_task_dropped_unrendered_is_backfilled_when_its_type_returns() {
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
        assert!(thumbnails_task(&db, &drawing).await.is_some());
        let revoked = byteburrow::web::worker::admin::revoke(&db, gone.id).await;
        assert!(revoked.expect("revoke"));

        // A BMP-only worker claims the orphan and core drops it.
        let (_, bmp_token) = new_worker(&db, "bmp-settler").await;
        let bmp_only = connect(addr, &bmp_token, &["image/bmp"]).await;
        eventually("the orphan to be dropped", || async {
            thumbnails_task(&db, &drawing).await.is_none()
        })
        .await;

        // An SVG renderer again: its backfill queues the content.
        let (_, svg_token) = new_worker(&db, "svg-back").await;
        let mut back = connect(addr, &svg_token, &[SVG]).await;
        run_backfill(&db, "").await;
        let queued = thumbnails_task(&db, &drawing).await.expect("queued again");
        let got = next_assign(&mut back).await;
        assert_eq!((got.task_id, got.content_type.as_str()), (queued.id, SVG));
        drop(bmp_only);

        std::fs::remove_dir_all(root).ok();
        db.close().await.expect("close scratch db");
    });
}

/// Content whose stored type the effective set covers but whose bytes
/// re-detect otherwise (an older markup-less `.svg` stored as SVG) has its
/// task completed, not dropped: the backfill matches the stored type and
/// would re-queue a dropped one at every pass.
#[test]
fn a_stored_type_still_covered_is_completed_not_dropped() {
    use sea_orm::{ConnectionTrait, Statement};
    runtime().block_on(async {
        let (_scratch, db, addr, _state) = server().await;
        let owner = make_user(&db, "stale-type", "pw").await;
        let (stor, root) = make_storage(&db, &owner).await;
        let storage = Storage::new(stor);

        let hash = put(&db, &storage, "old.svg", uniq().as_bytes()).await;
        db.execute_raw(Statement::from_sql_and_values(
            sea_orm::DbBackend::Postgres,
            "UPDATE entry SET content_type = $1 WHERE hash = $2",
            [SVG.into(), hash.clone().into()],
        ))
        .await
        .expect("store the type an older detection gave");

        let (_, token) = new_worker(&db, "svg-stale").await;
        let socket = connect(addr, &token, &[SVG]).await;
        run_backfill(&db, "").await;
        eventually("the task to complete", || async {
            thumbnails_task(&db, &hash)
                .await
                .is_some_and(|t| t.status == "done")
        })
        .await;

        // Another pass leaves it done: no re-queue loop.
        let done = thumbnails_task(&db, &hash).await.expect("task");
        job::backfill::enqueue_at_start(&db).await.expect("start");
        run_backfill(&db, "").await;
        let after = thumbnails_task(&db, &hash).await.expect("task");
        assert_eq!((after.id, after.status.as_str()), (done.id, "done"));
        drop(socket);

        std::fs::remove_dir_all(root).ok();
        db.close().await.expect("close scratch db");
    });
}

/// A task dropped unrendered just after the first pass of an announcement
/// ran is queued again by the delayed pass.
#[test]
fn a_task_dropped_after_the_first_pass_is_caught_by_the_delayed_one() {
    runtime().block_on(async {
        let (_scratch, db, _addr, _state) = server().await;
        let owner = make_user(&db, "dropped", "pw").await;
        let (stor, root) = make_storage(&db, &owner).await;
        let storage = Storage::new(stor);

        let (gone, _) = new_worker(&db, "svg-gone-2").await;
        announce(&db, gone.id, &[SVG]).await;
        let drawing = put(&db, &storage, "late.svg", &svg()).await;
        assert!(thumbnails_task(&db, &drawing).await.is_some());
        let revoked = byteburrow::web::worker::admin::revoke(&db, gone.id).await;
        assert!(revoked.expect("revoke"));

        // A BMP-only worker claims the orphan (to drop it) ...
        let (narrow, _) = new_worker(&db, "bmp-narrow").await;
        announce(&db, narrow.id, &["image/bmp"]).await;
        let kinds = [queue::KIND_THUMBNAILS];
        let types = ["image/bmp".to_string()];
        let claimed = queue::claim_for_worker(&db, &kinds, narrow.id, 10, &[], &types)
            .await
            .expect("claim");
        assert_eq!(claimed.len(), 1);

        // ... an SVG renderer announces and the first pass runs while the
        // task still exists, then the drop lands.
        let (back, _) = new_worker(&db, "svg-back-2").await;
        assert_eq!(announce(&db, back.id, &[SVG]).await, [SVG]);
        run_backfill(&db, "").await;
        assert!(queue::discard(&db, &claimed[0]).await.expect("discard"));
        assert!(thumbnails_task(&db, &drawing).await.is_none());

        // The delayed pass queues it again.
        run_backfill(&db, thumbnail_types::AGAIN_KEY).await;
        let queued = thumbnails_task(&db, &drawing).await.expect("queued again");
        assert_eq!(queued.status, "pending");

        std::fs::remove_dir_all(root).ok();
        db.close().await.expect("close scratch db");
    });
}

/// A write that read the effective set before a hello newly announced its
/// type — still open while the first pass runs — is caught by the delayed
/// pass; no write waits for the announcement.
#[test]
fn a_write_missed_around_an_announcement_is_caught_by_the_delayed_pass() {
    use byteburrow::entity::entry::{self, EntryType};
    use sea_orm::{ActiveModelTrait, Set, TransactionTrait};
    runtime().block_on(async {
        let (_scratch, db, _addr, _state) = server().await;
        let owner = make_user(&db, "race", "pw").await;
        let (stor, root) = make_storage(&db, &owner).await;
        let (narrow, _) = new_worker(&db, "bmp-only-2").await;
        announce(&db, narrow.id, &["image/bmp"]).await;

        // A write in flight read the old set: no SVG thumbnails.
        let writer = db.begin().await.expect("begin");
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
        queue::enqueue_content(&writer, &hash, SVG)
            .await
            .expect("enqueue");

        // The announcement does not wait for it; the first pass misses it.
        let (w, _) = new_worker(&db, "svg-announcer").await;
        assert_eq!(announce(&db, w.id, &[SVG]).await, [SVG]);
        run_backfill(&db, "").await;
        writer.commit().await.expect("commit");
        assert!(thumbnails_task(&db, &hash).await.is_none());

        // The delayed pass finds it.
        run_backfill(&db, thumbnail_types::AGAIN_KEY).await;
        assert!(thumbnails_task(&db, &hash).await.is_some());

        std::fs::remove_dir_all(root).ok();
        db.close().await.expect("close scratch db");
    });
}

/// Every `serve` start queues the backfill, so content written while only
/// a narrow worker was announced is covered once a wider one is.
#[test]
fn every_serve_start_backfills_the_announced_types() {
    use sea_orm::{ConnectionTrait, Statement};
    runtime().block_on(async {
        let (_scratch, db, _addr, _state) = server().await;
        let owner = make_user(&db, "start", "pw").await;
        let (stor, root) = make_storage(&db, &owner).await;
        let storage = Storage::new(stor);

        let (narrow, _) = new_worker(&db, "bmp-only-3").await;
        announce(&db, narrow.id, &["image/bmp"]).await;
        let drawing = put(&db, &storage, "narrow.svg", &svg()).await;
        assert!(thumbnails_task(&db, &drawing).await.is_none());

        // A wider announcement whose passes were lost (say a crash before
        // they ran): the next start covers it.
        let (wide, _) = new_worker(&db, "svg-wide").await;
        announce(&db, wide.id, &[SVG]).await;
        db.execute_raw(Statement::from_sql_and_values(
            sea_orm::DbBackend::Postgres,
            "DELETE FROM task WHERE kind = $1",
            [queue::KIND_THUMBNAILS_BACKFILL.into()],
        ))
        .await
        .expect("lose the passes");
        job::backfill::enqueue_at_start(&db)
            .await
            .expect("start backfills");
        let queued = backfills(&db).await;
        assert_eq!(queued.len(), 1);
        assert_eq!(
            (queued[0].params_key.as_str(), queued[0].status.as_str()),
            ("", "pending")
        );
        run_backfill(&db, "").await;
        assert!(thumbnails_task(&db, &drawing).await.is_some());

        // The next start runs it again, though it is done.
        job::backfill::enqueue_at_start(&db)
            .await
            .expect("start backfills");
        assert_eq!(backfills(&db).await[0].status, "pending");

        std::fs::remove_dir_all(root).ok();
        db.close().await.expect("close scratch db");
    });
}

/// A pass visits a bounded number of pages and re-queues itself behind the
/// tasks already due, so other core tasks run between its runs.
#[test]
fn a_large_backfill_continues_in_bounded_runs() {
    use sea_orm::{ConnectionTrait, Statement};
    runtime().block_on(async {
        let (_scratch, db, _addr, _state) = server().await;
        let owner = make_user(&db, "bulk", "pw").await;
        let (stor, root) = make_storage(&db, &owner).await;
        // One page and one hash more, stored without their tasks.
        db.execute_raw(Statement::from_sql_and_values(
            sea_orm::DbBackend::Postgres,
            "INSERT INTO entry (id, storage_id, user_id, group_id, path, hash, entry_type, \
                 notify, size, modified_at, created_at, content_type) \
             SELECT gen_random_uuid(), $1, $2, $3, 'bulk/' || i || '.bmp', \
                 sha256(('bulk' || i)::bytea), 'file', false, 1, now(), now(), 'image/bmp' \
             FROM generate_series(1, 501) i",
            [stor.id.into(), owner.id.into(), stor.default_group.into()],
        ))
        .await
        .expect("bulk entries");
        let count = || async {
            task::Entity::find()
                .filter(task::Column::Kind.eq(queue::KIND_THUMBNAILS))
                .all(&db)
                .await
                .expect("tasks")
                .len()
        };

        let visited = thumbnail_types::backfill_pages(&db, "", 1)
            .await
            .expect("one page");
        assert_eq!((visited, count().await), (500, 500));
        let pass = backfills(&db).await;
        assert_eq!(
            (pass[0].params_key.as_str(), pass[0].status.as_str()),
            ("", "pending")
        );

        run_backfill(&db, "").await;
        assert_eq!(count().await, 501);
        assert_eq!(backfills(&db).await[0].status, "done");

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

/// A worker not seen within the announcement window no longer counts: its
/// types leave the effective set (the default returns) until it is back.
/// A type is new when no worker in the window announced it — the default
/// in effect never hides it.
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
        run_backfill(&db, "").await;
        let age = |days: i32, id: uuid::Uuid| {
            Statement::from_sql_and_values(
                sea_orm::DbBackend::Postgres,
                "UPDATE worker SET last_seen_at = now() - make_interval(days => $1) WHERE id = $2",
                [days.into(), id.into()],
            )
        };
        let window = thumbnail_types::ANNOUNCEMENT_DAYS;
        db.execute_raw(age(window - 1, w.id)).await.expect("age");
        assert_eq!(
            thumbnail_types::effective(&db).await.expect("effective"),
            [SVG]
        );

        db.execute_raw(age(window + 1, w.id)).await.expect("age");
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
        assert_eq!(queued[0].status, "pending", "re-armed");
        run_backfill(&db, "").await;
        assert!(thumbnails_task(&db, &drawing).await.is_some());
        drop(back);
        eventually("the session to end", || async {
            !state.workers.connected().contains(&w.id)
        })
        .await;

        // A JPEG renderer after a BMP-only period that lapsed (the default
        // covering JPEG meanwhile): JPEG is new, its pass re-armed.
        db.execute_raw(age(window + 1, w.id)).await.expect("age");
        let (narrow, _) = new_worker(&db, "bmp-lapsed").await;
        announce(&db, narrow.id, &["image/bmp"]).await;
        db.execute_raw(age(window + 1, narrow.id))
            .await
            .expect("age");
        run_backfill(&db, "").await;
        let (jpeg, _) = new_worker(&db, "jpeg-renderer").await;
        assert_eq!(
            announce(&db, jpeg.id, &["image/jpeg"]).await,
            ["image/jpeg"]
        );
        assert_eq!(backfills(&db).await[0].status, "pending", "re-armed");

        std::fs::remove_dir_all(root).ok();
        db.close().await.expect("close scratch db");
    });
}
