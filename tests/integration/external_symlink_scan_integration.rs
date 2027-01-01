//! `follow_external_symlinks` (#103, ADR 0023), continued: a symlink cycle
//! never hangs a scan, deleting or moving the link acts on the link and
//! keeps its target, and a share recipient stays bounded by the storage
//! path — not by where a symlink resolves.

use crate::common::*;
use crate::external_symlink_integration::fixture;
use axum::http::{HeaderName, StatusCode, header};
use std::os::unix::fs::symlink;
use std::time::Duration;

#[test]
fn a_symlink_cycle_does_not_hang_a_scan() {
    runtime().block_on(async {
        let f = fixture("extcycle", true).await;
        std::fs::create_dir_all(f.outside.join("sub")).expect("mkdir");
        std::fs::write(f.outside.join("sub/g.txt"), "g").expect("write");
        symlink(&f.outside, f.outside.join("loop")).expect("symlink");
        symlink(&f.outside, f.outside.join("sub/up")).expect("symlink");
        symlink(&f.root, f.outside.join("back")).expect("symlink");
        symlink(&f.root, f.root.join("self")).expect("symlink");

        let uri = format!("/api/storage/{}/scan", f.stor.id);
        let scan = f.owner("POST", &uri, "");
        let (s, body) = tokio::time::timeout(Duration::from_secs(60), scan)
            .await
            .expect("the scan ends");
        assert_eq!(s, StatusCode::OK, "{body}");
        // Every link to the target is walked; the cycles inside it are not.
        for link in ["ext", "album/ext"] {
            let rows = f.rows_under(&format!("{link}/")).await;
            assert!(
                rows.contains(&format!("{link}/sub/g.txt")),
                "{link}: {rows:?}"
            );
            for row in rows {
                assert!(!row.contains("loop/") && !row.contains("up/"), "{row}");
                assert!(!row.contains("back/") && !row.contains("self/"), "{row}");
            }
        }
        // A second scan finds the same rows (no link "wins" by walk order).
        let before = f.rows_under("").await.len();
        let (s, body) = f.owner("POST", &uri, "").await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert_eq!(f.rows_under("").await.len(), before);
        f.cleanup();
    });
}

#[test]
fn deleting_or_moving_the_link_keeps_the_target() {
    runtime().block_on(async {
        let f = fixture("extlink", true).await;
        let (s, _) = f
            .owner("POST", &format!("/api/storage/{}/scan", f.stor.id), "")
            .await;
        assert_eq!(s, StatusCode::OK);
        assert!(!f.rows_under("ext/").await.is_empty());
        let target_intact = || {
            assert_eq!(
                std::fs::read_to_string(f.outside.join("f.txt")).unwrap(),
                "outside"
            );
        };
        let is_link = |p: &str| {
            std::fs::symlink_metadata(f.root.join(p)).is_ok_and(|m| m.file_type().is_symlink())
        };

        // REST rename of the link moves the link, with its rows.
        let headers = [
            (header::AUTHORIZATION, f.bearer.clone()),
            (header::CONTENT_TYPE, "application/json".to_string()),
        ];
        let body = serde_json::json!({"path": "renamed"}).to_string();
        let (s, body) = f.call("PATCH", &f.entries("ext"), &headers, body).await;
        assert!(s.is_success(), "{s} {body}");
        assert!(is_link("renamed") && !f.root.join("ext").exists());
        assert!(f.rows_under("ext/").await.is_empty());
        assert!(
            f.rows_under("renamed/")
                .await
                .contains(&"renamed/f.txt".to_string())
        );
        target_intact();

        // DAV MOVE of the link, then DAV DELETE of it.
        let headers = [
            (header::AUTHORIZATION, f.bearer.clone()),
            (
                HeaderName::from_static("destination"),
                format!("http://localhost{}", f.dav("again")),
            ),
        ];
        let (s, body) = f.call("MOVE", &f.dav("renamed"), &headers, "").await;
        assert!(s.is_success(), "{s} {body}");
        assert!(is_link("again"));
        target_intact();
        let (s, _) = f.owner("DELETE", &f.dav("again"), "").await;
        assert!(s.is_success(), "{s}");
        assert!(std::fs::symlink_metadata(f.root.join("again")).is_err());
        assert!(f.rows_under("again").await.is_empty());
        target_intact();

        // REST DELETE of a directory link and of a file link.
        for link in ["album/ext", "file"] {
            let (s, body) = f.owner("DELETE", &f.entries(link), "").await;
            assert!(s.is_success(), "{link}: {s} {body}");
            assert!(
                std::fs::symlink_metadata(f.root.join(link)).is_err(),
                "{link}"
            );
            target_intact();
        }
        assert!(f.outside.is_dir());
        f.cleanup();
    });
}

#[test]
fn a_share_recipient_is_bounded_by_the_storage_path() {
    runtime().block_on(async {
        let f = fixture("extshare", true).await;
        let recipient = make_user(&f.db, "extrecip", "pw").await;
        share_dir(&f.db, &f.stor, "album", &recipient, true).await;
        let auth = [(header::AUTHORIZATION, bearer(&f.db, &recipient).await)];

        // Under the share's storage path: read and write through the link.
        let got = f.call("GET", &f.raw("album/ext/f.txt"), &auth, "").await;
        assert_eq!(got, (StatusCode::OK, "outside".into()));
        let (s, _) = f.call("PUT", &f.raw("album/ext/r.txt"), &auth, "r").await;
        assert!(s.is_success(), "{s}");
        assert!(f.outside.join("r.txt").is_file());
        let (s, _) = f.call("PUT", &f.dav("album/ext/d.txt"), &auth, "d").await;
        assert!(s.is_success(), "{s}");

        // Outside it, the same target stays out of reach.
        for path in ["ext/f.txt", "file", "ext/r.txt"] {
            let (s, body) = f.call("GET", &f.raw(path), &auth, "").await;
            assert_eq!(s, StatusCode::FORBIDDEN, "{path}");
            assert!(!body.contains("outside"), "{path}: {body}");
            let (s, _) = f.call("GET", &f.dav(path), &auth, "").await;
            assert_eq!(s, StatusCode::FORBIDDEN, "{path}");
        }
        let (s, _) = f.call("PUT", &f.raw("ext/w.txt"), &auth, "w").await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        assert!(!f.outside.join("w.txt").exists());
        f.cleanup();
    });
}
