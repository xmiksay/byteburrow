//! Share roots that fail to resolve (#112, ADR 0005): in the photo and face
//! listings a real I/O error (here ELOOP) on a share root — or on one entry
//! below it — is logged and skips that root (entry), the rest is returned;
//! a single-item check (meta) keeps the 500. EACCES only hides: a root the
//! server may not resolve reaches nothing, listing and meta alike. And a
//! present share root never lends its reach to content outside it.

use crate::common;

use axum::http::StatusCode;
use common::content::{Content, content, keys};
use common::*;
use serde_json::json;
use std::os::unix::fs::PermissionsExt;

/// Replace the directory or file at `path` with a symlink to itself.
fn make_loop(c: &Content, path: &str) {
    let full = c.root.join(path);
    if full.is_dir() {
        std::fs::remove_dir_all(&full).expect("rm dir");
    } else {
        std::fs::remove_file(&full).expect("rm file");
    }
    let name = path.rsplit('/').next().expect("name");
    std::os::unix::fs::symlink(name, &full).expect("symlink loop");
}

#[test]
fn a_looping_share_root_is_skipped_in_listings_and_a_500_for_one_item() {
    runtime().block_on(async {
        let c = content().await;
        let r = make_user(&c.db, "ce_root_loop", "pw").await;
        c.share("docs/a.jpg", &[r.id], &[], false, None).await;
        c.share("photos/sub", &[r.id], &[], false, None).await;
        make_loop(&c, "photos/sub");
        let auth = bearer(&c.db, &r).await;
        let photos = c.photos(&auth).await;
        assert_eq!(photos.keys().copied().collect::<Vec<_>>(), ["a"]);
        assert_eq!(c.face_keys(&auth).await, keys(&["a"]));
        let (s, body) = c.get(&auth, "/api/face/clusters").await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert_eq!(c.meta_status(&auth, "a").await, StatusCode::OK);
        assert_eq!(
            c.meta_status(&auth, "c").await,
            StatusCode::INTERNAL_SERVER_ERROR
        );
        c.cleanup();
    });
}

#[test]
fn a_looping_entry_is_skipped_in_listings_and_a_500_for_one_item() {
    runtime().block_on(async {
        let c = content().await;
        let r = make_user(&c.db, "ce_entry_loop", "pw").await;
        c.share("docs", &[r.id], &[], false, None).await;
        // docs/link.jpg carries [secret]; now it loops instead of leaving.
        make_loop(&c, "docs/link.jpg");
        let auth = bearer(&c.db, &r).await;
        let photos = c.photos(&auth).await;
        assert_eq!(
            photos
                .keys()
                .copied()
                .collect::<std::collections::BTreeSet<_>>(),
            keys(&["a", "dup"])
        );
        assert_eq!(c.face_keys(&auth).await, keys(&["a", "dup"]));
        assert_eq!(
            c.meta_status(&auth, "secret").await,
            StatusCode::INTERNAL_SERVER_ERROR
        );
        c.cleanup();
    });
}

#[test]
fn an_unresolvable_share_root_is_hidden_not_an_error() {
    runtime().block_on(async {
        let c = content().await;
        let r = make_user(&c.db, "ce_eacces", "pw").await;
        c.share("docs/a.jpg", &[r.id], &[], false, None).await;
        c.share("photos/sub", &[r.id], &[], false, None).await;
        let photos_dir = c.root.join("photos");
        let mode = |m| std::fs::Permissions::from_mode(m);
        std::fs::set_permissions(&photos_dir, mode(0o000)).expect("chmod");
        // Running as root, EACCES never happens: nothing to show.
        let privileged = std::fs::metadata(photos_dir.join("sub")).is_ok();
        if !privileged {
            let auth = bearer(&c.db, &r).await;
            let photos = c.photos(&auth).await;
            assert_eq!(photos.keys().copied().collect::<Vec<_>>(), ["a"]);
            assert_eq!(c.face_keys(&auth).await, keys(&["a"]));
            assert_eq!(c.meta_status(&auth, "c").await, StatusCode::FORBIDDEN);
        }
        std::fs::set_permissions(&photos_dir, mode(0o755)).expect("chmod back");
        c.cleanup();
    });
}

#[test]
fn a_present_share_root_reaches_nothing_outside_it_in_the_same_storage() {
    runtime().block_on(async {
        let c = content().await;
        let r = make_user(&c.db, "ce_outside", "pw").await;
        c.share("photos", &[r.id], &[], true, None).await;
        assert!(c.root.join("photos").is_dir());
        let auth = bearer(&c.db, &r).await;
        let h = [("authorization", auth.as_str())];
        // [a] lives only in docs/, outside the recipient's photos/ share.
        assert_eq!(c.meta_status(&auth, "a").await, StatusCode::FORBIDDEN);
        assert!(!c.photos(&auth).await.contains_key("a"));
        assert!(!c.face_keys(&auth).await.contains("a"));
        let face = c.faces["a"];
        let body = Some(json!({ "contact_id": c.contact.id }));
        let uri = format!("/api/face/refs/{face}/confirm");
        let (s, text) = c.call("POST", &uri, &h, body).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{text}");
        // Inside the share the same caller reaches and changes.
        assert_eq!(c.meta_status(&auth, "b").await, StatusCode::OK);
        c.cleanup();
    });
}
