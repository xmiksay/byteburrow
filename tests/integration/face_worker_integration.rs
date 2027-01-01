//! The `faces` round trip (#120) against a fake worker, on a scratch
//! database: an image gets a `faces` task core never runs; a worker's
//! result is validated, stored (faces + embeddings), matched against the
//! confirmed exemplars and creates the model's HNSW index once; a second
//! model's task is assigned only to a worker serving it and carries the
//! stored faces; a result whose faces do not pair with the stored ones (count,
//! bbox overlap) is a conflict, a reordered one pairs by overlap;
//! garbage collection removes the faces with the image.

use crate::common;
use crate::worker_ws_integration::{Socket, new_worker, next_assign, send_msg, server};

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use byteburrow::entity::{face, meta, task};
use byteburrow::face::{FACEONNX, SFACE};
use byteburrow::job::queue;
use byteburrow::storage::Storage;
use byteburrow::web;
use byteburrow_worker::api::{
    BBox, CoreMessage, DETECTOR_ID, DETECTOR_VERSION, DetectedFace, EmbedModelRef, Envelope,
    FaceModel, FacesParams, FacesResult, ModelRef, TaskResult, WorkerMessage, announce_face_models,
};
use common::face::{State, contact, embed, insert, vector};
use common::*;
use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait, QueryFilter,
    QueryOrder, Statement,
};
use sha2::{Digest, Sha256};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

fn result(model: &FaceModel, embeddings: &[Vec<f32>]) -> FacesResult {
    FacesResult {
        faces: embeddings
            .iter()
            .enumerate()
            .map(|(i, e)| {
                let norm = e.iter().map(|x| x * x).sum::<f32>().sqrt();
                DetectedFace {
                    bbox: BBox {
                        x: 0.05 + 0.3 * i as f32,
                        y: 0.2,
                        w: 0.25,
                        h: 0.4,
                    },
                    landmarks: [[0.1 + 0.3 * i as f32, 0.3]; 5],
                    score: 0.95,
                    embedding: e.iter().map(|x| x / norm).collect(),
                }
            })
            .collect(),
        detector: ModelRef {
            id: DETECTOR_ID.into(),
            version: DETECTOR_VERSION.into(),
        },
        model: EmbedModelRef {
            id: model.id.into(),
            version: model.version.into(),
            dim: model.dim,
        },
    }
}

async fn post_result(
    db: &DatabaseConnection,
    task_id: uuid::Uuid,
    token: &str,
    body: String,
) -> (StatusCode, String) {
    let req = Request::builder()
        .method(Method::POST)
        .uri(format!("/api/worker/tasks/{task_id}/result"))
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .expect("request");
    let app = web::routes().with_state(make_state(db.clone()));
    let (s, _, text) = send(app, req).await;
    (s, text)
}

fn wire(r: FacesResult) -> String {
    serde_json::to_string(&Envelope::new(TaskResult::Faces(r))).expect("encode")
}

async fn faces_task(db: &DatabaseConnection, hash: &[u8], model: &FaceModel) -> task::Model {
    task::Entity::find()
        .filter(task::Column::Hash.eq(hash.to_vec()))
        .filter(task::Column::Kind.eq(queue::KIND_FACES))
        .filter(task::Column::ParamsKey.eq(model.key()))
        .one(db)
        .await
        .expect("query")
        .expect("faces task")
}

async fn hnsw_indexes(db: &DatabaseConnection) -> i64 {
    db.query_one_raw(Statement::from_string(
        DbBackend::Postgres,
        "SELECT count(*) AS n FROM pg_indexes \
         WHERE tablename = 'face_embedding' AND indexdef ILIKE '%USING hnsw%'",
    ))
    .await
    .expect("query")
    .expect("row")
    .try_get("", "n")
    .expect("n")
}

async fn connect_serving(addr: std::net::SocketAddr, token: &str, models: &[FaceModel]) -> Socket {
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
    send_msg(
        &mut socket,
        WorkerMessage::Hello {
            ops: vec![queue::KIND_FACES.into()],
            capacity: 1,
            worker_version: "test".into(),
            models: Some(announce_face_models(models)),
            waits: 0,
            content_types: Default::default(),
        },
    )
    .await;
    assert!(matches!(
        crate::worker_ws_integration::next(&mut socket).await,
        Some(CoreMessage::Welcome { .. })
    ));
    socket
}

#[test]
fn a_faces_result_is_stored_matched_indexed_and_reused_by_a_second_model() {
    runtime().block_on(async {
        let (_scratch, db, addr, _state) = server().await;
        let owner = make_user(&db, "fw", "pw").await;
        let (stor, root) = make_storage(&db, &owner).await;
        let storage = Storage::new(stor);
        let bytes = common::image::bmp(8, 8, uniq().as_bytes());
        let hash = Sha256::digest(&bytes).to_vec();
        storage
            .put_bytes(&db, "people.bmp", &bytes)
            .await
            .expect("put");
        let sface_task = faces_task(&db, &hash, &SFACE).await;
        assert_eq!(sface_task.params["model_id"], "sface");

        // Core never runs it, worker or not.
        let ran = byteburrow::job::run_tasks_until_settled(&db, &[sface_task.id])
            .await
            .expect("run");
        assert_eq!(ran, 0);

        // Alice has a confirmed exemplar along axis 0.
        let alice = contact(&db, "alice").await;
        let exemplar = insert(
            &db,
            b"another image",
            0,
            State {
                contact_id: Some(alice.id),
                confirmed: true,
                pinned: true,
                ..Default::default()
            },
        )
        .await;
        embed(&db, exemplar.id, &SFACE, &vector(128, 0, 0.0)).await;

        // A worker serving SFace takes the task (a FaceONNX-only claim
        // would not).
        let (w, token) = new_worker(&db, "faces-a").await;
        let none =
            queue::claim_for_worker(&db, &[queue::KIND_FACES], w.id, 5, &[FACEONNX.key()], &[])
                .await
                .expect("claim");
        assert!(none.is_empty(), "not a model the worker serves");
        let claimed =
            queue::claim_for_worker(&db, &[queue::KIND_FACES], w.id, 5, &[SFACE.key()], &[])
                .await
                .expect("claim");
        assert_eq!(
            claimed.iter().map(|t| t.id).collect::<Vec<_>>(),
            [sface_task.id]
        );

        // Invalid results are refused and store nothing.
        let mut bad = result(&SFACE, &[vector(128, 0, 0.1)]);
        bad.faces[0].embedding.pop();
        let (s, text) = post_result(&db, sface_task.id, &token, wire(bad)).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{text}");
        let mut nan = result(&SFACE, &[vector(128, 0, 0.1)]);
        nan.faces[0].bbox.x = f32::NAN;
        let body = wire(nan).replace("NaN", "null");
        assert_eq!(
            post_result(&db, sface_task.id, &token, body).await.0,
            StatusCode::BAD_REQUEST
        );
        let wrong = result(&FACEONNX, &[vector(512, 0, 0.1)]);
        assert_eq!(
            post_result(&db, sface_task.id, &token, wire(wrong)).await.0,
            StatusCode::BAD_REQUEST
        );

        // Face 0 looks like Alice, face 1 like nobody known.
        let good = result(&SFACE, &[vector(128, 0, 0.1), vector(128, 5, 0.0)]);
        let (s, text) = post_result(&db, sface_task.id, &token, wire(good)).await;
        assert_eq!(s, StatusCode::OK, "{text}");
        assert_eq!(faces_task(&db, &hash, &SFACE).await.status, "done");
        let faces = face::Entity::find()
            .filter(face::Column::Hash.eq(hash.clone()))
            .order_by_asc(face::Column::FaceIndex)
            .all(&db)
            .await
            .expect("faces");
        assert_eq!(faces.len(), 2);
        assert_eq!(
            (faces[0].contact_id, faces[0].confirmed),
            (Some(alice.id), false),
            "a suggestion"
        );
        assert_eq!(faces[1].contact_id, None);
        assert!((faces[1].bbox_x - 0.35).abs() < 1e-6 && faces[1].landmarks.len() == 10);
        let m = meta::Entity::find_by_id(hash.clone())
            .one(&db)
            .await
            .expect("q")
            .expect("meta");
        assert_eq!(
            m.custom["face_embeddings"],
            serde_json::json!([alice.id, null])
        );
        assert_eq!(hnsw_indexes(&db).await, 1, "SFace's index");
        let cluster = db
            .query_one_raw(Statement::from_string(
                DbBackend::Postgres,
                "SELECT count(*) AS n FROM task WHERE kind = 'face_cluster'",
            ))
            .await
            .expect("q")
            .expect("row");
        assert_eq!(
            cluster.try_get::<i64>("", "n").expect("n"),
            1,
            "the unknown face is clustered"
        );

        // A second model: its task goes to a worker serving it, with the
        // stored faces, so the worker only embeds.
        let txn_db = &db;
        queue::enqueue_faces(txn_db, &hash, &FACEONNX, queue::OnExisting::Keep)
            .await
            .expect("enqueue");
        queue::wake();
        let (_, token_b) = new_worker(&db, "faces-b").await;
        let mut socket = connect_serving(addr, &token_b, &[FACEONNX]).await;
        let assigned = next_assign(&mut socket).await;
        assert_eq!(assigned.kind, queue::KIND_FACES);
        let params: FacesParams = serde_json::from_value(assigned.params.clone()).expect("params");
        assert_eq!(
            (params.model_id.as_str(), params.model_version.as_str()),
            (FACEONNX.id, FACEONNX.version)
        );
        let stored = params.faces.expect("the stored faces");
        assert_eq!(stored.len(), 2);
        assert!(
            (stored[1].bbox.x - 0.35).abs() < 1e-6
                && (stored[1].landmarks[0][0] - 0.4).abs() < 1e-6
        );

        // Disagreeing on the face count is a (retryable) conflict.
        let three = result(
            &FACEONNX,
            &[
                vector(512, 0, 0.0),
                vector(512, 1, 0.0),
                vector(512, 2, 0.0),
            ],
        );
        let (s, text) = post_result(&db, assigned.task_id, &token_b, wire(three)).await;
        assert_eq!(s, StatusCode::CONFLICT, "{text}");
        // So is a face that pairs with no stored one (the worker's own
        // detection, raced by the stored faces).
        let mut moved = result(&FACEONNX, &[vector(512, 0, 0.0), vector(512, 1, 0.0)]);
        moved.faces[1].bbox.y = 0.55;
        let (s, text) = post_result(&db, assigned.task_id, &token_b, wire(moved)).await;
        assert_eq!(s, StatusCode::CONFLICT, "{text}");
        // The same faces in another order pair by overlap, not by position.
        let mut two = result(&FACEONNX, &[vector(512, 0, 0.0), vector(512, 1, 0.0)]);
        two.faces.reverse();
        let (s, text) = post_result(&db, assigned.task_id, &token_b, wire(two)).await;
        assert_eq!(s, StatusCode::OK, "{text}");
        let paired = db
            .query_all_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "SELECT f.face_index AS i, (e.embedding::vector::real[])[f.face_index + 1] AS v \
                 FROM face_embedding e JOIN face f ON f.id = e.face_id \
                 WHERE f.hash = $1 AND e.model_id = $2 ORDER BY f.face_index",
                [hash.clone().into(), FACEONNX.id.into()],
            ))
            .await
            .expect("q");
        let paired: Vec<(i16, f32)> = paired
            .iter()
            .map(|r| {
                (
                    r.try_get("", "i").expect("i"),
                    r.try_get("", "v").expect("v"),
                )
            })
            .collect();
        assert_eq!(paired, [(0, 1.0), (1, 1.0)], "face i embedded along axis i");
        let embeddings = db
            .query_one_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "SELECT count(*) AS n FROM face_embedding e JOIN face f ON f.id = e.face_id \
                 WHERE f.hash = $1",
                [hash.clone().into()],
            ))
            .await
            .expect("q")
            .expect("row");
        assert_eq!(
            embeddings.try_get::<i64>("", "n").expect("n"),
            4,
            "two models × two faces"
        );
        assert_eq!(hnsw_indexes(&db).await, 2, "one index per model identity");
        drop(socket);

        // GC: the image goes, its faces and embeddings with it.
        storage.remove(&db, "people.bmp").await.expect("remove");
        let left = face::Entity::find()
            .filter(face::Column::Hash.eq(hash.clone()))
            .all(&db)
            .await
            .expect("faces");
        assert!(left.is_empty());
        let orphans = db
            .query_one_raw(Statement::from_string(
                DbBackend::Postgres,
                "SELECT count(*) AS n FROM face_embedding e \
                 WHERE NOT EXISTS (SELECT 1 FROM face f WHERE f.id = e.face_id)",
            ))
            .await
            .expect("q")
            .expect("row");
        assert_eq!(orphans.try_get::<i64>("", "n").expect("n"), 0);
        let _ = std::fs::remove_dir_all(root);
    });
}

/// A new model's backfill (ADR 0020 decision 7) queues the images with
/// faces and those no model has looked at, but not the images another
/// model already found no faces in.
#[test]
fn a_backfill_skips_images_known_to_have_no_faces() {
    runtime().block_on(async {
        let (_scratch, db) = common::face::scratch().await;
        let owner = make_user(&db, "fw_backfill", "pw").await;
        let (stor, _root) = make_storage(&db, &owner).await;
        let storage = Storage::new(stor);
        let mut hashes = Vec::new();
        for name in ["empty", "people", "new"] {
            let bytes = common::image::bmp(8, 8, format!("{name}{}", uniq()).as_bytes());
            storage
                .put_bytes(&db, &format!("{name}.bmp"), &bytes)
                .await
                .expect("put");
            hashes.push(Sha256::digest(&bytes).to_vec());
        }
        let (empty, people, new) = (&hashes[0], &hashes[1], &hashes[2]);
        for hash in [empty, people] {
            db.execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "UPDATE task SET status = 'done' WHERE hash = $1 AND kind = 'faces'",
                [hash.clone().into()],
            ))
            .await
            .expect("done");
        }
        insert(&db, people, 0, State::default()).await;

        byteburrow::face::backfill::enqueue_all(&db, &FACEONNX)
            .await
            .expect("backfill");
        let queued = task::Entity::find()
            .filter(task::Column::Kind.eq(queue::KIND_FACES))
            .filter(task::Column::ParamsKey.eq(FACEONNX.key()))
            .all(&db)
            .await
            .expect("tasks");
        let mut got: Vec<&Vec<u8>> = queued.iter().map(|t| &t.hash).collect();
        got.sort();
        let mut want = vec![people, new];
        want.sort();
        assert_eq!(got, want);
    });
}

async fn count_tasks(db: &DatabaseConnection, kind: &str, status: Option<&str>) -> i64 {
    db.query_one_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "SELECT count(*) AS n FROM task WHERE kind = $1 AND ($2::text IS NULL OR status = $2)",
        [kind.into(), status.map(str::to_string).into()],
    ))
    .await
    .expect("q")
    .expect("row")
    .try_get("", "n")
    .expect("n")
}

/// A model that leaves the queued set loses its done backfill at the next
/// start, so coming back queues a fresh one for the images stored meanwhile.
#[test]
fn a_model_coming_back_is_backfilled_again() {
    runtime().block_on(async {
        let (_scratch, db) = common::face::scratch().await;
        for model in [&SFACE, &FACEONNX] {
            queue::enqueue_face_backfill(&db, model)
                .await
                .expect("enqueue");
        }
        db.execute_raw(Statement::from_string(
            DbBackend::Postgres,
            "UPDATE task SET status = 'done' WHERE kind = 'face_backfill'",
        ))
        .await
        .expect("done");

        // A start with SFace only forgets FaceONNX's backfill.
        let dropped = queue::forget_face_backfills(&db, &[SFACE])
            .await
            .expect("forget");
        assert_eq!(dropped, 1);
        assert_eq!(
            count_tasks(&db, queue::KIND_FACE_BACKFILL, Some("done")).await,
            1
        );

        // A start with both queues FaceONNX's again; SFace's stays done.
        queue::forget_face_backfills(&db, &[SFACE, FACEONNX])
            .await
            .expect("forget");
        for model in [&SFACE, &FACEONNX] {
            queue::enqueue_face_backfill(&db, model)
                .await
                .expect("enqueue");
        }
        assert_eq!(
            count_tasks(&db, queue::KIND_FACE_BACKFILL, Some("done")).await,
            1
        );
        assert_eq!(
            count_tasks(&db, queue::KIND_FACE_BACKFILL, Some("pending")).await,
            1
        );
    });
}

/// GC of an image whose face was a confirmed exemplar queues the re-match;
/// one whose face was clustered queues the clustering. Plain faces queue
/// neither.
#[test]
fn gc_of_exemplars_and_cluster_members_queues_rematch_and_clustering() {
    runtime().block_on(async {
        let (_scratch, db) = common::face::scratch().await;
        let owner = make_user(&db, "fw_gc", "pw").await;
        let (stor, root) = make_storage(&db, &owner).await;
        let storage = Storage::new(stor);
        let alice = contact(&db, "alice-gc").await;
        let put = async |name: &str, state: State| {
            let bytes = common::image::bmp(8, 8, format!("{name}{}", uniq()).as_bytes());
            storage.put_bytes(&db, name, &bytes).await.expect("put");
            insert(&db, &Sha256::digest(&bytes), 0, state).await;
        };
        put("plain.bmp", State::default()).await;
        put(
            "exemplar.bmp",
            State {
                contact_id: Some(alice.id),
                confirmed: true,
                ..Default::default()
            },
        )
        .await;
        put(
            "member.bmp",
            State {
                cluster_id: Some(uuid::Uuid::new_v4()),
                ..Default::default()
            },
        )
        .await;

        storage.remove(&db, "plain.bmp").await.expect("remove");
        assert_eq!(count_tasks(&db, queue::KIND_FACE_REMATCH, None).await, 0);
        assert_eq!(count_tasks(&db, queue::KIND_FACE_CLUSTER, None).await, 0);

        storage.remove(&db, "exemplar.bmp").await.expect("remove");
        assert_eq!(count_tasks(&db, queue::KIND_FACE_REMATCH, None).await, 1);
        assert_eq!(count_tasks(&db, queue::KIND_FACE_CLUSTER, None).await, 0);

        storage.remove(&db, "member.bmp").await.expect("remove");
        assert_eq!(count_tasks(&db, queue::KIND_FACE_CLUSTER, None).await, 1);
        let _ = std::fs::remove_dir_all(root);
    });
}
