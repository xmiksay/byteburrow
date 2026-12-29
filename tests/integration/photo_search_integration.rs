//! #121: `GET /api/photo/search` filters the whole library — every date and
//! the undated photos — by keyword and colour, newest first, undated last,
//! paginated and scoped like the date listings. The keyword filter is
//! English full-text search over the GIN-indexed `meta_keywords_tsv`
//! (stemmed, every word must match, stopwords/symbols only = no filter).

use crate::common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use byteburrow::entity::{meta, photo};
use byteburrow::storage::Storage;
use chrono::{TimeZone, Utc};
use common::image::bmp;
use common::*;
use sea_orm::{
    ActiveModelTrait, ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait, Set, Statement,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

async fn get(db: &DatabaseConnection, auth: &str, uri: &str) -> (StatusCode, Value) {
    let req = Request::builder()
        .uri(uri)
        .header(header::AUTHORIZATION, auth)
        .body(Body::empty())
        .expect("request");
    let (s, _, body) = send(full_app(db), req).await;
    (s, serde_json::from_str(&body).unwrap_or(Value::Null))
}

/// The hex hashes of a search page's items, in their order.
fn order(page: &Value) -> Vec<String> {
    page["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|p| p["hash"].as_str().expect("hash").to_string())
        .collect()
}

/// A photo `name` in `storage` taken in `year` (undated: `None`) with
/// `keywords` and dominant colour `color`; returns its hex hash.
async fn add(
    db: &DatabaseConnection,
    storage: &Storage,
    name: &str,
    year: Option<i32>,
    keywords: &[&str],
    color: &str,
) -> String {
    let bytes = bmp(8, 8, &Sha256::digest(uniq().as_bytes()));
    storage.put_bytes(db, name, &bytes).await.expect("put");
    let hash = Sha256::digest(&bytes).to_vec();
    photo::ActiveModel {
        hash: Set(hash.clone()),
        latitude: Set(None),
        longitude: Set(None),
        date: Set(year.map(|y| Utc.with_ymd_and_hms(y, 6, 1, 12, 0, 0).unwrap())),
        place: Set(None),
    }
    .insert(db)
    .await
    .expect("photo");
    meta::ActiveModel {
        hash: Set(hash.clone()),
        tags: Set(vec![]),
        keywords: Set(keywords.iter().map(|k| k.to_string()).collect()),
        custom: Set(json!({"colors": [{"name": color, "share": 0.5}]})),
    }
    .insert(db)
    .await
    .expect("meta");
    hex::encode(hash)
}

#[test]
fn search_spans_every_date_stems_and_paginates() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "ps_owner", "pw").await;
        let stranger = make_user(db, "ps_stranger", "pw").await;
        let (stor, root) = make_storage(db, &owner).await;
        let storage = Storage::new(stor);
        let old = add(
            db,
            &storage,
            "a.bmp",
            Some(2020),
            &["sunset", "sandy beach"],
            "orange",
        )
        .await;
        let new = add(db, &storage, "b.bmp", Some(2024), &["beach", "dog"], "blue").await;
        let undated = add(db, &storage, "c.bmp", None, &["forest", "beach"], "green").await;
        let woods = add(db, &storage, "d.bmp", Some(2024), &["forest"], "green").await;
        let auth = bearer(db, &owner).await;
        let search = |q: &str| format!("/api/photo/search{q}");

        // Stemmed, across years and undated, newest first, undated last.
        let (s, page) = get(db, &auth, &search("?keyword=beaches")).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(order(&page), [new.as_str(), old.as_str(), undated.as_str()]);
        assert_eq!(page["total"], 3);
        let first = &page["items"][0];
        assert_eq!(first["keywords"], json!(["beach", "dog"]));
        assert_eq!(first["path"], "b.bmp");

        // Every word must match, across the photo's keywords.
        let (_, page) = get(db, &auth, &search("?keyword=Beach%20Dogs")).await;
        assert_eq!(order(&page), [new.as_str()]);
        let (_, page) = get(db, &auth, &search("?keyword=sunset%20beach")).await;
        assert_eq!(order(&page), [old.as_str()]);

        // Stopwords or symbols only: no keyword filter.
        for q in ["?keyword=the%20and", "?keyword=%21%3F", "?keyword=", ""] {
            let (s, page) = get(db, &auth, &search(q)).await;
            assert_eq!(s, StatusCode::OK, "{q}");
            assert_eq!(page["total"], 4, "{q}");
        }

        // Colour across dates, alone and with a keyword.
        let (_, page) = get(db, &auth, &search("?color=green")).await;
        assert_eq!(order(&page), [woods.as_str(), undated.as_str()]);
        let (_, page) = get(db, &auth, &search("?color=green&keyword=beach")).await;
        assert_eq!(order(&page), [undated.as_str()]);
        let (s, _) = get(db, &auth, &search("?color=chartreuse")).await;
        assert_eq!(s, StatusCode::BAD_REQUEST);

        // Paginated like the other listings.
        let (_, page) = get(db, &auth, &search("?keyword=beach&per_page=2")).await;
        assert_eq!(order(&page), [new.as_str(), old.as_str()]);
        assert_eq!(
            (page["total"].clone(), page["total_pages"].clone()),
            (json!(3), json!(2))
        );
        let (_, page) = get(db, &auth, &search("?keyword=beach&per_page=2&page=2")).await;
        assert_eq!(order(&page), [undated.as_str()]);

        // The date listings use the same full-text filter.
        let (_, list) = get(db, &auth, "/api/photo/list/2024?keyword=beaches").await;
        let listed: Vec<&str> = list
            .as_array()
            .expect("array")
            .iter()
            .map(|p| p["hash"].as_str().expect("hash"))
            .collect();
        assert_eq!(listed, [new.as_str()]);

        // The index is an expression over `keywords`: never stale.
        let mut am: meta::ActiveModel = meta::Entity::find_by_id(hex::decode(&woods).unwrap())
            .one(db)
            .await
            .expect("query")
            .expect("meta")
            .into();
        am.keywords = Set(vec!["pebble beach".into()]);
        am.update(db).await.expect("update keywords");
        let (_, page) = get(db, &auth, &search("?keyword=pebbles")).await;
        assert_eq!(order(&page), [woods.as_str()]);

        // Scoped: a stranger finds nothing.
        let other = bearer(db, &stranger).await;
        let (_, page) = get(db, &other, &search("?keyword=beach")).await;
        assert_eq!(page["total"], 0);
        assert!(order(&page).is_empty());
        std::fs::remove_dir_all(root).ok();
    });
}

/// The keyword filter's full-text match can use `idx_meta_keywords_tsv`
/// (sequential scans ruled out on a one-connection scratch session, so the
/// tiny table does not make the planner prefer one).
#[test]
fn the_keyword_filter_has_its_index() {
    runtime().block_on(async {
        let (_guard, db) = common::face::scratch_with(1).await;
        db.execute_unprepared("SET enable_seqscan = off")
            .await
            .expect("no seqscan");
        let rows = db
            .query_all_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "EXPLAIN SELECT m.hash FROM meta m \
                 WHERE meta_keywords_tsv(m.keywords) @@ websearch_to_tsquery('english', $1)",
                ["beaches".into()],
            ))
            .await
            .expect("explain");
        let plan: Vec<String> = rows
            .iter()
            .map(|r| r.try_get::<String>("", "QUERY PLAN").expect("plan"))
            .collect();
        assert!(
            plan.iter().any(|l| l.contains("idx_meta_keywords_tsv")),
            "{plan:#?}"
        );
    });
}
