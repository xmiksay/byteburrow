//! Share confinement beyond the basics of `share_recipient_symlink_integration.rs`
//! (ADR 0016): an expired share grants nothing; PROPFIND and the JSON listing
//! stay inside the share (no escaping symlink, temp file or ignored name;
//! `Depth: infinity` is refused, so a `loop -> .` cannot hang a walk); a *relative* symlink, a group-based share,
//! REST rename, DAV MOVE/COPY `Destination` and MKCOL through a symlink are
//! all confined — while storage owners and default-group members are not.

use crate::common;

use axum::body::Body;
use axum::http::{HeaderName, Method, Request, StatusCode, header};
use byteburrow::entity::{group_user, shared, storage};
use chrono::Utc;
use common::*;
use sea_orm::{ActiveModelTrait, IntoActiveModel, Set};
use std::os::unix::fs::symlink;

struct Fixture {
    db: sea_orm::DatabaseConnection,
    root: std::path::PathBuf,
    sid: i32,
    owner: String,
    /// User recipient of the writable share `album/` (Bearer, DAV Basic).
    recipient: String,
    recipient_dav: String,
    /// Member of a group the writable share `gshare/` is granted to.
    group_member: String,
    /// Member of the storage's default group: the whole storage.
    default_member: String,
    /// Read-only public link on `album/`.
    token: String,
}

/// `album/` holds `ok.txt`, `sub/inner.txt`, an upload temp file, an ignored
/// `.git/`, `rel -> ../private` (relative) and `loop -> .`; `gshare/` holds
/// `rel -> ../private` too; `private/secret.txt` is shared with nobody.
async fn fixture() -> Fixture {
    let db = test_db().await.clone();
    let owner = make_user(&db, "conf_owner", "pw").await;
    let recipient = make_user(&db, "conf_recip", "pw").await;
    let member = make_user(&db, "conf_member", "pw").await;
    let default_member = make_user(&db, "conf_default", "pw").await;
    let (stor, root) = make_storage(&db, &owner).await;
    let mut active = stor.clone().into_active_model();
    active.ignore_patterns = Set(".git".into());
    let stor: storage::Model = active.update(&db).await.expect("ignore patterns");
    for dir in ["album/sub", "album/.git", "gshare", "private"] {
        std::fs::create_dir_all(root.join(dir)).expect("mkdir");
    }
    for (file, body) in [
        ("album/ok.txt", "ok"),
        ("album/sub/inner.txt", "inner"),
        ("album/.byteburrow-upload-x", "partial"),
        ("private/secret.txt", "secret"),
    ] {
        std::fs::write(root.join(file), body).expect("write");
    }
    symlink("../private", root.join("album/rel")).expect("symlink");
    symlink(".", root.join("album/loop")).expect("symlink");
    symlink("../private", root.join("gshare/rel")).expect("symlink");
    share_dir(&db, &stor, "album", &recipient, true).await;

    let grp = make_group(&db).await;
    join(&db, &member, grp.id).await;
    join(&db, &default_member, stor.default_group).await;
    let gshare = dir_entry(&db, &stor, "gshare").await;
    shared::ActiveModel {
        path_id: Set(gshare.id),
        owner_id: Set(owner.id),
        token: Set(None),
        can_write: Set(true),
        user_ids: Set(vec![]),
        group_ids: Set(vec![grp.id]),
        expires_at: Set(None),
        created_at: Set(Utc::now().naive_utc()),
        ..Default::default()
    }
    .insert(&db)
    .await
    .expect("group share");

    Fixture {
        owner: bearer(&db, &owner).await,
        recipient: bearer(&db, &recipient).await,
        recipient_dav: basic(&recipient.username, "pw"),
        group_member: bearer(&db, &member).await,
        default_member: bearer(&db, &default_member).await,
        token: public_share(&db, &stor, "album", false).await,
        sid: stor.id,
        root,
        db,
    }
}

async fn join(
    db: &sea_orm::DatabaseConnection,
    user: &byteburrow::entity::user::Model,
    group: i32,
) {
    group_user::ActiveModel {
        user_id: Set(user.id),
        group_id: Set(group),
        admin: Set(false),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("group member");
}

impl Fixture {
    async fn call(
        &self,
        method: &str,
        uri: &str,
        headers: &[(HeaderName, &str)],
        body: &'static str,
    ) -> (StatusCode, String) {
        let mut req = Request::builder()
            .method(Method::from_bytes(method.as_bytes()).expect("method"))
            .uri(uri);
        for (k, v) in headers {
            req = req.header(k, *v);
        }
        let (s, _, body) = send(full_app(&self.db), req.body(Body::from(body)).expect("req")).await;
        (s, body)
    }

    async fn raw(&self, who: &str, path: &str) -> StatusCode {
        let uri = format!("/api/storage/{}/raw/{path}", self.sid);
        self.call("GET", &uri, &[(header::AUTHORIZATION, who)], "")
            .await
            .0
    }

    fn dav(&self, path: &str) -> String {
        format!("/dav/storage/{}/{path}", self.sid)
    }

    async fn propfind(&self, who: &str, path: &str, depth: &str) -> (StatusCode, String) {
        let h = [
            (header::AUTHORIZATION, who),
            (HeaderName::from_static("depth"), depth),
        ];
        self.call("PROPFIND", &self.dav(path), &h, "").await
    }
}

fn names(json: &str) -> Vec<String> {
    let v: serde_json::Value = serde_json::from_str(json).expect("json");
    let mut n: Vec<String> = v["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .map(|e| e["path"].as_str().expect("path").to_string())
        .collect();
    n.sort();
    n
}

#[test]
fn an_expired_share_grants_its_recipient_nothing() {
    runtime().block_on(async {
        let f = fixture().await;
        let db = &f.db;
        let recipient = make_user(db, "conf_expired", "pw").await;
        let stor = storage_model(db, f.sid).await;
        std::fs::create_dir_all(f.root.join("old")).expect("mkdir");
        std::fs::write(f.root.join("old/x.txt"), "x").expect("write");
        let id = share_dir(db, &stor, "old", &recipient, true).await;
        let mut share: shared::ActiveModel = shared_by_id(db, id).await.into();
        share.expires_at = Set(Some(Utc::now().naive_utc() - chrono::Duration::days(1)));
        share.update(db).await.expect("expire");

        let who = bearer(db, &recipient).await;
        assert_eq!(f.raw(&who, "old/x.txt").await, StatusCode::FORBIDDEN);
        let uri = format!("/api/storage/{}/raw/old/y.txt", f.sid);
        let put = f
            .call("PUT", &uri, &[(header::AUTHORIZATION, &who)], "y")
            .await;
        assert_eq!(put.0, StatusCode::FORBIDDEN);
        assert!(!f.root.join("old/y.txt").exists());
        let dav = basic(&recipient.username, "pw");
        let auth = [(header::AUTHORIZATION, dav.as_str())];
        assert_eq!(
            f.call("GET", &f.dav("old/x.txt"), &auth, "").await.0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(f.propfind(&dav, "old", "1").await.0, StatusCode::FORBIDDEN);
    });
}

#[test]
fn recipient_propfind_stays_inside_the_share() {
    runtime().block_on(async {
        let f = fixture().await;
        let (s, xml) = f.propfind(&f.recipient_dav, "album", "1").await;
        assert_eq!(s, StatusCode::MULTI_STATUS);
        assert!(xml.contains("album/ok.txt"), "{xml}");
        assert!(xml.contains("album/loop/"), "{xml}");
        for hidden in [
            "secret",
            "album/rel",
            ".git",
            ".byteburrow-upload",
            "loop/ok.txt",
            "album/sub/inner.txt",
        ] {
            assert!(!xml.contains(hidden), "{hidden}: {xml}");
        }
        // The escaping link itself is refused, not just hidden.
        let (s, _) = f.propfind(&f.recipient_dav, "album/rel", "1").await;
        assert_eq!(s, StatusCode::FORBIDDEN);
    });
}

#[test]
fn owner_propfind_lists_a_loop_and_refuses_infinity() {
    runtime().block_on(async {
        let f = fixture().await;
        // Depth 1 lists the links (inside the storage) and the ignored name.
        let (s, xml) = f.propfind(&f.owner, "album", "1").await;
        assert_eq!(s, StatusCode::MULTI_STATUS);
        for listed in ["album/rel/", "album/loop/", "album/.git/"] {
            assert!(xml.contains(listed), "{listed}: {xml}");
        }
        assert!(!xml.contains("album/loop/ok.txt"), "{xml}");
        // No subtree walk at all: a `loop -> .` cannot hang one.
        let (s, xml) = f.propfind(&f.owner, "", "infinity").await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        assert!(xml.contains("<D:propfind-finite-depth/>"), "{xml}");
    });
}

#[test]
fn json_listing_is_bounded_for_recipients_and_token_holders() {
    runtime().block_on(async {
        let f = fixture().await;
        let uri = format!("/api/storage/{}/entries?path=album", f.sid);
        let (s, body) = f
            .call("GET", &uri, &[(header::AUTHORIZATION, &f.recipient)], "")
            .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert_eq!(names(&body), ["album/loop", "album/ok.txt", "album/sub"]);

        let token = [(HeaderName::from_static("x-share-token"), f.token.as_str())];
        let (s, body) = f.call("GET", "/api/share/entries?path=", &token, "").await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert_eq!(names(&body), ["loop", "ok.txt", "sub"]);
        let (s, _) = f
            .call("GET", "/api/share/entries?path=rel", &token, "")
            .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        // A file is not a directory (no content sniffing needed to say so).
        let (s, _) = f
            .call("GET", "/api/share/entries?path=ok.txt", &token, "")
            .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);

        // The storage owner sees the link (it stays inside the storage).
        let (_, body) = f
            .call("GET", &uri, &[(header::AUTHORIZATION, &f.owner)], "")
            .await;
        assert!(names(&body).contains(&"album/rel".to_string()), "{body}");
        assert!(names(&body).contains(&"album/.git".to_string()), "{body}");
    });
}

#[test]
fn relative_links_and_group_shares_are_confined_owners_are_not() {
    runtime().block_on(async {
        let f = fixture().await;
        assert_eq!(
            f.raw(&f.recipient, "album/rel/secret.txt").await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            f.raw(&f.group_member, "gshare/rel/secret.txt").await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            f.raw(&f.group_member, "album/ok.txt").await,
            StatusCode::FORBIDDEN
        );
        // Storage-wide access follows the link.
        for who in [&f.owner, &f.default_member] {
            assert_eq!(f.raw(who, "album/rel/secret.txt").await, StatusCode::OK);
        }
    });
}

#[test]
fn moves_copies_and_new_dirs_cannot_land_behind_a_link() {
    runtime().block_on(async {
        let f = fixture().await;
        let rest = [
            (header::AUTHORIZATION, f.recipient.as_str()),
            (header::CONTENT_TYPE, "application/json"),
        ];
        let uri = format!("/api/storage/{}/entries?path=album/ok.txt", f.sid);
        let (s, _) = f
            .call("PATCH", &uri, &rest, r#"{"path":"album/rel/moved.txt"}"#)
            .await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let uri = format!("/api/storage/{}/entries", f.sid);
        let body = r#"{"path":"album/rel/newdir","entry_type":"Directory"}"#;
        assert_eq!(
            f.call("POST", &uri, &rest, body).await.0,
            StatusCode::FORBIDDEN
        );

        let dest = format!("http://localhost/dav/storage/{}/album/rel/moved.txt", f.sid);
        let dav = [
            (header::AUTHORIZATION, f.recipient_dav.as_str()),
            (HeaderName::from_static("destination"), dest.as_str()),
        ];
        for verb in ["MOVE", "COPY"] {
            let (s, _) = f.call(verb, &f.dav("album/ok.txt"), &dav, "").await;
            assert_eq!(s, StatusCode::FORBIDDEN, "{verb}");
        }
        let auth = [(header::AUTHORIZATION, f.recipient_dav.as_str())];
        let (s, _) = f.call("MKCOL", &f.dav("album/rel/davdir"), &auth, "").await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        for leaked in ["moved.txt", "newdir", "davdir"] {
            assert!(!f.root.join("private").join(leaked).exists(), "{leaked}");
        }
        assert!(f.root.join("album/ok.txt").exists());

        // A default-group member may (the whole storage is theirs).
        let uri = format!("/api/storage/{}/entries", f.sid);
        let member = [
            (header::AUTHORIZATION, f.default_member.as_str()),
            (header::CONTENT_TYPE, "application/json"),
        ];
        let (s, body) = f
            .call(
                "POST",
                &uri,
                &member,
                r#"{"path":"album/rel/ok","entry_type":"Directory"}"#,
            )
            .await;
        assert!(s.is_success(), "{s}: {body}");
        assert!(f.root.join("private/ok").is_dir());
    });
}

async fn storage_model(db: &sea_orm::DatabaseConnection, id: i32) -> storage::Model {
    use sea_orm::EntityTrait;
    storage::Entity::find_by_id(id)
        .one(db)
        .await
        .expect("q")
        .expect("storage")
}

async fn shared_by_id(db: &sea_orm::DatabaseConnection, id: i32) -> shared::Model {
    use sea_orm::EntityTrait;
    shared::Entity::find_by_id(id)
        .one(db)
        .await
        .expect("q")
        .expect("share")
}
