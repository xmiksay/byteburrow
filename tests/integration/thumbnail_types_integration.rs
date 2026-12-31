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

/// A write that read the effective set before a hello newly announcing a
/// type commits before the announcement (and its backfill) does: the
/// backfill then finds its content, so none is missed in between.
#[test]
fn a_write_in_flight_commits_before_an_announcement() {
    use sea_orm::TransactionTrait;
    runtime().block_on(async {
        let (_scratch, db, _addr, _state) = server().await;
        let (w, _token) = new_worker(&db, "svg-announcer").await;

        let writer = db.begin().await.expect("begin");
        assert!(!thumbnail_types::wanted(&writer, SVG).await.expect("wanted"));
        let announcing = tokio::spawn({
            let db = db.clone();
            async move {
                thumbnail_types::announce(&db, w.id, &[queue::KIND_THUMBNAILS], &[SVG.into()]).await
            }
        });
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(!announcing.is_finished(), "waits for the writer");
        assert!(backfills(&db).await.is_empty());

        writer.commit().await.expect("commit");
        let new = announcing.await.expect("join").expect("announce");
        assert_eq!(new, [SVG]);
        assert_eq!(backfills(&db).await.len(), 1);
        let next = db.begin().await.expect("begin");
        assert!(thumbnail_types::wanted(&next, SVG).await.expect("wanted"));
        next.commit().await.expect("commit");
        db.close().await.expect("close scratch db");
    });
}
