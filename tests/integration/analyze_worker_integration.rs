//! The `analyze` round trip (#121) with the real `byteburrow-worker` client
//! on a scratch database and an in-process mock of llama.cpp's
//! chat-completions endpoint (no real LLM): a failing LLM still stores the
//! colours and completes the task without keywords; a forced re-run with a
//! working LLM fills the keywords in; a slow LLM never holds up the
//! worker's other ops.

use crate::common;
use crate::worker_ws_integration::{eventually, new_worker, server};

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use axum::Json;
use axum::http::StatusCode;
use byteburrow::entity::{meta, task};
use byteburrow::job::queue;
use byteburrow::storage::Storage;
use byteburrow_worker::api::{AnalyzeResult, ColorShare, is_palette_color};
use common::image::bmp;
use common::*;
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// The mock LLM: fails with 500 until `healthy`, then answers keywords;
/// counts the requests that carried an image and `enable_thinking: false`.
/// While `held`, it answers nothing (a slow LLM).
#[derive(Default)]
struct MockLlm {
    healthy: AtomicBool,
    held: AtomicBool,
    good_requests: AtomicUsize,
}

async fn mock_llm(mock: Arc<MockLlm>) -> String {
    let app = axum::Router::new().route(
        "/v1/chat/completions",
        axum::routing::post(move |Json(body): Json<Value>| {
            let mock = mock.clone();
            async move {
                let image = body["messages"][0]["content"][1]["image_url"]["url"]
                    .as_str()
                    .is_some_and(|u| u.starts_with("data:image/jpeg;base64,"));
                if image && body["chat_template_kwargs"]["enable_thinking"] == false {
                    mock.good_requests.fetch_add(1, Ordering::SeqCst);
                }
                while mock.held.load(Ordering::SeqCst) {
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
                if !mock.healthy.load(Ordering::SeqCst) {
                    return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({})));
                }
                let content = "```json\n[\"Purple\", \"pattern\", \"pattern\"]\n```";
                let answer = json!({"choices": [{"message": {"content": content}}]});
                (StatusCode::OK, Json(answer))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move { axum::serve(listener, app).await });
    format!("http://{addr}/v1")
}

async fn analyze_task(db: &DatabaseConnection, hash: &[u8]) -> task::Model {
    task_of(db, hash, queue::KIND_ANALYZE).await
}

async fn task_of(db: &DatabaseConnection, hash: &[u8], kind: &str) -> task::Model {
    task::Entity::find()
        .filter(task::Column::Hash.eq(hash.to_vec()))
        .filter(task::Column::Kind.eq(kind))
        .one(db)
        .await
        .expect("query")
        .expect("task queued")
}

async fn stored(db: &DatabaseConnection, hash: &[u8]) -> meta::Model {
    meta::Entity::find_by_id(hash.to_vec())
        .one(db)
        .await
        .expect("query meta")
        .expect("meta row")
}

/// The real worker client with `capacity` 2 and a 5 s LLM timeout.
fn worker_client(
    addr: std::net::SocketAddr,
    token: String,
    llm: &str,
) -> tokio::task::JoinHandle<()> {
    worker_client_with(addr, token, llm, 2, 5)
}

fn worker_client_with(
    addr: std::net::SocketAddr,
    token: String,
    llm: &str,
    capacity: u32,
    timeout_secs: u64,
) -> tokio::task::JoinHandle<()> {
    let config = byteburrow_worker::config::WorkerConfig::from_vars([
        (
            "BYTEBURROW_WORKER__CORE_URL".to_string(),
            format!("http://{addr}"),
        ),
        ("BYTEBURROW_WORKER__TOKEN".to_string(), token),
        ("BYTEBURROW_WORKER__LLM_URL".to_string(), llm.to_string()),
        (
            "BYTEBURROW_WORKER__LLM_TIMEOUT_SECS".to_string(),
            timeout_secs.to_string(),
        ),
        (
            "BYTEBURROW_WORKER__CAPACITY".to_string(),
            capacity.to_string(),
        ),
    ])
    .expect("worker config");
    let llm = config
        .llm
        .as_ref()
        .map(|s| Arc::new(byteburrow_worker::llm::Llm::new(s)));
    tokio::spawn(byteburrow_worker::client::run(
        config,
        byteburrow_worker::ops::all(Default::default(), llm, None),
    ))
}

#[test]
fn colours_survive_a_failing_llm_and_a_re_run_fills_the_keywords() {
    runtime().block_on(async {
        let (_scratch, db, addr, _state) = server().await;
        let owner = make_user(&db, "anw", "pw").await;
        let (stor, root) = make_storage(&db, &owner).await;
        let bytes = bmp(16, 16, &Sha256::digest(uniq().as_bytes()));
        Storage::new(stor)
            .put_bytes(&db, "p.bmp", &bytes)
            .await
            .expect("put");
        let hash = Sha256::digest(&bytes).to_vec();
        let mock = Arc::new(MockLlm::default());
        let llm = mock_llm(mock.clone()).await;
        let (_, token) = new_worker(&db, "analyze-round-trip").await;

        let client = worker_client(addr, token.clone(), &llm);
        eventually("the worker to analyze the image", || async {
            analyze_task(&db, &hash).await.status == "done"
        })
        .await;
        client.abort();
        assert!(
            mock.good_requests.load(Ordering::SeqCst) >= 1,
            "the LLM was asked"
        );
        let row = stored(&db, &hash).await;
        assert!(row.keywords.is_empty(), "no keywords from a failing LLM");
        let colors: Vec<ColorShare> =
            serde_json::from_value(row.custom["colors"].clone()).expect("colours stored");
        assert!(!colors.is_empty() && colors.iter().all(|c| is_palette_color(&c.name)));
        let result = AnalyzeResult {
            colors: colors.clone(),
            keywords: None,
        };
        assert_eq!(result.validate(), Ok(()));

        // Forced re-run (as the per-file `force` trigger does) with a
        // working LLM: the keywords arrive, the colours stay the same.
        mock.healthy.store(true, Ordering::SeqCst);
        queue::enqueue(
            &db,
            &hash,
            queue::KIND_ANALYZE,
            json!({}),
            "",
            queue::OnExisting::Rearm,
        )
        .await
        .expect("rearm");
        queue::wake();
        let client = worker_client(addr, token, &llm);
        eventually("the keywords to arrive", || async {
            !stored(&db, &hash).await.keywords.is_empty()
        })
        .await;
        client.abort();
        let row = stored(&db, &hash).await;
        assert_eq!(row.keywords, ["purple", "pattern"]);
        assert_eq!(row.custom["colors"], serde_json::to_value(&colors).unwrap());
        assert_eq!(analyze_task(&db, &hash).await.status, "done");
        std::fs::remove_dir_all(root).ok();
        db.close().await.expect("close scratch db");
    });
}

async fn put_image(db: &DatabaseConnection, storage: &Storage, path: &str) -> Vec<u8> {
    let bytes = bmp(16, 16, &Sha256::digest(uniq().as_bytes()));
    storage.put_bytes(db, path, &bytes).await.expect("put");
    Sha256::digest(&bytes).to_vec()
}

/// Capacity 1 and an LLM that does not answer: the `analyze` task waiting
/// on it leaves the slot, so a new image's metadata and thumbnails still
/// run; its own lease holds and no second `analyze` is assigned meanwhile.
/// Once the LLM answers, both end `done` with keywords.
#[test]
fn a_slow_llm_never_holds_up_the_other_ops() {
    runtime().block_on(async {
        let (_scratch, db, addr, _state) = server().await;
        let owner = make_user(&db, "ansl", "pw").await;
        let (stor, root) = make_storage(&db, &owner).await;
        let storage = Storage::new(stor);
        let first = put_image(&db, &storage, "a.bmp").await;
        let mock = Arc::new(MockLlm::default());
        mock.healthy.store(true, Ordering::SeqCst);
        mock.held.store(true, Ordering::SeqCst);
        let llm = mock_llm(mock.clone()).await;
        let (_, token) = new_worker(&db, "analyze-slow-llm").await;
        let client = worker_client_with(addr, token, &llm, 1, 60);

        eventually("the analyze task to wait on the LLM", || async {
            mock.good_requests.load(Ordering::SeqCst) == 1
        })
        .await;
        let second = put_image(&db, &storage, "b.bmp").await;
        queue::wake();
        for kind in [queue::KIND_METADATA, queue::KIND_THUMBNAILS] {
            for hash in [&first, &second] {
                eventually(&format!("{kind} to run while the LLM is slow"), || async {
                    task_of(&db, hash, kind).await.status == "done"
                })
                .await;
            }
        }
        assert_eq!(analyze_task(&db, &first).await.status, "leased");
        assert_eq!(
            analyze_task(&db, &second).await.status,
            "pending",
            "one analyze task at a time on a worker with one LLM slot"
        );
        assert_eq!(mock.good_requests.load(Ordering::SeqCst), 1);

        mock.held.store(false, Ordering::SeqCst);
        for hash in [&first, &second] {
            eventually("the analyze tasks to finish", || async {
                analyze_task(&db, hash).await.status == "done"
            })
            .await;
            assert_eq!(stored(&db, hash).await.keywords, ["purple", "pattern"]);
        }
        client.abort();
        std::fs::remove_dir_all(root).ok();
        db.close().await.expect("close scratch db");
    });
}

/// An image stored before `analyze` existed (no task) gets one from the
/// backfill, queued once at start; a done backfill is not queued again.
#[test]
fn the_backfill_queues_analyze_for_images_without_one() {
    runtime().block_on(async {
        let (_scratch, db, _addr, _state) = server().await;
        let owner = make_user(&db, "anbf", "pw").await;
        let (stor, root) = make_storage(&db, &owner).await;
        let storage = Storage::new(stor);
        let old = put_image(&db, &storage, "old.bmp").await;
        let current = put_image(&db, &storage, "current.bmp").await;
        task::Entity::delete_by_id(analyze_task(&db, &old).await.id)
            .exec(&db)
            .await
            .expect("forget the old image's analyze");
        let kept = analyze_task(&db, &current).await;

        queue::enqueue_backfill(&db, queue::KIND_ANALYZE_BACKFILL)
            .await
            .expect("enqueue");
        let backfill = task::Entity::find()
            .filter(task::Column::Kind.eq(queue::KIND_ANALYZE_BACKFILL))
            .one(&db)
            .await
            .expect("query")
            .expect("backfill queued");
        byteburrow::job::run_tasks_until_settled(&db, &[backfill.id])
            .await
            .expect("run");
        assert_eq!(analyze_task(&db, &old).await.status, "pending");
        assert_eq!(analyze_task(&db, &current).await, kept, "left alone");

        queue::enqueue_backfill(&db, queue::KIND_ANALYZE_BACKFILL)
            .await
            .expect("again");
        let again = task::Entity::find_by_id(backfill.id)
            .one(&db)
            .await
            .expect("query")
            .expect("backfill row");
        assert_eq!(again.status, "done", "queued once");
        std::fs::remove_dir_all(root).ok();
        db.close().await.expect("close scratch db");
    });
}
