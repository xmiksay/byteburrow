//! #121: `analyze` (colours + keywords) is a worker-only task queued with
//! the thumbnails; a worker's result is validated, stored in `meta`
//! (`keywords`, `custom.colors`) without touching tags or other custom
//! keys, and a result without keywords keeps the stored ones. The photo
//! listings read keywords and colours from `meta` and filter by them,
//! scoped like before.

use crate::common;
use crate::worker_ws_integration::new_worker;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use byteburrow::entity::{meta, photo, task};
use byteburrow::job::queue;
use byteburrow::storage::Storage;
use byteburrow::web;
use byteburrow_worker::api::{AnalyzeResult, ColorShare, Envelope, MAX_KEYWORD_CHARS, TaskResult};
use common::image::bmp;
use common::*;
use sea_orm::{ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, Set};
use serde_json::json;
use sha2::{Digest, Sha256};

async fn task_of(db: &DatabaseConnection, hash: &[u8], kind: &str) -> Option<task::Model> {
    task::Entity::find()
        .filter(task::Column::Hash.eq(hash.to_vec()))
        .filter(task::Column::Kind.eq(kind))
        .one(db)
        .await
        .expect("query task")
}

/// A fresh image in a fresh storage; returns its hash and the storage root.
async fn image(db: &DatabaseConnection) -> (Vec<u8>, std::path::PathBuf) {
    let owner = make_user(db, "an", "pw").await;
    let (stor, root) = make_storage(db, &owner).await;
    let bytes = bmp(8, 8, &Sha256::digest(uniq().as_bytes()));
    Storage::new(stor)
        .put_bytes(db, "a.bmp", &bytes)
        .await
        .expect("put");
    (Sha256::digest(&bytes).to_vec(), root)
}

/// Lease `hash`'s task of `kind` to a fresh worker; returns the task and
/// the worker's token.
async fn lease(db: &DatabaseConnection, hash: &[u8], kind: &str) -> (task::Model, String) {
    let (w, token) = new_worker(db, &format!("analyze-{}", uniq())).await;
    let queued = task_of(db, hash, kind).await.expect("task queued");
    let mut claimed = queue::claim(db, &[kind], Some(&[queued.id]), 1)
        .await
        .expect("claim");
    let mut am: task::ActiveModel = claimed.remove(0).into();
    am.worker_id = Set(Some(w.id));
    (am.update(db).await.expect("lease to worker"), token)
}

async fn post(
    db: &DatabaseConnection,
    task: &task::Model,
    token: &str,
    body: String,
) -> StatusCode {
    let req = Request::builder()
        .method(Method::POST)
        .uri(format!("/api/worker/tasks/{}/result", task.id))
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .expect("request");
    let app = web::routes().with_state(make_state(db.clone()));
    send(app, req).await.0
}

fn wire(result: AnalyzeResult) -> String {
    serde_json::to_string(&Envelope::new(TaskResult::Analyze(result))).expect("encode")
}

fn color(name: &str, share: f64) -> ColorShare {
    ColorShare {
        name: name.into(),
        share,
    }
}

async fn meta_of(db: &DatabaseConnection, hash: &[u8]) -> Option<meta::Model> {
    meta::Entity::find_by_id(hash.to_vec())
        .one(db)
        .await
        .expect("query meta")
}

async fn status(db: &DatabaseConnection, id: uuid::Uuid) -> String {
    task::Entity::find_by_id(id)
        .one(db)
        .await
        .expect("query")
        .expect("task")
        .status
}

#[test]
fn analyze_is_queued_for_images_only_and_core_never_runs_it() {
    runtime().block_on(async {
        let db = test_db().await;
        let (hash, root) = image(db).await;
        let queued = task_of(db, &hash, queue::KIND_ANALYZE)
            .await
            .expect("analyze queued with the thumbnails");
        let ran = byteburrow::job::run_tasks_until_settled(db, &[queued.id])
            .await
            .expect("run");
        assert_eq!(ran, 0, "worker-only");
        let owner = make_user(db, "an_txt", "pw").await;
        let (stor, root2) = make_storage(db, &owner).await;
        let text = format!("notes {}", uniq());
        Storage::new(stor)
            .put_bytes(db, "n.txt", text.as_bytes())
            .await
            .expect("put");
        let text_hash = Sha256::digest(text.as_bytes()).to_vec();
        assert!(task_of(db, &text_hash, queue::KIND_ANALYZE).await.is_none());
        std::fs::remove_dir_all(root).ok();
        std::fs::remove_dir_all(root2).ok();
    });
}

#[test]
fn a_result_is_validated_and_stored_beside_the_other_meta() {
    runtime().block_on(async {
        let db = test_db().await;
        let (hash, root) = image(db).await;
        let tag = uuid::Uuid::now_v7();
        meta::ActiveModel {
            hash: Set(hash.clone()),
            tags: Set(vec![tag]),
            keywords: Set(vec!["old".into()]),
            custom: Set(json!({"exif": {"make": "Nikon"}, "colors": "legacy"})),
        }
        .insert(db)
        .await
        .expect("meta");
        let (task, token) = lease(db, &hash, queue::KIND_ANALYZE).await;

        for bad in [
            AnalyzeResult {
                colors: vec![color("chartreuse", 0.5)],
                keywords: None,
            },
            AnalyzeResult {
                colors: vec![color("blue", 1.2)],
                keywords: None,
            },
            AnalyzeResult {
                colors: vec![],
                keywords: Some(vec!["Beach".into()]),
            },
        ] {
            assert_eq!(
                post(db, &task, &token, wire(bad)).await,
                StatusCode::BAD_REQUEST
            );
        }
        let thumbs = r#"{"v":2,"kind":"thumbnails","none":true}"#.to_string();
        assert_eq!(
            post(db, &task, &token, thumbs).await,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(status(db, task.id).await, "leased", "nothing stored");

        let good = AnalyzeResult {
            colors: vec![color("blue", 0.6), color("white", 0.3)],
            keywords: Some(vec!["beach".into(), "blue sky".into()]),
        };
        assert_eq!(
            post(db, &task, &token, wire(good.clone())).await,
            StatusCode::OK
        );
        assert_eq!(status(db, task.id).await, "done");
        let row = meta_of(db, &hash).await.expect("meta");
        assert_eq!(row.keywords, ["beach", "blue sky"]);
        assert_eq!(row.tags, [tag]);
        assert_eq!(row.custom["exif"]["make"], "Nikon");
        assert_eq!(
            row.custom["colors"],
            json!([{"name": "blue", "share": 0.6}, {"name": "white", "share": 0.3}])
        );
        // The task is done: a second result has no lease to land on.
        assert_eq!(
            post(db, &task, &token, wire(good)).await,
            StatusCode::NOT_FOUND
        );

        // A forced re-run whose LLM failed: new colours, keywords kept.
        queue::enqueue(
            db,
            &hash,
            queue::KIND_ANALYZE,
            json!({}),
            "",
            queue::OnExisting::Rearm,
        )
        .await
        .expect("rearm");
        let (task, token) = lease(db, &hash, queue::KIND_ANALYZE).await;
        let colours_only = AnalyzeResult {
            colors: vec![color("red", 1.0)],
            keywords: None,
        };
        assert_eq!(
            post(db, &task, &token, wire(colours_only)).await,
            StatusCode::OK
        );
        let row = meta_of(db, &hash).await.expect("meta");
        assert_eq!(row.keywords, ["beach", "blue sky"]);
        assert_eq!(row.custom["colors"], json!([{"name": "red", "share": 1.0}]));

        // An LLM sure of nothing answers `[]`: no keywords is stored (the
        // old ones replaced) and the task is done.
        queue::enqueue(
            db,
            &hash,
            queue::KIND_ANALYZE,
            json!({}),
            "",
            queue::OnExisting::Rearm,
        )
        .await
        .expect("rearm");
        let (task, token) = lease(db, &hash, queue::KIND_ANALYZE).await;
        let unsure = AnalyzeResult {
            colors: vec![color("red", 1.0)],
            keywords: Some(vec![]),
        };
        assert_eq!(post(db, &task, &token, wire(unsure)).await, StatusCode::OK);
        assert_eq!(status(db, task.id).await, "done");
        assert!(meta_of(db, &hash).await.expect("meta").keywords.is_empty());
        std::fs::remove_dir_all(root).ok();
    });
}

#[test]
fn an_empty_result_completes_the_task_and_stores_nothing() {
    runtime().block_on(async {
        let db = test_db().await;
        let (hash, root) = image(db).await;
        let (task, token) = lease(db, &hash, queue::KIND_ANALYZE).await;
        let empty = wire(AnalyzeResult::default());
        assert_eq!(post(db, &task, &token, empty).await, StatusCode::OK);
        assert_eq!(status(db, task.id).await, "done");
        assert!(meta_of(db, &hash).await.is_none());
        std::fs::remove_dir_all(root).ok();
    });
}

/// Hex hashes of the caller's undated photos at `query`.
async fn listed(
    db: &DatabaseConnection,
    auth: &str,
    query: &str,
) -> (StatusCode, serde_json::Value) {
    let req = Request::builder()
        .uri(format!("/api/photo{query}"))
        .header(header::AUTHORIZATION, auth)
        .body(Body::empty())
        .expect("request");
    let (s, _, body) = send(full_app(db), req).await;
    (
        s,
        serde_json::from_str(&body).unwrap_or(serde_json::Value::Null),
    )
}

fn hashes(v: &serde_json::Value) -> Vec<String> {
    let mut out: Vec<String> = v
        .as_array()
        .expect("array")
        .iter()
        .map(|p| p["hash"].as_str().expect("hash").to_string())
        .collect();
    out.sort();
    out
}

#[test]
fn photos_carry_their_analysis_and_filter_by_keyword_and_colour() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "an_ph", "pw").await;
        let stranger = make_user(db, "an_st", "pw").await;
        let (stor, root) = make_storage(db, &owner).await;
        let storage = Storage::new(stor);
        let mut hex = Vec::new();
        for (name, keywords, colors) in [
            (
                "beach.bmp",
                vec!["sandy beach", "sea"],
                json!([{"name": "blue", "share": 0.5}]),
            ),
            (
                "forest.bmp",
                vec!["forest"],
                json!([{"name": "green", "share": 0.7}]),
            ),
            ("plain.bmp", vec![], json!(null)),
        ] {
            let bytes = bmp(8, 8, &Sha256::digest(uniq().as_bytes()));
            storage.put_bytes(db, name, &bytes).await.expect("put");
            let hash = Sha256::digest(&bytes).to_vec();
            photo::ActiveModel {
                hash: Set(hash.clone()),
                latitude: Set(Some(1.0)),
                longitude: Set(Some(2.0)),
                date: Set(None),
                place: Set(None),
            }
            .insert(db)
            .await
            .expect("photo");
            let custom = if colors.is_null() {
                json!({})
            } else {
                json!({"colors": colors})
            };
            meta::ActiveModel {
                hash: Set(hash.clone()),
                tags: Set(vec![]),
                keywords: Set(keywords.into_iter().map(String::from).collect()),
                custom: Set(custom),
            }
            .insert(db)
            .await
            .expect("meta");
            hex.push(hex::encode(&hash));
        }
        let auth = bearer(db, &owner).await;
        let (s, all) = listed(db, &auth, "").await;
        assert_eq!(s, StatusCode::OK);
        let mut every = hex.clone();
        every.sort();
        assert_eq!(hashes(&all), every);
        let beach = all
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["hash"] == hex[0])
            .expect("beach listed");
        assert_eq!(beach["keywords"], json!(["sandy beach", "sea"]));
        assert_eq!(beach["colors"], json!([{"name": "blue", "share": 0.5}]));

        assert_eq!(
            hashes(&listed(db, &auth, "?keyword=BEACH").await.1),
            [hex[0].clone()]
        );
        assert_eq!(
            hashes(&listed(db, &auth, "?keyword=%20sea%20").await.1),
            [hex[0].clone()]
        );
        // Normalised like stored keywords: case, inner spaces, symbols.
        assert_eq!(
            hashes(&listed(db, &auth, "?keyword=Sandy%20%20Beach!").await.1),
            [hex[0].clone()]
        );
        assert_eq!(
            hashes(&listed(db, &auth, "?color=green").await.1),
            [hex[1].clone()]
        );
        assert_eq!(
            hashes(&listed(db, &auth, "?keyword=beach&color=green").await.1),
            Vec::<String>::new()
        );
        // Both filters bind their own value: each must match the one photo.
        assert_eq!(
            hashes(&listed(db, &auth, "?keyword=sea&color=blue").await.1),
            [hex[0].clone()]
        );
        assert_eq!(
            hashes(&listed(db, &auth, "?keyword=forest&color=green").await.1),
            [hex[1].clone()]
        );
        assert_eq!(
            hashes(&listed(db, &auth, "?color=sky%20blue").await.1),
            Vec::<String>::new()
        );
        let too_long = format!("?keyword={}", "x".repeat(MAX_KEYWORD_CHARS + 1));
        assert_eq!(
            listed(db, &auth, &too_long).await.0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            listed(db, &auth, "?color=chartreuse").await.0,
            StatusCode::BAD_REQUEST
        );
        // `%` and `_` are no wildcards: normalised away, `f%t` is `ft`,
        // which no keyword contains (`forest` would match `f%t` as a pattern).
        assert_eq!(
            hashes(&listed(db, &auth, "?keyword=f%25t").await.1),
            Vec::<String>::new()
        );
        // Symbols only normalise to nothing: no keyword filter.
        assert_eq!(hashes(&listed(db, &auth, "?keyword=%25").await.1), every);

        // Scoped as before: a stranger finds nothing, filter or not.
        let other = bearer(db, &stranger).await;
        assert_eq!(
            hashes(&listed(db, &other, "?keyword=beach").await.1),
            Vec::<String>::new()
        );
        assert_eq!(
            hashes(&listed(db, &other, "").await.1),
            Vec::<String>::new()
        );
        std::fs::remove_dir_all(root).ok();
    });
}

/// The `?color=` filter's containment query is served by a GIN index.
#[test]
fn the_colour_filter_has_its_index() {
    use sea_orm::{ConnectionTrait, DbBackend, Statement};
    runtime().block_on(async {
        let db = test_db().await;
        let row = db
            .query_one_raw(Statement::from_string(
                DbBackend::Postgres,
                "SELECT indexdef FROM pg_indexes WHERE indexname = 'idx_meta_custom'",
            ))
            .await
            .expect("query")
            .expect("idx_meta_custom exists");
        let def: String = row.try_get("", "indexdef").expect("indexdef");
        assert!(
            def.contains("gin") && def.contains("jsonb_path_ops"),
            "{def}"
        );
    });
}
