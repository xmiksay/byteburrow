//! Changing what hangs on shared content (#109): a logged-in recipient of a
//! writable share may label faces and set tags inside it; a read-only share
//! is read-only (403), and nothing outside the share can be changed — a face
//! the caller does not see is 404, exactly like a missing one. A share
//! token reaches files only — no photo, face, contact or meta API — and
//! neither `/api/share/…` nor `/s/{token}/` carries a face or contact name.
//! A photo's `can_write` says whether the caller may change its tags, at the
//! path it is shown at (#112).

use crate::common;

use axum::http::StatusCode;
use common::content::{Content, add_to_group, content};
use common::*;
use serde_json::json;

/// Status of the three face mutations and the tag change on `key` (at
/// `path`) for `auth`.
async fn mutations(c: &Content, auth: &str, key: &str, path: &str) -> [StatusCode; 4] {
    let h = [("authorization", auth)];
    let face = c.faces[key];
    let body = Some(json!({ "contact_id": c.contact.id }));
    let assign = format!("/api/face/refs/{face}/assignment");
    let confirm = format!("/api/face/refs/{face}/confirm");
    let tags = format!("/api/storage/{}/entries/tags?path={path}", c.stor.id);
    [
        c.call("PUT", &assign, &h, body.clone()).await.0,
        c.call("POST", &confirm, &h, body).await.0,
        c.call("DELETE", &confirm, &h, None).await.0,
        c.call("PUT", &tags, &h, Some(json!({ "tags": [] })))
            .await
            .0,
    ]
}

const OK: [StatusCode; 4] = [StatusCode::OK; 4];
const DENIED: [StatusCode; 4] = [StatusCode::FORBIDDEN; 4];
/// Faces not seen at all: 404 like a missing face; the tag route is by path.
const HIDDEN: [StatusCode; 4] = [
    StatusCode::NOT_FOUND,
    StatusCode::NOT_FOUND,
    StatusCode::NOT_FOUND,
    StatusCode::FORBIDDEN,
];

#[test]
fn a_read_only_share_cannot_change_faces_or_tags() {
    runtime().block_on(async {
        let c = content().await;
        let r = make_user(&c.db, "cs_ro", "pw").await;
        c.share("docs", &[r.id], &[], false, None).await;
        let auth = bearer(&c.db, &r).await;
        assert_eq!(mutations(&c, &auth, "a", "docs/a.jpg").await, DENIED);
        c.cleanup();
    });
}

#[test]
fn a_writable_share_changes_faces_and_tags_inside_it_only() {
    runtime().block_on(async {
        let c = content().await;
        let r = make_user(&c.db, "cs_rw", "pw").await;
        let grp = make_group(&c.db).await;
        add_to_group(&c.db, &r, grp.id).await;
        c.share("docs", &[], &[grp.id], true, None).await;
        // A read-only share elsewhere grants reading, never writing.
        c.share("photos", &[r.id], &[], false, None).await;
        let auth = bearer(&c.db, &r).await;
        assert_eq!(mutations(&c, &auth, "a", "docs/a.jpg").await, OK);
        let outside = mutations(&c, &auth, "b", "photos/b.jpg").await;
        assert_eq!(outside, DENIED);
        // Only reached through a symlink leaving the share: not seen.
        let face = c.faces["secret"];
        let uri = format!("/api/face/refs/{face}/confirm");
        let h = [("authorization", auth.as_str())];
        assert_eq!(
            c.call("DELETE", &uri, &h, None).await.0,
            StatusCode::NOT_FOUND
        );
        c.cleanup();
    });
}

#[test]
fn the_owner_and_storage_members_change_faces_anywhere_in_the_storage() {
    runtime().block_on(async {
        let c = content().await;
        let member = make_user(&c.db, "cs_rw_member", "pw").await;
        add_to_group(&c.db, &member, c.stor.default_group).await;
        let stranger = make_user(&c.db, "cs_stranger", "pw").await;
        for user in [c.owner.clone(), member] {
            let auth = bearer(&c.db, &user).await;
            assert_eq!(
                mutations(&c, &auth, "secret", "private/secret.jpg").await,
                OK
            );
        }
        let auth = bearer(&c.db, &stranger).await;
        assert_eq!(mutations(&c, &auth, "b", "photos/b.jpg").await, HIDDEN);
        c.cleanup();
    });
}

#[test]
fn a_face_outside_reach_answers_like_a_missing_one() {
    runtime().block_on(async {
        let c = content().await;
        let r = make_user(&c.db, "cs_probe", "pw").await;
        c.share("docs", &[r.id], &[], true, None).await;
        let auth = bearer(&c.db, &r).await;
        let h = [("authorization", auth.as_str())];
        let missing = uuid::Uuid::now_v7();
        for face in [missing, c.faces["b"], c.faces["secret"]] {
            for (method, uri) in [
                ("PUT", format!("/api/face/refs/{face}/assignment")),
                ("POST", format!("/api/face/refs/{face}/confirm")),
                ("DELETE", format!("/api/face/refs/{face}/confirm")),
            ] {
                let body = Some(json!({ "contact_id": c.contact.id }));
                let (s, text) = c.call(method, &uri, &h, body).await;
                assert_eq!(s, StatusCode::NOT_FOUND, "{method} {uri}: {text}");
            }
        }
        c.cleanup();
    });
}

#[test]
fn a_share_token_reaches_no_face_contact_photo_or_meta() {
    runtime().block_on(async {
        let c = content().await;
        let token = public_share(&c.db, &c.stor, "docs", true).await;
        let h = [("x-share-token", token.as_str())];
        let a = hex::encode(&c.hashes["a"]);
        let face = c.faces["a"];
        for (method, uri) in [
            ("GET", "/api/photo".to_string()),
            ("GET", "/api/face/refs".to_string()),
            ("GET", "/api/face/contacts".to_string()),
            ("GET", format!("/api/storage/meta/{a}")),
            ("POST", format!("/api/face/refs/{face}/confirm")),
        ] {
            let (s, body) = c.call(method, &uri, &h, None).await;
            assert_eq!(s, StatusCode::UNAUTHORIZED, "{method} {uri}: {body}");
        }
        let (s, body) = c
            .call(
                "PUT",
                "/api/share/entries/tags?path=a.jpg",
                &h,
                Some(json!({ "tags": [] })),
            )
            .await;
        assert!(s.is_client_error(), "{s}: {body}");

        for uri in [
            "/api/share/entries?path=".to_string(),
            "/api/share".to_string(),
            format!("/s/{token}/"),
        ] {
            let (s, body) = c.call("GET", &uri, &h, None).await;
            assert_eq!(s, StatusCode::OK, "{uri}: {body}");
            assert!(
                body.contains("a.jpg") || uri == "/api/share",
                "{uri}: {body}"
            );
            for leak in [c.contact.name.as_str(), "face", "contact", &a] {
                assert!(!body.contains(leak), "{uri} leaks {leak:?}: {body}");
            }
        }
        c.cleanup();
    });
}

#[test]
fn photos_carry_can_write_from_the_callers_write_access() {
    runtime().block_on(async {
        let c = content().await;
        let r = make_user(&c.db, "cs_can_write", "pw").await;
        c.share("docs", &[r.id], &[], false, None).await;
        c.share("photos", &[r.id], &[], true, None).await;
        // [dup] is read-only at docs/dup.jpg but writable here: shown here.
        c.share("private/dup.jpg", &[r.id], &[], true, None).await;
        let auth = bearer(&c.db, &r).await;
        let rows = c.photo_rows(&auth).await;
        assert_eq!(rows["a"], ("docs/a.jpg".to_string(), false));
        assert_eq!(rows["b"], ("photos/b.jpg".to_string(), true));
        assert_eq!(rows["c"], ("photos/sub/c.jpg".to_string(), true));
        assert_eq!(rows["dup"], ("private/dup.jpg".to_string(), true));
        assert_eq!(rows.len(), 4, "{rows:?}");
        // The flag is what the tag route answers at that path.
        let h = [("authorization", auth.as_str())];
        for (key, (path, can_write)) in &rows {
            let uri = format!("/api/storage/{}/entries/tags?path={path}", c.stor.id);
            let (s, text) = c.call("PUT", &uri, &h, Some(json!({ "tags": [] }))).await;
            let want = if *can_write {
                StatusCode::OK
            } else {
                StatusCode::FORBIDDEN
            };
            assert_eq!(s, want, "{key} at {path}: {text}");
        }

        let owner = bearer(&c.db, &c.owner).await;
        let rows = c.photo_rows(&owner).await;
        assert!(rows.values().all(|(_, w)| *w), "{rows:?}");
        c.cleanup();
    });
}
