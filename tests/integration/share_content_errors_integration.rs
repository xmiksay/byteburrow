//! Share roots that fail to resolve (#112, ADR 0005): in the photo and face
//! listings a real I/O error (here ELOOP) on a share root — or on one entry
//! below it — is logged and skips that root (entry), the rest is returned;
//! a single-item check (meta) and a face mutation (confirming a face,
//! naming a cluster) keep the 500. EACCES only hides: a root the server may
//! not resolve reaches nothing, listing, meta and share token alike. And a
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

/// Restores a directory's permissions when dropped, so a failing assertion
/// never leaves an unremovable directory in the test root.
struct Locked(std::path::PathBuf);

impl Locked {
    fn new(dir: std::path::PathBuf) -> Self {
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o000)).expect("chmod");
        Self(dir)
    }
}

impl Drop for Locked {
    fn drop(&mut self) {
        std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755)).ok();
    }
}

#[test]
fn a_looping_share_root_is_skipped_in_listings_and_a_500_for_one_item() {
    runtime().block_on(async {
        let c = content().await;
        let r = make_user(&c.db, "ce_root_loop", "pw").await;
        c.share("docs/a.jpg", &[r.id], &[], false, None).await;
        c.share("photos/sub", &[r.id], &[], true, None).await;
        make_loop(&c, "photos/sub");
        let auth = bearer(&c.db, &r).await;
        let h = [("authorization", auth.as_str())];
        let photos = c.photos(&auth).await;
        assert_eq!(photos.keys().copied().collect::<Vec<_>>(), ["a"]);
        assert_eq!(c.face_keys(&auth).await, keys(&["a"]));
        // The cluster samples the reachable face, none of the broken root's.
        assert_eq!(c.cluster_keys(&auth).await, Some(keys(&["a"])));
        assert_eq!(c.meta_status(&auth, "a").await, StatusCode::OK);
        assert_eq!(
            c.meta_status(&auth, "c").await,
            StatusCode::INTERNAL_SERVER_ERROR
        );
        // Mutations through the broken writable root: a 500, never a
        // partial change.
        let body = Some(json!({ "contact_id": c.contact.id }));
        let uri = format!("/api/face/refs/{}/confirm", c.faces["c"]);
        let (s, text) = c.call("POST", &uri, &h, body).await;
        assert_eq!(s, StatusCode::INTERNAL_SERVER_ERROR, "{text}");
        let body = Some(json!({ "contact_id": c.contact.id, "revision": "any" }));
        let uri = format!("/api/face/clusters/{}/name", c.cluster);
        let (s, text) = c.call("POST", &uri, &h, body).await;
        assert_eq!(s, StatusCode::INTERNAL_SERVER_ERROR, "{text}");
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
        let token = c.token_share("photos/sub").await;
        let photos_dir = c.root.join("photos");
        let locked = Locked::new(photos_dir.clone());
        // Running as root, EACCES never happens: nothing to show.
        let privileged = std::fs::metadata(photos_dir.join("sub")).is_ok();
        if !privileged {
            let auth = bearer(&c.db, &r).await;
            let photos = c.photos(&auth).await;
            assert_eq!(photos.keys().copied().collect::<Vec<_>>(), ["a"]);
            assert_eq!(c.face_keys(&auth).await, keys(&["a"]));
            assert_eq!(c.meta_status(&auth, "c").await, StatusCode::FORBIDDEN);
            // A share token on that root is refused too, as a path the
            // share does not reach — not a server error.
            let h = [("x-share-token", token.as_str())];
            let (s, text) = c.call("GET", "/api/share/raw/c.jpg", &h, None).await;
            assert_eq!(s, StatusCode::BAD_REQUEST, "{text}");
        }
        drop(locked);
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
        let body = Some(json!({ "contact_id": c.contact.id }));
        let uri = format!("/api/face/refs/{}/confirm", c.faces["b"]);
        let (s, text) = c.call("POST", &uri, &h, body).await;
        assert_eq!(s, StatusCode::OK, "{text}");
        c.cleanup();
    });
}
