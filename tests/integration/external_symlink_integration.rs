//! `follow_external_symlinks` (#103, ADR 0023). Off (the default) a symlink
//! leading outside the storage root is refused on every door: raw, the
//! browsable index, DAV, share links, hashing and scan. On, content behind
//! it is an ordinary part of the storage, read and write, over REST and DAV.
//! The flag is admin-set on create and update, takes effect on the next
//! request, and is refused (422) for S3. Scan, link removal and share
//! bounds are in `external_symlink_scan_integration.rs`.

use crate::common::*;
use axum::body::Body;
use axum::http::{HeaderName, Request, StatusCode, header};
use byteburrow::entity::{entry, storage, user};
use sea_orm::{ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, Set};
use std::os::unix::fs::symlink;
use std::path::PathBuf;
use uuid::Uuid;

pub(crate) struct Fx {
    pub db: DatabaseConnection,
    pub stor: storage::Model,
    pub root: PathBuf,
    pub outside: PathBuf,
    pub owner: user::Model,
    pub bearer: String,
    pub cookie: String,
}

/// A storage with `ext -> <outside>` (holding `f.txt` = "outside"), `file ->
/// <outside>/f.txt` and `album/ext -> <outside>`; `follow` sets the flag.
pub(crate) async fn fixture(tag: &str, follow: bool) -> Fx {
    let db = test_db().await.clone();
    let owner = make_user(&db, tag, "pw").await;
    let (stor, root) = make_storage(&db, &owner).await;
    let outside = scratch_dir("byteburrow_ext_target");
    std::fs::write(outside.join("f.txt"), "outside").expect("write");
    std::fs::create_dir_all(root.join("album")).expect("mkdir");
    symlink(&outside, root.join("ext")).expect("symlink");
    symlink(outside.join("f.txt"), root.join("file")).expect("symlink");
    symlink(&outside, root.join("album/ext")).expect("symlink");
    let mut row: storage::ActiveModel = stor.into();
    row.follow_external_symlinks = Set(follow);
    let stor = row.update(&db).await.expect("set flag");
    Fx {
        bearer: bearer(&db, &owner).await,
        cookie: session_cookie(&db, &owner).await,
        owner,
        stor,
        root,
        outside,
        db,
    }
}

impl Fx {
    pub async fn call(
        &self,
        method: &str,
        uri: &str,
        headers: &[(HeaderName, String)],
        body: impl Into<Body>,
    ) -> (StatusCode, String) {
        let mut req = Request::builder().method(method).uri(uri);
        for (name, value) in headers {
            req = req.header(name, value);
        }
        let req = req.body(body.into()).expect("request");
        let (s, _, body) = send(full_app(&self.db), req).await;
        (s, body)
    }

    /// `method` on `uri` as the owner (Bearer).
    pub async fn owner(&self, method: &str, uri: &str, body: &'static str) -> (StatusCode, String) {
        let auth = [(header::AUTHORIZATION, self.bearer.clone())];
        self.call(method, uri, &auth, body).await
    }

    pub fn raw(&self, path: &str) -> String {
        format!("/api/storage/{}/raw/{path}", self.stor.id)
    }

    pub fn entries(&self, path: &str) -> String {
        format!("/api/storage/{}/entries?path={path}", self.stor.id)
    }

    pub fn dav(&self, path: &str) -> String {
        format!("/dav/storage/{}/{path}", self.stor.id)
    }

    async fn index(&self, path: &str) -> (StatusCode, String) {
        let uri = format!("/api/storage/{}/index/{path}", self.stor.id);
        let cookie = [(header::COOKIE, self.cookie.clone())];
        self.call("GET", &uri, &cookie, "").await
    }

    async fn json(&self, method: &str, uri: &str, body: serde_json::Value) -> (StatusCode, String) {
        let headers = [
            (header::AUTHORIZATION, self.bearer.clone()),
            (header::CONTENT_TYPE, "application/json".to_string()),
        ];
        self.call(method, uri, &headers, body.to_string()).await
    }

    async fn propfind(&self, path: &str) -> (StatusCode, String) {
        let headers = [
            (header::AUTHORIZATION, self.bearer.clone()),
            (HeaderName::from_static("depth"), "1".to_string()),
        ];
        self.call("PROPFIND", &self.dav(path), &headers, "").await
    }

    pub async fn rows_under(&self, prefix: &str) -> Vec<String> {
        entry::Entity::find()
            .filter(entry::Column::StorageId.eq(self.stor.id))
            .filter(entry::Column::Path.starts_with(prefix))
            .all(&self.db)
            .await
            .expect("rows")
            .into_iter()
            .map(|e| e.path)
            .collect()
    }

    pub fn cleanup(&self) {
        std::fs::remove_dir_all(&self.root).ok();
        std::fs::remove_dir_all(&self.outside).ok();
    }
}

pub(crate) async fn admin(db: &DatabaseConnection) -> String {
    let u = make_user(db, "extadm", "pw").await;
    let mut row: user::ActiveModel = u.into();
    row.admin = Set(true);
    let u = row.update(db).await.expect("admin");
    bearer(db, &u).await
}

pub(crate) async fn set_follow(f: &Fx, admin: &str, follow: bool) -> (StatusCode, String) {
    let uri = format!("/api/storage/{}", f.stor.id);
    let headers = [
        (header::AUTHORIZATION, admin.to_string()),
        (header::CONTENT_TYPE, "application/json".to_string()),
    ];
    let body = serde_json::json!({ "follow_external_symlinks": follow }).to_string();
    f.call("PUT", &uri, &headers, body).await
}

fn refused(what: &str, (s, body): (StatusCode, String)) {
    assert!(!s.is_success(), "{what}: {s} {body}");
    assert!(!body.contains("outside"), "{what}: {body}");
}

#[test]
fn off_refuses_an_outside_symlink_on_every_door() {
    runtime().block_on(async {
        let f = fixture("extoff", false).await;
        for path in ["ext/f.txt", "file", "album/ext/f.txt"] {
            refused(path, f.owner("GET", &f.raw(path), "").await);
            refused(path, f.owner("GET", &f.dav(path), "").await);
            refused(path, f.index(path).await);
        }
        refused("raw put", f.owner("PUT", &f.raw("ext/new.txt"), "x").await);
        refused("dav put", f.owner("PUT", &f.dav("ext/dav.txt"), "x").await);
        refused("dav mkcol", f.owner("MKCOL", &f.dav("ext/col"), "").await);
        let mkdir = serde_json::json!({"path": "ext/made", "entry_type": "Directory"});
        let uri = format!("/api/storage/{}/entries", f.stor.id);
        refused("mkdir", f.json("POST", &uri, mkdir).await);
        // Nothing is created behind the link, missing ancestors included.
        refused(
            "deep put",
            f.owner("PUT", &f.raw("ext/a/b/deep.txt"), "x").await,
        );
        refused("dav deep", f.owner("PUT", &f.dav("ext/c/d.txt"), "x").await);
        std::fs::write(f.root.join("mine.txt"), "m").expect("write");
        let to = serde_json::json!({"path": "ext/e/moved.txt"});
        refused("rename", f.json("PATCH", &f.entries("mine.txt"), to).await);
        assert!(f.root.join("mine.txt").exists());
        for made in ["new.txt", "dav.txt", "col", "made", "a", "c", "e"] {
            assert!(!f.outside.join(made).exists(), "{made}");
        }
        // Listings drop the links.
        let (s, html) = f.index("").await;
        assert_eq!(s, StatusCode::OK);
        assert!(
            !html.contains("href=\"ext/\"") && !html.contains("href=\"file\""),
            "{html}"
        );
        let (s, xml) = f.propfind("").await;
        assert_eq!(s.as_u16(), 207);
        assert!(!xml.contains("/ext/") && !xml.contains("/file<"), "{xml}");
        // A share link of `album/` does not follow `album/ext`.
        let token = public_share(&f.db, &f.stor, "album", false).await;
        refused(
            "link",
            f.call("GET", &format!("/s/{token}/ext/f.txt"), &[], "")
                .await,
        );
        // Hashing refuses it; a scan indexes nothing behind it.
        let admin = [(header::AUTHORIZATION, admin(&f.db).await)];
        let uri = format!("/api/storage/{}/hash?path=file&mode=force", f.stor.id);
        refused("hash", f.call("POST", &uri, &admin, "").await);
        let (s, _) = f
            .owner("POST", &format!("/api/storage/{}/scan", f.stor.id), "")
            .await;
        assert_eq!(s, StatusCode::OK);
        for prefix in ["ext", "file", "album/ext"] {
            assert!(f.rows_under(prefix).await.is_empty(), "{prefix}");
        }
        f.cleanup();
    });
}

#[test]
fn on_serves_and_writes_through_an_outside_symlink_over_rest_and_dav() {
    runtime().block_on(async {
        let f = fixture("exton", true).await;
        for path in ["ext/f.txt", "file"] {
            assert_eq!(
                f.owner("GET", &f.raw(path), "").await,
                (StatusCode::OK, "outside".into())
            );
            assert_eq!(
                f.owner("GET", &f.dav(path), "").await,
                (StatusCode::OK, "outside".into())
            );
        }
        let (s, html) = f.index("ext/").await;
        assert_eq!(s, StatusCode::OK);
        assert!(html.contains("href=\"f.txt\""), "{html}");

        // REST: upload, mkdir, rename, delete inside the target.
        let (s, body) = f.owner("PUT", &f.raw("ext/new.txt"), "rest").await;
        assert!(s.is_success(), "{s} {body}");
        assert_eq!(
            std::fs::read_to_string(f.outside.join("new.txt")).unwrap(),
            "rest"
        );
        let mkdir = serde_json::json!({"path": "ext/made", "entry_type": "Directory"});
        let uri = format!("/api/storage/{}/entries", f.stor.id);
        let (s, body) = f.json("POST", &uri, mkdir).await;
        assert!(s.is_success(), "{s} {body}");
        assert!(f.outside.join("made").is_dir());
        let to = serde_json::json!({"path": "ext/made/moved.txt"});
        let (s, body) = f.json("PATCH", &f.entries("ext/new.txt"), to).await;
        assert!(s.is_success(), "{s} {body}");
        assert!(f.outside.join("made/moved.txt").is_file());
        let (s, _) = f
            .owner("DELETE", &f.entries("ext/made/moved.txt"), "")
            .await;
        assert!(s.is_success());
        assert!(!f.outside.join("made/moved.txt").exists());

        // DAV: PUT, MKCOL, PROPFIND, DELETE inside the target.
        let (s, _) = f.owner("PUT", &f.dav("ext/dav.txt"), "dav").await;
        assert!(s.is_success(), "{s}");
        assert_eq!(
            std::fs::read_to_string(f.outside.join("dav.txt")).unwrap(),
            "dav"
        );
        let (s, _) = f.owner("MKCOL", &f.dav("ext/col"), "").await;
        assert!(s.is_success(), "{s}");
        assert!(f.outside.join("col").is_dir());
        let (s, xml) = f.propfind("ext/").await;
        assert_eq!(s.as_u16(), 207);
        assert!(
            xml.contains("ext/dav.txt") && xml.contains("ext/col/"),
            "{xml}"
        );
        let (s, _) = f.owner("PUT", &f.dav("ext/a.txt"), "moved").await;
        assert!(s.is_success(), "{s}");
        let headers = [
            (header::AUTHORIZATION, f.bearer.clone()),
            (
                HeaderName::from_static("destination"),
                format!("http://localhost{}", f.dav("ext/b.txt")),
            ),
        ];
        let (s, body) = f.call("MOVE", &f.dav("ext/a.txt"), &headers, "").await;
        assert_eq!(s, StatusCode::CREATED, "{body}");
        assert!(!f.outside.join("a.txt").exists());
        assert_eq!(
            std::fs::read_to_string(f.outside.join("b.txt")).unwrap(),
            "moved"
        );
        assert!(f.rows_under("ext/a.txt").await.is_empty());
        assert_eq!(f.rows_under("ext/b.txt").await.len(), 1);
        let (s, _) = f.owner("DELETE", &f.dav("ext/dav.txt"), "").await;
        assert!(s.is_success(), "{s}");
        assert!(!f.outside.join("dav.txt").exists());

        // inotify never watches behind the link (ADR 0023): `notify` there
        // is refused, and nothing is created.
        let watch =
            serde_json::json!({"path": "ext/watched", "entry_type": "Directory", "notify": true});
        let (s, body) = f.json("POST", &uri, watch).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{body}");
        assert!(body.contains("scan it instead"), "{body}");
        assert!(!f.outside.join("watched").exists());
        let watch =
            serde_json::json!({"path": "inside", "entry_type": "Directory", "notify": true});
        let (s, body) = f.json("POST", &uri, watch).await;
        assert!(s.is_success(), "{s} {body}");

        // Share links and hashing reach it too.
        let token = public_share(&f.db, &f.stor, "album", false).await;
        let got = f
            .call("GET", &format!("/s/{token}/ext/f.txt"), &[], "")
            .await;
        assert_eq!(got, (StatusCode::OK, "outside".into()));
        let admin = [(header::AUTHORIZATION, admin(&f.db).await)];
        let uri = format!("/api/storage/{}/hash?path=file&mode=force", f.stor.id);
        let (s, body) = f.call("POST", &uri, &admin, "").await;
        assert!(s.is_success(), "{s} {body}");
        f.cleanup();
    });
}

#[test]
fn toggling_the_flag_takes_effect_and_s3_is_refused() {
    runtime().block_on(async {
        let f = fixture("exttoggle", false).await;
        let admin = admin(&f.db).await;
        refused("before", f.owner("GET", &f.raw("ext/f.txt"), "").await);
        let (s, body) = set_follow(&f, &admin, true).await;
        assert_eq!(s, StatusCode::OK, "{body}");
        let json: serde_json::Value = serde_json::from_str(&body).expect("json");
        assert_eq!(json["follow_external_symlinks"], true);
        let got = f.owner("GET", &f.raw("ext/f.txt"), "").await;
        assert_eq!(got, (StatusCode::OK, "outside".into()));
        let (s, _) = set_follow(&f, &admin, false).await;
        assert_eq!(s, StatusCode::OK);
        refused("after", f.owner("GET", &f.raw("ext/f.txt"), "").await);

        // Only an admin sets it.
        let uri = format!("/api/storage/{}", f.stor.id);
        let headers = [
            (header::AUTHORIZATION, f.bearer.clone()),
            (header::CONTENT_TYPE, "application/json".to_string()),
        ];
        let body = serde_json::json!({ "follow_external_symlinks": true }).to_string();
        let (s, _) = f.call("PUT", &uri, &headers, body).await;
        assert_eq!(s, StatusCode::FORBIDDEN);

        // Create: on for a local storage, 422 for S3.
        let headers = [
            (header::AUTHORIZATION, admin.clone()),
            (header::CONTENT_TYPE, "application/json".to_string()),
        ];
        let dir = scratch_dir("byteburrow_ext_create");
        let create =
            |body: serde_json::Value| f.call("POST", "/api/storage", &headers, body.to_string());
        let (s, body) = create(serde_json::json!({
            "name": format!("ext_local_{}", uniq()),
            "path": dir.to_string_lossy(),
            "default_user": f.owner.id,
            "default_group": f.stor.default_group,
            "follow_external_symlinks": true,
        }))
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        let json: serde_json::Value = serde_json::from_str(&body).expect("json");
        assert_eq!(json["follow_external_symlinks"], true);
        let created: Uuid = json_uuid(&json["id"]).expect("id");
        let s3 = serde_json::json!({
            "endpoint": "http://127.0.0.1:1",
            "bucket": "b",
            "prefix": "",
            "access_key_id": "k",
            "secret_access_key": "s",
        });
        let (s, body) = create(serde_json::json!({
            "name": format!("ext_s3_{}", uniq()),
            "backend": "s3",
            "s3": s3,
            "default_user": f.owner.id,
            "default_group": f.stor.default_group,
            "follow_external_symlinks": true,
        }))
        .await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{body}");

        // Update of an S3 storage: 422 too.
        let bucket = storage::ActiveModel {
            name: Set(format!("ext_s3_row_{}", uniq())),
            path: Set(String::new()),
            default_user: Set(f.owner.id),
            default_group: Set(f.stor.default_group),
            ignore_patterns: Set(String::new()),
            backend: Set(storage::StorageBackend::S3),
            s3_endpoint: Set(Some("http://127.0.0.1:1".into())),
            s3_bucket: Set(Some(format!("ext{}", uniq()).replace('_', ""))),
            s3_prefix: Set(Some(String::new())),
            s3_region: Set(Some("garage".into())),
            s3_access_key: Set(Some("k".into())),
            s3_secret_access_key: Set(Some("v2:x".into())),
            ..Default::default()
        }
        .insert(&f.db)
        .await
        .expect("s3 row");
        let uri = format!("/api/storage/{}", bucket.id);
        let body = serde_json::json!({ "follow_external_symlinks": true }).to_string();
        let (s, body) = f.call("PUT", &uri, &headers, body).await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{body}");

        for id in [created, bucket.id] {
            storage::Entity::delete_by_id(id)
                .exec(&f.db)
                .await
                .expect("delete");
        }
        std::fs::remove_dir_all(dir).ok();
        f.cleanup();
    });
}
