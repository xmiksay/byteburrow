//! "Who is this?" under content access (#109, #120): a cluster's size and
//! sample count only the faces the caller sees; naming it changes only the
//! faces they may write (a read-only share is 403, an unseen cluster 404);
//! removing a face from a cluster needs write on its file.

use crate::common;

use axum::http::StatusCode;
use byteburrow::entity::face;
use common::content::{ALL, Content, content};
use common::*;
use sea_orm::EntityTrait;
use serde_json::{Value, json};

/// `(size, sample face count)` of the fixture cluster as `auth` lists it,
/// or `None` when it is not listed.
async fn cluster_as(c: &Content, auth: &str) -> Option<(i64, usize)> {
    for page in 1.. {
        let uri = format!("/api/face/clusters?per_page=200&sample=12&page={page}");
        let (s, body) = c.get(auth, &uri).await;
        assert_eq!(s, StatusCode::OK, "{body}");
        let v: Value = serde_json::from_str(&body).expect("json");
        let items = v["items"].as_array().expect("items");
        if let Some(found) = items.iter().find(|x| x["id"] == c.cluster.to_string()) {
            let sample = found["faces"].as_array().expect("faces").len();
            return Some((found["size"].as_i64().expect("size"), sample));
        }
        if items.is_empty() || page >= v["total_pages"].as_u64().expect("pages") {
            return None;
        }
    }
    None
}

async fn state(c: &Content, key: &str) -> face::Model {
    face::Entity::find_by_id(c.clustered[key])
        .one(&c.db)
        .await
        .expect("query")
        .expect("face")
}

#[test]
fn clusters_count_only_what_the_caller_sees() {
    runtime().block_on(async {
        let c = content().await;
        let owner = bearer(&c.db, &c.owner).await;
        let all = i64::try_from(ALL.len()).expect("small");
        assert_eq!(cluster_as(&c, &owner).await, Some((all, ALL.len())));

        let r = make_user(&c.db, "fc_ro", "pw").await;
        c.share("photos", &[r.id], &[], false, None).await;
        let auth = bearer(&c.db, &r).await;
        // b and c under photos/.
        assert_eq!(cluster_as(&c, &auth).await, Some((2, 2)));

        let stranger = make_user(&c.db, "fc_none", "pw").await;
        assert_eq!(cluster_as(&c, &bearer(&c.db, &stranger).await).await, None);
        c.cleanup();
    });
}

#[test]
fn naming_a_cluster_needs_write_and_touches_only_writable_faces() {
    runtime().block_on(async {
        let c = content().await;
        let name = format!("/api/face/clusters/{}/name", c.cluster);
        let body = Some(json!({ "contact_id": c.contact.id }));

        let ro = make_user(&c.db, "fc_name_ro", "pw").await;
        c.share("photos", &[ro.id], &[], false, None).await;
        let h = bearer(&c.db, &ro).await;
        let (s, text) = c
            .call("POST", &name, &[("authorization", &h)], body.clone())
            .await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{text}");

        let stranger = make_user(&c.db, "fc_name_none", "pw").await;
        let h = bearer(&c.db, &stranger).await;
        let (s, _) = c
            .call("POST", &name, &[("authorization", &h)], body.clone())
            .await;
        assert_eq!(s, StatusCode::NOT_FOUND);

        let rw = make_user(&c.db, "fc_name_rw", "pw").await;
        c.share("photos", &[rw.id], &[], true, None).await;
        let h = bearer(&c.db, &rw).await;
        let (s, text) = c.call("POST", &name, &[("authorization", &h)], body).await;
        assert_eq!(s, StatusCode::OK, "{text}");
        let v: Value = serde_json::from_str(&text).expect("json");
        assert_eq!(v["named"], 2, "b and c only: {v}");
        for key in ["b", "c"] {
            let f = state(&c, key).await;
            assert!(f.confirmed && f.pinned, "{key}");
            assert_eq!((f.contact_id, f.cluster_id), (Some(c.contact.id), None));
        }
        let a = state(&c, "a").await;
        assert_eq!((a.contact_id, a.cluster_id), (None, Some(c.cluster)));
        c.cleanup();
    });
}

#[test]
fn removing_a_face_from_a_cluster_pins_it_as_nobody() {
    runtime().block_on(async {
        let c = content().await;
        let remove = |key: &str| {
            format!(
                "/api/face/clusters/{}/faces/{}",
                c.cluster, c.clustered[key]
            )
        };

        let ro = make_user(&c.db, "fc_rm_ro", "pw").await;
        c.share("docs", &[ro.id], &[], false, None).await;
        let h = bearer(&c.db, &ro).await;
        assert_eq!(
            c.call("DELETE", &remove("a"), &[("authorization", &h)], None)
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            c.call("DELETE", &remove("b"), &[("authorization", &h)], None)
                .await
                .0,
            StatusCode::NOT_FOUND
        );

        let owner = bearer(&c.db, &c.owner).await;
        let wrong = format!(
            "/api/face/clusters/{}/faces/{}",
            uuid::Uuid::now_v7(),
            c.clustered["a"]
        );
        assert_eq!(
            c.call("DELETE", &wrong, &[("authorization", &owner)], None)
                .await
                .0,
            StatusCode::NOT_FOUND
        );
        let (s, text) = c
            .call("DELETE", &remove("a"), &[("authorization", &owner)], None)
            .await;
        assert_eq!(s, StatusCode::OK, "{text}");
        let a = state(&c, "a").await;
        assert!(a.pinned && !a.confirmed);
        assert_eq!((a.contact_id, a.cluster_id), (None, None));
        c.cleanup();
    });
}
