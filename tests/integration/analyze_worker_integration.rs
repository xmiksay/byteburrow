//! The `analyze` round trip (#121) with the real `byteburrow-worker` client
//! on a scratch database and an in-process mock of llama.cpp's
//! chat-completions endpoint (no real LLM): a failing LLM still stores the
//! colours and completes the task without keywords; a forced re-run with a
//! working LLM fills the keywords in.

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
#[derive(Default)]
struct MockLlm {
    healthy: AtomicBool,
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
    task::Entity::find()
        .filter(task::Column::Hash.eq(hash.to_vec()))
        .filter(task::Column::Kind.eq(queue::KIND_ANALYZE))
        .one(db)
        .await
        .expect("query")
        .expect("analyze task")
}

async fn stored(db: &DatabaseConnection, hash: &[u8]) -> meta::Model {
    meta::Entity::find_by_id(hash.to_vec())
        .one(db)
        .await
        .expect("query meta")
        .expect("meta row")
}

fn worker_client(
    addr: std::net::SocketAddr,
    token: String,
    llm: &str,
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
            "5".into(),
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
