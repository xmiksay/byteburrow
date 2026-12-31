//! A 500 never leaks DB/IO error text: the body is the generic
//! `INTERNAL_BODY`, and the response carries the `x-request-id` that the
//! logged error is tagged with (`web::request_id`).

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::routing::get;
use byteburrow::web::{ApiError, INTERNAL_BODY, internal, request_id};
use tower::ServiceExt;

fn app() -> Router {
    request_id::apply(
        Router::new()
            .route(
                "/internal",
                get(|| async {
                    Err::<(), _>(internal("open /srv/secret/db.key: permission denied"))
                }),
            )
            .route(
                "/db",
                get(|| async {
                    Err::<(), _>(ApiError::Db(sea_orm::DbErr::Custom(
                        "relation \"user\" password=hunter2".into(),
                    )))
                }),
            ),
    )
}

async fn get_path(path: &str, request_id: Option<&str>) -> (StatusCode, Option<String>, String) {
    let mut req = Request::builder().uri(path);
    if let Some(id) = request_id {
        req = req.header("x-request-id", id);
    }
    let res = app()
        .oneshot(req.body(Body::empty()).expect("request"))
        .await
        .expect("infallible");
    let status = res.status();
    let id = res
        .headers()
        .get("x-request-id")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let body = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .expect("body");
    (status, id, String::from_utf8_lossy(&body).into_owned())
}

#[tokio::test]
async fn internal_error_body_is_generic_and_carries_request_id() {
    for path in ["/internal", "/db"] {
        let (status, id, body) = get_path(path, None).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{path}");
        let json: serde_json::Value = serde_json::from_str(&body).expect("json body");
        assert_eq!(json["error"], INTERNAL_BODY, "{path}");
        for leak in ["secret", "permission", "hunter2", "relation"] {
            assert!(!body.contains(leak), "{path} leaked {leak:?}: {body}");
        }
        let id = id.expect("x-request-id header");
        assert!(
            uuid::Uuid::parse_str(&id).is_ok(),
            "generated id is a UUID: {id}"
        );
    }
}

#[tokio::test]
async fn existing_request_id_is_propagated() {
    let (_, id, _) = get_path("/internal", Some("proxy-assigned-42")).await;
    assert_eq!(id.as_deref(), Some("proxy-assigned-42"));
}

#[tokio::test]
async fn malformed_request_id_is_replaced_not_rejected() {
    let long = "x".repeat(65);
    for bad in ["has space", "inject\tlog", "a/b", long.as_str()] {
        let (status, id, _) = get_path("/internal", Some(bad)).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{bad:?}");
        let id = id.expect("x-request-id header");
        assert!(
            uuid::Uuid::parse_str(&id).is_ok(),
            "{bad:?} replaced by a generated UUID, got {id}"
        );
    }
    let max = "a".repeat(64);
    let (_, id, _) = get_path("/internal", Some(&max)).await;
    assert_eq!(id.as_deref(), Some(max.as_str()));
}
