//! `follow_external_symlinks` (#103, ADR 0023), continued: switching the
//! flag off drops the rows indexed behind an outside link with their
//! content (photo, face — GC'd), immediately on the update and on the next
//! scan; the Nextcloud WebDAV door and DAV COPY follow the flag; an FTP drop
//! may sit behind a followed link, but a symlink below its folder stays
//! refused; DLNA streams a media file behind a followed link.

use crate::common::dlna::{self, HOST};
use crate::common::ftp::{code, login, make_drop, put, start};
use crate::common::image::bmp;
use crate::common::nextcloud::nc_request;
use crate::common::scratch::scratch_db_with;
use crate::common::*;
use crate::external_symlink_integration::{Fx, admin, fixture, set_follow};
use axum::body::Body;
use axum::http::{HeaderName, Request, StatusCode, header};
use byteburrow::entity::{entry, photo, storage};
use byteburrow::migration::Migrator;
use byteburrow::storage::Storage;
use byteburrow_worker::media::fixtures::mp3;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use sea_orm_migration::MigratorTrait;
use sha2::{Digest, Sha256};

/// Set the flag in the row directly (the CLI's way, without its cleanup).
async fn set_flag(f: &mut Fx, follow: bool) {
    let mut row: storage::ActiveModel = f.stor.clone().into();
    row.follow_external_symlinks = Set(follow);
    f.stor = row.update(&f.db).await.expect("set flag");
}

/// `ext/p.bmp` written through the link, with a photo row and a face; its
/// hash.
async fn photo_behind_the_link(f: &Fx) -> Vec<u8> {
    let bytes = bmp(8, 8, &Sha256::digest(uniq().as_bytes()));
    Storage::new(f.stor.clone())
        .put_bytes(&f.db, "ext/p.bmp", &bytes)
        .await
        .expect("put through the link");
    let hash = Sha256::digest(&bytes).to_vec();
    photo::ActiveModel {
        hash: Set(hash.clone()),
        latitude: Set(None),
        longitude: Set(None),
        date: Set(None),
        place: Set(None),
    }
    .insert(&f.db)
    .await
    .expect("photo");
    face::insert(&f.db, &hash, 0, face::State::default()).await;
    hash
}

/// Whether the owner's photo search lists `hash`.
async fn owner_sees(f: &Fx, hash: &[u8]) -> bool {
    let (s, body) = f.owner("GET", "/api/photo/search", "").await;
    assert_eq!(s, StatusCode::OK, "{body}");
    body.contains(&hex::encode(hash))
}

async fn content_left(f: &Fx, hash: &[u8]) -> bool {
    let photo = photo::Entity::find_by_id(hash.to_vec()).one(&f.db).await;
    let faces = byteburrow::entity::face::Entity::find()
        .filter(byteburrow::entity::face::Column::Hash.eq(hash.to_vec()))
        .all(&f.db)
        .await;
    photo.expect("photo").is_some() || !faces.expect("faces").is_empty()
}

async fn rows_behind_links(f: &Fx) -> Vec<String> {
    let mut rows = Vec::new();
    for prefix in ["ext", "file", "album/ext"] {
        rows.extend(f.rows_under(prefix).await);
    }
    rows
}

async fn scan(f: &Fx) {
    let uri = format!("/api/storage/{}/scan", f.stor.id);
    let (s, body) = f.owner("POST", &uri, "").await;
    assert_eq!(s, StatusCode::OK, "{body}");
}

#[test]
fn switching_off_drops_the_rows_and_content_behind_the_link() {
    runtime().block_on(async {
        let mut f = fixture("extoffrows", true).await;

        // Switched off in the row alone: the next scan drops them.
        let hash = photo_behind_the_link(&f).await;
        scan(&f).await;
        assert!(
            f.rows_under("album/ext/")
                .await
                .contains(&"album/ext/f.txt".into())
        );
        assert!(owner_sees(&f, &hash).await);
        set_flag(&mut f, false).await;
        scan(&f).await;
        assert_eq!(rows_behind_links(&f).await, Vec::<String>::new());
        assert!(!content_left(&f, &hash).await);
        assert!(!owner_sees(&f, &hash).await);

        // Switched off over the API: dropped at once, no scan needed.
        set_flag(&mut f, true).await;
        let hash = photo_behind_the_link(&f).await;
        scan(&f).await;
        assert!(!rows_behind_links(&f).await.is_empty());
        let (s, body) = set_follow(&f, &admin(&f.db).await, false).await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert_eq!(rows_behind_links(&f).await, Vec::<String>::new());
        assert!(!content_left(&f, &hash).await);
        assert!(!owner_sees(&f, &hash).await);

        // The target itself is untouched; the storage's own rows stay.
        assert!(f.outside.join("p.bmp").is_file() && f.outside.join("f.txt").is_file());
        assert!(!f.rows_under("album").await.is_empty());
        f.cleanup();
    });
}

/// `method` on the Nextcloud WebDAV path `path` of the storage folder.
async fn nc(
    f: &Fx,
    auth: &str,
    method: &str,
    path: &str,
    body: &'static str,
) -> (StatusCode, String) {
    let uri = format!(
        "/remote.php/dav/files/{}/{}/{path}",
        f.owner.username, f.stor.name
    );
    let req = nc_request(method, &uri, Some(auth), &[], body.into());
    let (s, _, body) = send(full_app(&f.db), req).await;
    (s, body)
}

/// DAV `COPY from` to `to`.
async fn copy(f: &Fx, from: &str, to: &str) -> (StatusCode, String) {
    let headers = [
        (header::AUTHORIZATION, f.bearer.clone()),
        (
            HeaderName::from_static("destination"),
            format!("http://localhost{}", f.dav(to)),
        ),
    ];
    f.call("COPY", &f.dav(from), &headers, "").await
}

#[test]
fn nextcloud_and_dav_copy_follow_the_flag() {
    runtime().block_on(async {
        let mut f = fixture("extnc", false).await;
        let auth = app_password_basic(&f.db, &f.owner).await;
        let (s, body) = nc(&f, &auth, "GET", "ext/f.txt", "").await;
        assert!(!s.is_success() && !body.contains("outside"), "{s} {body}");
        let (s, _) = nc(&f, &auth, "PUT", "ext/nc.txt", "nc").await;
        assert!(!s.is_success(), "{s}");
        assert!(!f.outside.join("nc.txt").exists());

        set_flag(&mut f, true).await;
        let got = nc(&f, &auth, "GET", "ext/f.txt", "").await;
        assert_eq!(got, (StatusCode::OK, "outside".into()));
        let (s, _) = nc(&f, &auth, "PUT", "ext/nc.txt", "nc").await;
        assert!(s.is_success(), "{s}");
        assert_eq!(
            std::fs::read_to_string(f.outside.join("nc.txt")).unwrap(),
            "nc"
        );

        // DAV COPY of the link copies the target's content into the
        // storage; of a path inside it, within the target.
        let (s, body) = copy(&f, "ext", "copied").await;
        assert!(s.is_success(), "{s} {body}");
        let copied = f.root.join("copied");
        let meta = std::fs::symlink_metadata(&copied).expect("copied");
        assert!(meta.is_dir(), "a real directory, not a link");
        assert_eq!(
            std::fs::read_to_string(copied.join("f.txt")).unwrap(),
            "outside"
        );
        let (s, body) = copy(&f, "ext/f.txt", "ext/g.txt").await;
        assert!(s.is_success(), "{s} {body}");
        assert_eq!(
            std::fs::read_to_string(f.outside.join("g.txt")).unwrap(),
            "outside"
        );

        set_flag(&mut f, false).await;
        let (s, _) = copy(&f, "ext/f.txt", "ext/h.txt").await;
        assert!(!s.is_success(), "{s}");
        assert!(!f.outside.join("h.txt").exists());
        f.cleanup();
    });
}

#[test]
fn an_ftp_drop_may_sit_behind_the_link_but_refuses_symlinks_below_it() {
    runtime().block_on(async {
        let f = fixture("extftp", true).await;
        std::fs::create_dir_all(f.outside.join("in")).expect("mkdir");
        let elsewhere = scratch_dir("byteburrow_ext_ftp_elsewhere");
        std::os::unix::fs::symlink(&elsewhere, f.outside.join("in/away")).expect("symlink");
        let addr = start(&f.db).await;

        // A drop on the storage root: `ext` is a symlink below its folder.
        let (user, pass) = make_drop(&f.db, &f.owner, &f.stor, "").await;
        let mut ftp = login(addr, &user, &pass).await.expect("login");
        assert_eq!(code(put(&mut ftp, "ext/x.pdf", b"x").await), 550);
        assert!(!f.outside.join("x.pdf").exists());
        put(&mut ftp, "root.pdf", b"r").await.expect("STOR");

        // A drop whose folder lies behind the link: content behind it is
        // an ordinary part of the storage; a symlink below it is refused.
        let (user, pass) = make_drop(&f.db, &f.owner, &f.stor, "ext/in").await;
        let mut ftp = login(addr, &user, &pass).await.expect("login");
        put(&mut ftp, "scan.pdf", b"s")
            .await
            .expect("STOR behind the link");
        assert_eq!(std::fs::read(f.outside.join("in/scan.pdf")).unwrap(), b"s");
        assert_eq!(code(put(&mut ftp, "away/y.pdf", b"y").await), 550);
        assert!(!elsewhere.join("y.pdf").exists());
        std::fs::remove_dir_all(&elsewhere).ok();
        f.cleanup();
    });
}

/// DLNA (a scratch database: its libraries span every flagged storage)
/// streams `/media/{id}` of a row behind a followed link from the target.
#[test]
fn dlna_streams_media_behind_a_followed_link() {
    runtime().block_on(async {
        let (_scratch, db) = scratch_db_with(test_db().await, 2).await;
        Migrator::up(&db, None).await.expect("migrate");
        let (shown, root) = dlna::storage_of(&db, true).await;
        let mut row: storage::ActiveModel = shown.model.into();
        row.follow_external_symlinks = Set(true);
        let shown = Storage::new(row.update(&db).await.expect("follow"));
        let outside = scratch_dir("byteburrow_ext_dlna");
        std::os::unix::fs::symlink(&outside, root.join("ext")).expect("symlink");
        let bytes = mp3(&[("TIT2", "Outside")], None, 10);
        shown
            .put_bytes(&db, "ext/out.mp3", &bytes)
            .await
            .expect("put");
        assert!(outside.join("out.mp3").is_file());
        let id = entry::Entity::find()
            .filter(entry::Column::StorageId.eq(shown.model.id))
            .filter(entry::Column::Path.eq("ext/out.mp3"))
            .one(&db)
            .await
            .expect("query")
            .expect("row")
            .id;

        let req = Request::builder()
            .uri(format!("/media/{id}"))
            .header(header::HOST, HOST)
            .header(header::RANGE, "bytes=0-9")
            .body(Body::empty())
            .expect("request");
        let (s, h, _) = send(dlna::server(&db), req).await;
        assert_eq!(s, StatusCode::PARTIAL_CONTENT);
        assert_eq!(h[header::CONTENT_TYPE], "audio/mpeg");
        assert_eq!(
            h[header::CONTENT_RANGE],
            format!("bytes 0-9/{}", bytes.len()).as_str()
        );
        std::fs::remove_dir_all(&root).ok();
        std::fs::remove_dir_all(&outside).ok();
    });
}
