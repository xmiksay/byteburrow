//! Who sees what in a listing (ADR 0016): ignored names (`.git`) are listed
//! for owners — a DAV sync client needs them — and hidden only from
//! share-bounded callers, in the JSON listing, PROPFIND and the HTML index;
//! a listing through a symlinked directory keeps the requested path; PROPFIND
//! hrefs are percent-encoded (the storage root's with one slash) and report
//! one `creationdate` at Depth 0 and 1; `Depth: infinity` is refused only on
//! a collection; a share of the storage root is still share-bounded; an
//! expired share shows its recipient neither the index nor the storage.

use crate::common;

use axum::body::Body;
use axum::http::{HeaderName, Method, Request, StatusCode, header};
use byteburrow::auth::Auth;
use byteburrow::entity::{shared, storage, user};
use byteburrow::web::access::ContentAccess;
use common::*;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, IntoActiveModel, QueryFilter, Set};

const ODD: &str = "we#ird ?100%.txt";
const ODD_ENCODED: &str = "we%23ird%20%3F100%25.txt";

struct Fixture {
    db: sea_orm::DatabaseConnection,
    stor: storage::Model,
    root: std::path::PathBuf,
    owner: String,
    recipient: user::Model,
    /// Read-only public link on `album/`.
    token: String,
}

/// `album/` (shared with `recipient`, and by a public link) holds `ok.txt`,
/// an ignored `.git/`, a file named [`ODD`], `sub/inner.txt` and
/// `link -> sub`, a symlinked directory inside the share.
async fn fixture() -> Fixture {
    let db = test_db().await.clone();
    let owner = make_user(&db, "ls_owner", "pw").await;
    let recipient = make_user(&db, "ls_recip", "pw").await;
    let (stor, root) = make_storage(&db, &owner).await;
    let mut active = stor.clone().into_active_model();
    active.ignore_patterns = Set(".git".into());
    let stor: storage::Model = active.update(&db).await.expect("ignore patterns");
    for dir in ["album/sub", "album/.git"] {
        std::fs::create_dir_all(root.join(dir)).expect("mkdir");
    }
    for file in [
        "album/ok.txt",
        "album/sub/inner.txt",
        &format!("album/{ODD}"),
    ] {
        std::fs::write(root.join(file), "x").expect("write");
    }
    std::os::unix::fs::symlink("sub", root.join("album/link")).expect("symlink");
    share_dir(&db, &stor, "album", &recipient, false).await;
    Fixture {
        owner: bearer(&db, &owner).await,
        token: public_share(&db, &stor, "album", false).await,
        recipient,
        stor,
        root,
        db,
    }
}

impl Fixture {
    async fn call(
        &self,
        method: &str,
        uri: &str,
        headers: &[(HeaderName, &str)],
    ) -> (StatusCode, String) {
        let mut req = Request::builder()
            .method(Method::from_bytes(method.as_bytes()).expect("method"))
            .uri(uri);
        for (k, v) in headers {
            req = req.header(k, *v);
        }
        let (s, _, body) = send(full_app(&self.db), req.body(Body::empty()).expect("req")).await;
        (s, body)
    }

    async fn get(&self, who: &str, uri: &str) -> (StatusCode, String) {
        self.call("GET", uri, &[(header::AUTHORIZATION, who)]).await
    }

    async fn token_get(&self, uri: &str) -> (StatusCode, String) {
        let h = [(
            HeaderName::from_static("x-share-token"),
            self.token.as_str(),
        )];
        self.call("GET", uri, &h).await
    }

    async fn entries(&self, who: &str, path: &str) -> Vec<String> {
        let uri = format!("/api/storage/{}/entries?path={path}", self.stor.id);
        let (s, body) = self.get(who, &uri).await;
        assert_eq!(s, StatusCode::OK, "{body}");
        names(&body)
    }

    async fn propfind(&self, who: &str, path: &str, depth: &str) -> (StatusCode, String) {
        let uri = format!("/dav/storage/{}/{path}", self.stor.id);
        let h = [
            (header::AUTHORIZATION, who),
            (HeaderName::from_static("depth"), depth),
        ];
        self.call("PROPFIND", &uri, &h).await
    }

    fn recipient_dav(&self) -> String {
        basic(&self.recipient.username, "pw")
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

/// The `creationdate` of the `<D:response>` whose href ends in `href_end`.
fn creationdate(xml: &str, href_end: &str) -> String {
    let response = xml
        .split("<D:response>")
        .find(|r| r.contains(&format!("{href_end}</D:href>")))
        .unwrap_or_else(|| panic!("no {href_end}: {xml}"));
    let start = response.find("<D:creationdate>").expect("creationdate") + 16;
    let len = response[start..].find('<').expect("end");
    response[start..start + len].to_string()
}

#[test]
fn ignored_names_are_hidden_only_from_share_bounded_callers() {
    runtime().block_on(async {
        let f = fixture().await;
        // Owner: JSON listing, PROPFIND and a DAV collection GET list `.git`.
        assert!(
            f.entries(&f.owner, "album")
                .await
                .contains(&"album/.git".into())
        );
        let (s, xml) = f.propfind(&f.owner, "album", "1").await;
        assert_eq!(s, StatusCode::MULTI_STATUS);
        assert!(xml.contains("/album/.git/</D:href>"), "{xml}");
        let dav_get = format!("/dav/storage/{}/album/", f.stor.id);
        assert!(f.get(&f.owner, &dav_get).await.1.contains(".git"));

        // Recipient (share-only) and token holder: hidden everywhere.
        let recipient = bearer(&f.db, &f.recipient).await;
        let listed = f.entries(&recipient, "album").await;
        assert!(!listed.iter().any(|p| p.contains(".git")), "{listed:?}");
        let (s, xml) = f.propfind(&f.recipient_dav(), "album", "1").await;
        assert_eq!(s, StatusCode::MULTI_STATUS);
        assert!(!xml.contains(".git"), "{xml}");
        let index = format!("/api/storage/{}/index/album/", f.stor.id);
        let app_pw = app_password_basic(&f.db, &f.recipient).await;
        let (s, html) = f.get(&app_pw, &index).await;
        assert_eq!(s, StatusCode::OK);
        assert!(html.contains("ok.txt") && !html.contains(".git"), "{html}");
        let (_, body) = f.token_get("/api/share/entries?path=").await;
        assert!(!body.contains(".git"), "{body}");
        let (_, html) = f.call("GET", &format!("/s/{}/", f.token), &[]).await;
        assert!(html.contains("ok.txt") && !html.contains(".git"), "{html}");
    });
}

#[test]
fn listing_through_a_symlinked_dir_keeps_the_requested_path() {
    runtime().block_on(async {
        let f = fixture().await;
        let recipient = bearer(&f.db, &f.recipient).await;
        assert_eq!(
            f.entries(&recipient, "album/link").await,
            ["album/link/inner.txt"]
        );
        let raw = format!("/api/storage/{}/raw/album/link/inner.txt", f.stor.id);
        assert_eq!(f.get(&recipient, &raw).await.0, StatusCode::OK);

        let (s, body) = f.token_get("/api/share/entries?path=link").await;
        assert_eq!(
            (s, names(&body)),
            (StatusCode::OK, vec!["link/inner.txt".to_string()])
        );
        assert_eq!(
            f.token_get("/api/share/raw/link/inner.txt").await.0,
            StatusCode::OK
        );

        let (_, xml) = f.propfind(&f.recipient_dav(), "album/link", "1").await;
        assert!(xml.contains("/album/link/inner.txt</D:href>"), "{xml}");
    });
}

#[test]
fn propfind_hrefs_are_encoded_and_creationdate_is_stable() {
    runtime().block_on(async {
        let f = fixture().await;
        let (_, xml) = f.propfind(&f.owner, "album", "1").await;
        let href = format!("/dav/storage/{}/album/{ODD_ENCODED}", f.stor.id);
        assert!(xml.contains(&format!("<D:href>{href}</D:href>")), "{xml}");
        // Raw only as the displayname, never in an href.
        assert!(!xml.contains("/we#ird"), "{xml}");
        assert!(xml.contains(&format!("<D:displayname>{ODD}</D:displayname>")));
        // The encoded href is one URL path the server resolves back.
        assert_eq!(f.get(&f.owner, &href).await.0, StatusCode::OK);

        let (_, own) = f
            .propfind(&f.owner, &format!("album/{ODD_ENCODED}"), "0")
            .await;
        assert_eq!(
            creationdate(&own, ODD_ENCODED),
            creationdate(&xml, ODD_ENCODED)
        );
        assert!(!creationdate(&xml, ODD_ENCODED).is_empty());
        let (_, link) = f.propfind(&f.owner, "album/link", "0").await;
        assert_eq!(
            creationdate(&link, "album/link/"),
            creationdate(&xml, "album/link/")
        );
    });
}

#[test]
fn propfind_depth_infinity_is_refused_only_on_a_collection() {
    runtime().block_on(async {
        let f = fixture().await;
        for who in [f.owner.clone(), f.recipient_dav()] {
            let (s, body) = f.propfind(&who, "album", "infinity").await;
            assert_eq!(s, StatusCode::FORBIDDEN, "{body}");
            assert!(body.contains("<D:propfind-finite-depth/>"), "{body}");
            // RFC 4918 §9.1: on a file, infinity is Depth 0.
            let (s, xml) = f.propfind(&who, "album/ok.txt", "infinity").await;
            assert_eq!(s, StatusCode::MULTI_STATUS, "{xml}");
            assert_eq!(xml.matches("<D:response>").count(), 1, "{xml}");
            assert!(xml.contains("/album/ok.txt</D:href>"), "{xml}");
        }
    });
}

#[test]
fn the_storage_root_href_has_one_trailing_slash() {
    runtime().block_on(async {
        let f = fixture().await;
        let (s, xml) = f.propfind(&f.owner, "", "1").await;
        assert_eq!(s, StatusCode::MULTI_STATUS, "{xml}");
        let root = format!("/dav/storage/{}/", f.stor.id);
        assert!(xml.contains(&format!("<D:href>{root}</D:href>")), "{xml}");
        assert!(
            xml.contains(&format!("<D:href>{root}album/</D:href>")),
            "{xml}"
        );
        assert!(!xml.contains(&format!("{root}/")), "{xml}");
    });
}

#[test]
fn a_share_of_the_storage_root_is_still_share_bounded() {
    runtime().block_on(async {
        let f = fixture().await;
        let whole = make_user(&f.db, "ls_rootshare", "pw").await;
        share_dir(&f.db, &f.stor, "", &whole, false).await;
        let listed = f.entries(&bearer(&f.db, &whole).await, "album").await;
        assert!(listed.contains(&"album/ok.txt".into()), "{listed:?}");
        assert!(!listed.iter().any(|p| p.contains(".git")), "{listed:?}");
        let dav = basic(&whole.username, "pw");
        let (s, xml) = f.propfind(&dav, "album", "1").await;
        assert_eq!(s, StatusCode::MULTI_STATUS, "{xml}");
        assert!(xml.contains("/album/ok.txt</D:href>"), "{xml}");
        assert!(!xml.contains(".git"), "{xml}");
    });
}

#[test]
fn an_expired_share_shows_neither_index_nor_storage() {
    runtime().block_on(async {
        let f = fixture().await;
        let auth = Auth::new(f.recipient.clone());
        let reaches = |a: ContentAccess| match a {
            ContentAccess::Scoped { roots, .. } => roots.iter().any(|r| r.storage_id == f.stor.id),
            ContentAccess::All => panic!("non-admin"),
        };
        let access = ContentAccess::load(&auth, &f.db).await.expect("access");
        assert!(reaches(access), "a valid share reaches its subtree");
        let recipient = bearer(&f.db, &f.recipient).await;
        let (_, list) = f.get(&recipient, "/api/storage?per_page=200").await;
        assert!(
            list.contains(&format!("\"id\":\"{}\",", f.stor.id)),
            "{list}"
        );

        let album = dir_entry(&f.db, &f.stor, "album").await;
        let shares = shared::Entity::find()
            .filter(shared::Column::PathId.eq(album.id))
            .all(&f.db)
            .await
            .expect("shares");
        for share in shares
            .into_iter()
            .filter(|s| s.user_ids.contains(&f.recipient.id))
        {
            let mut active = share.into_active_model();
            let past = chrono::Utc::now() - chrono::Duration::hours(1);
            active.expires_at = Set(Some(past));
            active.update(&f.db).await.expect("expire");
        }
        let access = ContentAccess::load(&auth, &f.db).await.expect("access");
        assert!(!reaches(access), "an expired share reaches nothing");
        let (_, list) = f.get(&recipient, "/api/storage?per_page=200").await;
        assert!(
            !list.contains(&format!("\"id\":\"{}\",", f.stor.id)),
            "{list}"
        );
        let index = format!("/api/storage/{}/index/album/", f.stor.id);
        let app_pw = app_password_basic(&f.db, &f.recipient).await;
        assert_eq!(f.get(&app_pw, &index).await.0, StatusCode::FORBIDDEN);
        std::fs::remove_dir_all(&f.root).ok();
    });
}
