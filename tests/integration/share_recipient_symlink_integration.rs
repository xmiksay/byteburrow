//! A logged-in share recipient is confined like a share token (ADR 0016):
//! a path reached only through a share must *resolve* inside the share root,
//! so a symlink in the share pointing elsewhere in the storage does not widen
//! it — on the raw route, the browsable index, uploads and DAV. The storage
//! owner is unaffected.

use crate::common;
use uuid::Uuid;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use common::*;
use std::os::unix::fs::symlink;

struct Fixture {
    db: sea_orm::DatabaseConnection,
    root: std::path::PathBuf,
    sid: Uuid,
    owner_cookie: String,
    /// Recipient of the writable share `album/`: Bearer, cookie, DAV Basic.
    bearer: String,
    cookie: String,
    dav_basic: String,
}

/// `album/` (shared) holds `ok.txt`, `leak.txt -> ../secret.txt` and
/// `link -> ../private` (a directory with `secret.txt`).
async fn fixture() -> Fixture {
    let db = test_db().await.clone();
    let owner = make_user(&db, "sym_owner", "pw").await;
    let recipient = make_user(&db, "sym_recip", "pw").await;
    let (stor, root) = make_storage(&db, &owner).await;
    std::fs::create_dir_all(root.join("album")).expect("mkdir");
    std::fs::create_dir_all(root.join("private")).expect("mkdir");
    std::fs::write(root.join("album/ok.txt"), "ok").expect("write");
    std::fs::write(root.join("secret.txt"), "secret").expect("write");
    std::fs::write(root.join("private/secret.txt"), "secret").expect("write");
    symlink(root.join("secret.txt"), root.join("album/leak.txt")).expect("symlink");
    symlink(root.join("private"), root.join("album/link")).expect("symlink");
    share_dir(&db, &stor, "album", &recipient, true).await;
    Fixture {
        owner_cookie: session_cookie(&db, &owner).await,
        bearer: bearer(&db, &recipient).await,
        cookie: session_cookie(&db, &recipient).await,
        dav_basic: basic(&recipient.username, "pw"),
        sid: stor.id,
        root,
        db,
    }
}

impl Fixture {
    async fn call(
        &self,
        method: Method,
        uri: &str,
        auth: (header::HeaderName, &str),
        body: &'static str,
    ) -> (StatusCode, String) {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header(auth.0, auth.1)
            .body(Body::from(body))
            .expect("req");
        let (s, _, body) = send(full_app(&self.db), req).await;
        (s, body)
    }

    async fn raw(&self, path: &str) -> (StatusCode, String) {
        let uri = format!("/api/storage/{}/raw/{path}", self.sid);
        let auth = (header::AUTHORIZATION, self.bearer.as_str());
        self.call(Method::GET, &uri, auth, "").await
    }

    async fn index(&self, path: &str, cookie: &str) -> (StatusCode, String) {
        let uri = format!("/api/storage/{}/index/{path}", self.sid);
        self.call(Method::GET, &uri, (header::COOKIE, cookie), "")
            .await
    }
}

#[test]
fn recipient_raw_reads_do_not_follow_a_symlink_out_of_the_share() {
    runtime().block_on(async {
        let f = fixture().await;
        assert_eq!(f.raw("album/ok.txt").await, (StatusCode::OK, "ok".into()));
        for path in ["album/leak.txt", "album/link/secret.txt", "album/link/"] {
            let (s, body) = f.raw(path).await;
            assert_eq!(s, StatusCode::FORBIDDEN, "{path}");
            assert!(!body.contains("secret"), "{path}: {body}");
        }
    });
}

#[test]
fn recipient_index_hides_and_refuses_a_symlink_out_of_the_share() {
    runtime().block_on(async {
        let f = fixture().await;
        let (s, html) = f.index("album/", &f.cookie).await;
        assert_eq!(s, StatusCode::OK);
        assert!(html.contains("href=\"ok.txt\""), "{html}");
        for hidden in ["href=\"leak.txt\"", "href=\"link/\""] {
            assert!(!html.contains(hidden), "{hidden}: {html}");
        }
        for path in ["album/link/", "album/link/secret.txt", "album/leak.txt"] {
            let (s, body) = f.index(path, &f.cookie).await;
            assert_eq!(s, StatusCode::FORBIDDEN, "{path}");
            assert!(!body.contains("secret"), "{path}: {body}");
        }
        // The storage owner still sees (and may follow) the link.
        let (s, html) = f.index("album/", &f.owner_cookie).await;
        assert_eq!(s, StatusCode::OK);
        assert!(html.contains("href=\"link/\""), "{html}");
    });
}

#[test]
fn recipient_uploads_do_not_follow_a_symlink_out_of_the_share() {
    runtime().block_on(async {
        let f = fixture().await;
        let auth = (header::AUTHORIZATION, f.bearer.as_str());
        let uri = format!("/api/storage/{}/raw/album/link/new.txt", f.sid);
        let (s, _) = f.call(Method::PUT, &uri, auth.clone(), "x").await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        assert!(!f.root.join("private/new.txt").exists());

        // Inside the share the writable recipient still uploads.
        let uri = format!("/api/storage/{}/raw/album/new.txt", f.sid);
        let (s, _) = f.call(Method::PUT, &uri, auth, "x").await;
        assert!(s.is_success(), "{s}");
        assert!(f.root.join("album/new.txt").exists());
    });
}

#[test]
fn recipient_dav_does_not_follow_a_symlink_out_of_the_share() {
    runtime().block_on(async {
        let f = fixture().await;
        let auth = (header::AUTHORIZATION, f.dav_basic.as_str());
        let dav = |p: &str| format!("/dav/storage/{}/{p}", f.sid);
        let (s, body) = f
            .call(Method::GET, &dav("album/link/secret.txt"), auth.clone(), "")
            .await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        assert!(!body.contains("secret"), "{body}");
        let put = Method::PUT;
        let (s, _) = f
            .call(put, &dav("album/link/dav.txt"), auth.clone(), "x")
            .await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        assert!(!f.root.join("private/dav.txt").exists());

        let (s, html) = f.call(Method::GET, &dav("album/"), auth, "").await;
        assert_eq!(s, StatusCode::OK);
        assert!(html.contains("ok.txt"), "{html}");
        assert!(!html.contains("leak.txt"), "{html}");
        assert!(!html.contains("href=\"link/\""), "{html}");
    });
}

#[test]
fn recipient_calendar_query_does_not_read_a_symlink_out_of_the_share() {
    runtime().block_on(async {
        let f = fixture().await;
        std::fs::create_dir_all(f.root.join("album/cal")).expect("mkdir");
        std::fs::write(f.root.join("album/cal/ok.ics"), "BEGIN:VCALENDAR ok").expect("write");
        std::fs::write(f.root.join("secret.ics"), "BEGIN:VCALENDAR secret").expect("write");
        symlink(f.root.join("secret.ics"), f.root.join("album/cal/leak.ics")).expect("symlink");
        let query = r#"<?xml version="1.0"?><C:calendar-query xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav"><D:prop><C:calendar-data/></D:prop></C:calendar-query>"#;
        let req = Request::builder()
            .method(Method::from_bytes(b"REPORT").expect("method"))
            .uri(format!("/dav/storage/{}/album/cal/", f.sid))
            .header(header::AUTHORIZATION, &f.dav_basic)
            .header("depth", "1")
            .body(Body::from(query))
            .expect("req");
        let (s, _, xml) = send(full_app(&f.db), req).await;
        assert_eq!(s, StatusCode::MULTI_STATUS, "{xml}");
        assert!(xml.contains("ok.ics") && xml.contains("BEGIN:VCALENDAR ok"), "{xml}");
        assert!(!xml.contains("leak.ics"), "{xml}");
        assert!(!xml.contains("secret"), "{xml}");
    });
}
