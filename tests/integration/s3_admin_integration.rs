//! Managing S3 storages (ADR 0021 decisions 8–10): the connection check
//! (422 with a fixed reason), the write-only secret (encrypted, bound to
//! its row, never returned), edits that keep it, and one writer per
//! bucket prefix.

use crate::common::s3::{FakeS3, SECRET_KEY};
use crate::common::*;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use byteburrow::entity::{storage, user};
use byteburrow::storage::s3::{S3Settings, secret_aad};
use sea_orm::{ActiveModelTrait, DatabaseConnection, EntityTrait, Set};

async fn admin(db: &DatabaseConnection) -> user::Model {
    let mut am: user::ActiveModel = make_user(db, "s3admin", "pw").await.into();
    am.admin = Set(true);
    am.update(db).await.expect("make admin")
}

async fn call(
    db: &DatabaseConnection,
    auth: &str,
    method: Method,
    uri: &str,
    body: serde_json::Value,
) -> (StatusCode, String) {
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, auth)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .expect("request");
    let (s, _, body) = send(full_app(db), req).await;
    (s, body)
}

fn create_body(owner: &user::Model, group: uuid::Uuid, s3: serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "name": format!("s3_api_{}", uniq()),
        "default_user": owner.id,
        "default_group": group,
        "backend": "s3",
        "s3": s3,
    })
}

#[test]
fn create_checks_the_connection_and_never_returns_the_secret() {
    runtime().block_on(async {
        let db = test_db().await;
        let s3 = FakeS3::start().await;
        let owner = admin(db).await;
        let group = make_group(db).await;
        let auth = bearer(db, &owner).await;

        let mut wrong = s3.request_json("a");
        wrong["secret_access_key"] = "not-the-secret".into();
        let mut missing = s3.request_json("a");
        missing["bucket"] = "no-such-bucket".into();
        let mut down = s3.request_json("a");
        down["endpoint"] = "http://127.0.0.1:9".into();
        for (body, reason) in [
            (wrong, "refused the access key"),
            (missing, "bucket does not exist"),
            (down, "unreachable"),
        ] {
            let (s, text) = call(
                db,
                &auth,
                Method::POST,
                "/api/storage",
                create_body(&owner, group.id, body),
            )
            .await;
            assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{text}");
            assert!(text.contains(reason), "{text}");
            assert!(
                !text.contains(SECRET_KEY) && !text.contains("not-the-secret"),
                "{text}"
            );
        }
        let (s, _) = call(
            db,
            &auth,
            Method::POST,
            "/api/storage",
            serde_json::json!({
                "name": "x", "default_user": owner.id, "default_group": group.id, "backend": "s3",
            }),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "settings required");

        let (s, text) = call(
            db,
            &auth,
            Method::POST,
            "/api/storage",
            create_body(&owner, group.id, s3.request_json("a")),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{text}");
        assert!(!text.contains(SECRET_KEY), "{text}");
        let created: serde_json::Value = serde_json::from_str(&text).expect("json");
        assert_eq!(created["backend"], "s3");
        assert_eq!(created["s3"]["bucket"], s3.bucket.as_str());
        assert!(created["s3"].get("secret_access_key").is_none());
        let id = json_uuid(&created["id"]).expect("id");

        // Stored encrypted, bound to this row: moved to another, it fails.
        let model = storage::Entity::find_by_id(id)
            .one(db)
            .await
            .expect("q")
            .expect("row");
        let stored = model.s3_secret_access_key.clone().expect("secret");
        assert!(stored.starts_with("v2:") && !stored.contains(SECRET_KEY));
        let keys = &byteburrow::config::Config::get().secret_key;
        assert!(S3Settings::from_model(&model, keys).is_ok());
        assert!(
            keys.decrypt(&stored, &secret_aad(uuid::Uuid::now_v7()))
                .is_err()
        );
        let other = s3.make_storage(db, &owner, "elsewhere").await;
        let mut am: storage::ActiveModel = other.into();
        am.s3_secret_access_key = Set(Some(stored));
        let moved = am.update(db).await.expect("copy ciphertext");
        assert!(
            S3Settings::from_model(&moved, keys).is_err(),
            "AD binds it to its row"
        );

        // An overlapping prefix on the same bucket is refused.
        let (s, _) = call(
            db,
            &auth,
            Method::POST,
            "/api/storage",
            create_body(&owner, group.id, s3.request_json("a/b")),
        )
        .await;
        assert_eq!(s, StatusCode::CONFLICT);

        // Also under another name of the same server: the endpoint is not
        // compared.
        let mut renamed = s3.request_json("a/c");
        renamed["endpoint"] = s3.endpoint.replace("127.0.0.1", "localhost").into();
        assert_ne!(renamed["endpoint"], s3.endpoint.as_str());
        let (s, text) = call(
            db,
            &auth,
            Method::POST,
            "/api/storage",
            create_body(&owner, group.id, renamed),
        )
        .await;
        assert_eq!(s, StatusCode::CONFLICT, "{text}");

        // Reading the storage back never returns the secret.
        let (s, text) = call(
            db,
            &auth,
            Method::GET,
            &format!("/api/storage/{id}"),
            serde_json::Value::Null,
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert!(!text.contains(SECRET_KEY));
    });
}

#[test]
fn an_edit_keeps_the_secret_unless_replaced_and_is_rechecked() {
    runtime().block_on(async {
        let db = test_db().await;
        let s3 = FakeS3::start().await;
        let owner = admin(db).await;
        let auth = bearer(db, &owner).await;
        let stor = s3.make_storage(db, &owner, "edit").await;
        let uri = format!("/api/storage/{}", stor.id);

        let mut keep = s3.request_json("edit2");
        keep.as_object_mut()
            .expect("obj")
            .remove("secret_access_key");
        let (s, text) = call(
            db,
            &auth,
            Method::PUT,
            &uri,
            serde_json::json!({ "s3": keep }),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{text}");
        let model = storage::Entity::find_by_id(stor.id)
            .one(db)
            .await
            .expect("q")
            .expect("row");
        assert_eq!(model.s3_prefix.as_deref(), Some("edit2"));
        let keys = &byteburrow::config::Config::get().secret_key;
        let settings = S3Settings::from_model(&model, keys).expect("decrypts");
        assert_eq!(
            secrecy::ExposeSecret::expose_secret(&settings.secret_access_key),
            SECRET_KEY
        );

        let mut bad = s3.request_json("edit2");
        bad["secret_access_key"] = "wrong".into();
        let (s, _) = call(
            db,
            &auth,
            Method::PUT,
            &uri,
            serde_json::json!({ "s3": bad }),
        )
        .await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
        let (s, _) = call(
            db,
            &auth,
            Method::PUT,
            &uri,
            serde_json::json!({ "path": "/srv" }),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "an S3 storage has no path");
        let after = storage::Entity::find_by_id(stor.id)
            .one(db)
            .await
            .expect("q")
            .expect("row");
        assert_eq!(
            after.s3_secret_access_key, model.s3_secret_access_key,
            "unchanged on failure"
        );

        // With files, the bucket and prefix are fixed: the rows name keys.
        byteburrow::storage::Storage::open(after, db)
            .put_bytes(db, "a.txt", b"kept")
            .await
            .expect("put");
        let (s, text) = call(
            db,
            &auth,
            Method::PUT,
            &uri,
            serde_json::json!({ "s3": s3.request_json("edit3") }),
        )
        .await;
        assert_eq!(s, StatusCode::CONFLICT, "{text}");
        let (s, text) = call(
            db,
            &auth,
            Method::PUT,
            &uri,
            serde_json::json!({ "s3": s3.request_json("edit2") }),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "same location still editable: {text}");
    });
}
