//! #118 over a real socket, each test on a scratch database of its own (a
//! connected worker claims every due `metadata` task, which would race the
//! other suites): the real `byteburrow-worker` client processes a task end
//! to end; with a hand-driven client, core never exceeds the capacity,
//! heartbeats and failures are fenced to the worker's own tasks, and a
//! disconnect or a revoke returns its leases to the queue at once.

use crate::common;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use byteburrow::entity::{meta, photo, task, user, worker};
use byteburrow::job::queue;
use byteburrow::migration::Migrator;
use byteburrow::storage::Storage;
use byteburrow::web::{self, AppState};
use byteburrow_worker::api::{Assignment, CoreMessage, Envelope, WorkerMessage};
use common::image::jpeg_with_exif;
use common::scratch::{ScratchDb, scratch_db_with};
use common::*;
use futures_util::{SinkExt, StreamExt};
use sea_orm::{ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, Set};
use sea_orm_migration::MigratorTrait;
use secrecy::ExposeSecret;
use sha2::{Digest, Sha256};
use tokio_tungstenite::tungstenite::{self, client::IntoClientRequest};

pub(crate) type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// A migrated scratch DB served on a loopback port.
pub(crate) async fn server() -> (ScratchDb, DatabaseConnection, SocketAddr, Arc<AppState>) {
    let (scratch, db) = scratch_db_with(test_db().await, 8).await;
    Migrator::up(&db, None).await.expect("migrate scratch db");
    let state = make_state(db.clone());
    let app = web::routes().with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
    });
    (scratch, db, addr, state)
}

pub(crate) async fn new_worker(db: &DatabaseConnection, name: &str) -> (worker::Model, String) {
    let (row, token) = byteburrow::auth::worker::create(db, name.into(), None)
        .await
        .expect("create worker");
    (row, token.expose_secret().to_string())
}

/// Write a unique JPEG at `path`; returns its content hash.
async fn put_image(db: &DatabaseConnection, storage: &Storage, path: &str) -> Vec<u8> {
    let mut bytes = jpeg_with_exif();
    bytes.extend_from_slice(uniq().as_bytes());
    storage
        .put_bytes(db, path, &bytes)
        .await
        .expect("put image");
    Sha256::digest(&bytes).to_vec()
}

async fn metadata_task(db: &DatabaseConnection, hash: &[u8]) -> task::Model {
    task::Entity::find()
        .filter(task::Column::Hash.eq(hash.to_vec()))
        .filter(task::Column::Kind.eq(queue::KIND_METADATA))
        .one(db)
        .await
        .expect("query task")
        .expect("metadata task")
}

/// Poll `check` every 50 ms until it holds (10 s at most).
pub(crate) async fn eventually<F, Fut>(what: &str, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    for _ in 0..200 {
        if check().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for {what}");
}

async fn connect(addr: SocketAddr, token: &str, capacity: u32) -> Socket {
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
    let hello = WorkerMessage::Hello {
        ops: vec![queue::KIND_METADATA.into()],
        capacity,
        worker_version: "test".into(),
        models: None,
        waits: 0,
        content_types: Default::default(),
    };
    send_msg(&mut socket, hello).await;
    assert!(matches!(
        next(&mut socket).await,
        Some(CoreMessage::Welcome { .. })
    ));
    socket
}

pub(crate) async fn send_msg(socket: &mut Socket, msg: WorkerMessage) {
    let text = serde_json::to_string(&Envelope::new(msg)).expect("encode");
    socket
        .send(tungstenite::Message::Text(text.into()))
        .await
        .expect("send");
}

/// The next core message within 10 s; `None` when the connection ended.
pub(crate) async fn next(socket: &mut Socket) -> Option<CoreMessage> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let frame = tokio::time::timeout_at(deadline, socket.next())
            .await
            .expect("no message from core in time");
        match frame {
            Some(Ok(tungstenite::Message::Text(text))) => {
                let env: Envelope<CoreMessage> = serde_json::from_str(&text).expect("decode");
                return Some(env.msg);
            }
            Some(Ok(tungstenite::Message::Close(_))) | None | Some(Err(_)) => return None,
            Some(Ok(_)) => {}
        }
    }
}

pub(crate) async fn next_assign(socket: &mut Socket) -> Assignment {
    match next(socket).await {
        Some(CoreMessage::Assign(a)) => a,
        other => panic!("expected an assignment, got {other:?}"),
    }
}

async fn get_content(db: &DatabaseConnection, task_id: uuid::Uuid, token: &str) -> StatusCode {
    let req = Request::builder()
        .method(Method::GET)
        .uri(format!("/api/worker/tasks/{task_id}/content"))
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .expect("request");
    let app = web::routes().with_state(make_state(db.clone()));
    send(app, req).await.0
}

#[test]
fn a_real_worker_processes_a_metadata_task_end_to_end() {
    runtime().block_on(async {
        let (_scratch, db, addr, state) = server().await;
        let owner = make_user(&db, "rt", "pw").await;
        let (stor, root) = make_storage(&db, &owner).await;
        let hash = put_image(&db, &Storage::new(stor), "trip/beach.jpg").await;
        let (w, token) = new_worker(&db, "round-trip").await;

        let config = byteburrow_worker::config::WorkerConfig::from_vars([
            (
                "BYTEBURROW_WORKER__CORE_URL".to_string(),
                format!("http://{addr}"),
            ),
            ("BYTEBURROW_WORKER__TOKEN".to_string(), token),
        ])
        .expect("worker config");
        let client = tokio::spawn(byteburrow_worker::client::run(
            config,
            byteburrow_worker::ops::all(Default::default(), None, None),
        ));

        eventually("the worker to finish the task", || async {
            metadata_task(&db, &hash).await.status == "done"
        })
        .await;
        let done = metadata_task(&db, &hash).await;
        assert_eq!(done.worker_id, Some(w.id), "run by the worker, not core");
        let row = photo::Entity::find_by_id(hash.clone())
            .one(&db)
            .await
            .expect("query photo")
            .expect("photo row from the worker's EXIF");
        assert!((row.latitude.expect("lat") - (50.0 + 5.0 / 60.0)).abs() < 1e-9);
        let meta_row = meta::Entity::find_by_id(hash.clone())
            .one(&db)
            .await
            .expect("query meta")
            .expect("meta row");
        assert_eq!(meta_row.custom["exif"]["make"], "Nikon");
        assert!(state.workers.connected().contains(&w.id));
        let mut served = queue::served_kinds(&db, Duration::from_secs(120))
            .await
            .unwrap();
        served.sort();
        assert_eq!(
            served,
            [
                queue::KIND_ANALYZE,
                queue::KIND_AUDIO_META,
                queue::KIND_METADATA,
                queue::KIND_THUMBNAILS
            ],
            "the hello's ops are recorded"
        );

        client.abort();
        eventually("the server to notice the disconnect", || async {
            !state.workers.connected().contains(&w.id)
        })
        .await;
        tokio::time::sleep(Duration::from_millis(1200)).await;
        // Liveness is `last_seen_at`, recorded at the disconnect too.
        assert!(
            !queue::served_kinds(&db, Duration::from_secs(120))
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            queue::served_kinds(&db, Duration::from_secs(1))
                .await
                .unwrap()
                .is_empty()
        );

        std::fs::remove_dir_all(root).ok();
        db.close().await.expect("close scratch db");
    });
}

#[test]
fn leases_follow_the_connection_and_stay_with_their_worker() {
    runtime().block_on(async {
        let (_scratch, db, addr, state) = server().await;
        let owner = make_user(&db, "lease", "pw").await;
        let (stor, root) = make_storage(&db, &owner).await;
        let storage = Storage::new(stor);
        let (a, a_token) = new_worker(&db, "a").await;
        let (_, b_token) = new_worker(&db, "b").await;

        let mut socket = connect(addr, &a_token, 1).await;
        let one = put_image(&db, &storage, "one.jpg").await;
        let first = next_assign(&mut socket).await;
        let one_task = metadata_task(&db, &one).await;
        assert_eq!(first.task_id, one_task.id);
        assert_eq!(
            (first.content_type.as_str(), first.name.as_deref()),
            ("image/jpeg", Some("one.jpg"))
        );
        assert_eq!(one_task.worker_id, Some(a.id));
        assert_eq!(
            get_content(&db, first.task_id, &b_token).await,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            get_content(&db, first.task_id, &a_token).await,
            StatusCode::OK
        );

        // Capacity 1 is in use: the second image waits.
        let two = put_image(&db, &storage, "two.jpg").await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(metadata_task(&db, &two).await.status, "pending");

        // A heartbeat for a task it does not hold is answered with a cancel.
        let stranger = uuid::Uuid::now_v7();
        send_msg(&mut socket, WorkerMessage::Heartbeat { task_id: stranger }).await;
        assert_eq!(
            next(&mut socket).await,
            Some(CoreMessage::Cancel { task_id: stranger })
        );
        send_msg(
            &mut socket,
            WorkerMessage::Heartbeat {
                task_id: first.task_id,
            },
        )
        .await;

        // A reported failure frees the slot for the next task.
        let fail = WorkerMessage::Fail {
            task_id: first.task_id,
            error: "decoder exploded".into(),
            retryable: true,
        };
        send_msg(&mut socket, fail).await;
        let second = next_assign(&mut socket).await;
        assert_eq!(second.task_id, metadata_task(&db, &two).await.id);
        let failed = metadata_task(&db, &one).await;
        assert_eq!(
            (failed.status.as_str(), failed.last_error.as_deref()),
            ("pending", Some("decoder exploded"))
        );

        // Dropping the connection returns the held task at once.
        drop(socket);
        eventually("the lease to be released", || async {
            let t = metadata_task(&db, &two).await;
            t.status == "pending" && t.worker_id.is_none()
        })
        .await;

        // Revoking a connected worker closes its connection and releases
        // its task too.
        let mut socket = connect(addr, &a_token, 1).await;
        let again = next_assign(&mut socket).await;
        assert_eq!(again.task_id, second.task_id);
        let mut am: user::ActiveModel = make_user(&db, "lease-admin", "pw").await.into();
        am.admin = Set(true);
        let admin = am.update(&db).await.expect("admin");
        let req = Request::builder()
            .method(Method::DELETE)
            .uri(format!("/api/admin/workers/{}", a.id))
            .header(header::AUTHORIZATION, bearer(&db, &admin).await)
            .body(Body::empty())
            .expect("request");
        let app = web::routes().with_state(state.clone());
        assert_eq!(send(app, req).await.0, StatusCode::OK);
        assert_eq!(next(&mut socket).await, None, "connection closed");
        let t = metadata_task(&db, &two).await;
        assert_eq!((t.status.as_str(), t.worker_id), ("pending", None));

        std::fs::remove_dir_all(root).ok();
        db.close().await.expect("close scratch db");
    });
}

#[test]
fn an_expired_lease_frees_its_slot_on_a_live_connection() {
    runtime().block_on(async {
        let (_scratch, db, addr, _state) = server().await;
        let owner = make_user(&db, "expired", "pw").await;
        let (stor, root) = make_storage(&db, &owner).await;
        let storage = Storage::new(stor);
        let (_, token) = new_worker(&db, "expired").await;

        let mut socket = connect(addr, &token, 1).await;
        let one = put_image(&db, &storage, "one.jpg").await;
        let first = next_assign(&mut socket).await;
        assert_eq!(first.task_id, metadata_task(&db, &one).await.id);
        let two = put_image(&db, &storage, "two.jpg").await;

        // The worker dropped the task silently (a lease-lost 404) and never
        // heartbeated: once the lease lapses, the slot is free again even
        // though the row still names this worker.
        use sea_orm::ConnectionTrait;
        db.execute_raw(sea_orm::Statement::from_sql_and_values(
            sea_orm::DbBackend::Postgres,
            "UPDATE task SET lease_until = now() - interval '1 second' WHERE id = $1",
            [first.task_id.into()],
        ))
        .await
        .expect("expire the lease");
        queue::wake();
        let next = next_assign(&mut socket).await;
        let two_task = metadata_task(&db, &two).await;
        assert!(
            [first.task_id, two_task.id].contains(&next.task_id),
            "an assignment after the lease lapsed"
        );

        drop(socket);
        std::fs::remove_dir_all(root).ok();
        db.close().await.expect("close scratch db");
    });
}

/// Stands in for the `faces` op whose models finished loading late.
struct LateFaces;

impl byteburrow_worker::ops::Op for LateFaces {
    fn kind(&self) -> &'static str {
        queue::KIND_FACES
    }

    fn run(
        &self,
        _task: &Assignment,
        _core: &dyn byteburrow_worker::ops::CoreData,
    ) -> Result<byteburrow_worker::ops::Output, byteburrow_worker::ops::OpError> {
        Err(byteburrow_worker::ops::OpError::retryable(
            "not in this test",
        ))
    }

    fn models(&self) -> Vec<byteburrow_worker::api::FaceModel> {
        vec![byteburrow::face::SFACE]
    }
}

#[test]
fn ops_added_while_connected_are_announced_by_reconnecting() {
    runtime().block_on(async {
        let (_scratch, db, addr, state) = server().await;
        let (w, token) = new_worker(&db, "late-faces").await;
        let config = byteburrow_worker::config::WorkerConfig::from_vars([
            (
                "BYTEBURROW_WORKER__CORE_URL".to_string(),
                format!("http://{addr}"),
            ),
            ("BYTEBURROW_WORKER__TOKEN".to_string(), token),
        ])
        .expect("worker config");
        let base = byteburrow_worker::ops::all(Default::default(), None, None);
        let (tx, rx) = tokio::sync::watch::channel(base.clone());
        let client = tokio::spawn(byteburrow_worker::client::run_watched(config, rx));
        eventually("the worker to connect", || async {
            state.workers.connected().contains(&w.id)
        })
        .await;
        let served = || async {
            let mut kinds = queue::served_kinds(&db, Duration::from_secs(120))
                .await
                .expect("served");
            kinds.sort();
            kinds
        };
        assert_eq!(
            served().await,
            [
                queue::KIND_ANALYZE,
                queue::KIND_AUDIO_META,
                queue::KIND_METADATA,
                queue::KIND_THUMBNAILS
            ]
        );

        let mut ops = base;
        ops.push(Arc::new(LateFaces));
        tx.send(ops).expect("send");
        eventually("the new hello to announce faces", || async {
            served().await.contains(&queue::KIND_FACES.to_string())
        })
        .await;
        client.abort();
        db.close().await.expect("close scratch db");
    });
}
