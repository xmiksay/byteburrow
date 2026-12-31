//! A share grants only its subtree for content reached by hash too (#109):
//! photos, faces and meta (thumbnails are public by hash, #119). Owners, default-group members and
//! admins keep the whole storage; a recipient sees only what lies under an
//! unexpired share root (a symlink in the share pointing out of it does not
//! count; `%`/`_` in a root are literal). Contact face counts follow the
//! same rule (also in a rename's answer); a share root gone from disk
//! reaches nothing (not a 500).

use crate::common;

use axum::http::StatusCode;
use byteburrow::entity::user;
use common::content::{ALL, add_to_group, content, keys};
use common::*;
use sea_orm::{ActiveModelTrait, Set};

#[test]
fn a_shared_file_shows_only_its_photo_and_face() {
    runtime().block_on(async {
        let c = content().await;
        let r = make_user(&c.db, "cs_file", "pw").await;
        c.share("docs/a.jpg", &[r.id], &[], false, None).await;
        let auth = bearer(&c.db, &r).await;

        let photos = c.photos(&auth).await;
        assert_eq!(photos.keys().copied().collect::<Vec<_>>(), ["a"]);
        assert_eq!(photos["a"], "docs/a.jpg");
        assert_eq!(c.face_keys(&auth).await, keys(&["a"]));
        assert_eq!(c.meta_status(&auth, "a").await, StatusCode::OK);
        for key in ["b", "dup", "secret"] {
            assert_eq!(c.meta_status(&auth, key).await, StatusCode::FORBIDDEN);
        }
        c.cleanup();
    });
}

#[test]
fn a_shared_folder_shows_its_subtree_and_a_duplicate_through_the_inside_copy() {
    runtime().block_on(async {
        let c = content().await;
        let photos_r = make_user(&c.db, "cs_photos", "pw").await;
        let docs_r = make_user(&c.db, "cs_docs", "pw").await;
        c.share("photos", &[photos_r.id], &[], false, None).await;
        c.share("docs", &[docs_r.id], &[], false, None).await;

        let auth = bearer(&c.db, &photos_r).await;
        assert_eq!(c.face_keys(&auth).await, keys(&["b", "c"]));
        assert_eq!(
            c.photos(&auth)
                .await
                .keys()
                .copied()
                .collect::<std::collections::BTreeSet<_>>(),
            keys(&["b", "c"])
        );

        // `dup` also lives in private/: shown at its path inside the share.
        // `docs/link.jpg` resolves to private/secret.jpg: not reached.
        let auth = bearer(&c.db, &docs_r).await;
        let photos = c.photos(&auth).await;
        assert_eq!(photos.len(), 2, "{photos:?}");
        assert_eq!(photos["dup"], "docs/dup.jpg");
        assert_eq!(photos["a"], "docs/a.jpg");
        assert_eq!(c.face_keys(&auth).await, keys(&["a", "dup"]));
        assert_eq!(c.meta_status(&auth, "dup").await, StatusCode::OK);
        assert_eq!(c.meta_status(&auth, "secret").await, StatusCode::FORBIDDEN);
        c.cleanup();
    });
}

#[test]
fn an_expired_share_shows_nothing() {
    runtime().block_on(async {
        let c = content().await;
        let r = make_user(&c.db, "cs_expired", "pw").await;
        let past = chrono::Utc::now() - chrono::Duration::hours(1);
        c.share("docs", &[r.id], &[], true, Some(past)).await;
        let auth = bearer(&c.db, &r).await;
        assert!(c.photos(&auth).await.is_empty());
        assert!(c.face_keys(&auth).await.is_empty());
        assert_eq!(c.meta_status(&auth, "a").await, StatusCode::FORBIDDEN);
        c.cleanup();
    });
}

#[test]
fn a_group_share_reaches_its_members() {
    runtime().block_on(async {
        let c = content().await;
        let member = make_user(&c.db, "cs_member", "pw").await;
        let outsider = make_user(&c.db, "cs_outsider", "pw").await;
        let grp = make_group(&c.db).await;
        add_to_group(&c.db, &member, grp.id).await;
        c.share("photos/sub", &[], &[grp.id], false, None).await;

        let auth = bearer(&c.db, &member).await;
        assert_eq!(c.face_keys(&auth).await, keys(&["c"]));
        assert_eq!(c.photos(&auth).await.len(), 1);
        let auth = bearer(&c.db, &outsider).await;
        assert!(c.face_keys(&auth).await.is_empty());
        assert!(c.photos(&auth).await.is_empty());
        c.cleanup();
    });
}

#[test]
fn like_wildcards_in_a_share_root_match_only_themselves() {
    runtime().block_on(async {
        let c = content().await;
        let r = make_user(&c.db, "cs_like", "pw").await;
        c.share("p%_", &[r.id], &[], false, None).await;
        let auth = bearer(&c.db, &r).await;
        // `p%_/%` unescaped would also match pXY/e.jpg.
        assert_eq!(c.face_keys(&auth).await, keys(&["d"]));
        assert_eq!(c.photos(&auth).await["d"], "p%_/d.jpg");
        assert_eq!(c.meta_status(&auth, "e").await, StatusCode::FORBIDDEN);
        c.cleanup();
    });
}

#[test]
fn owner_and_default_group_member_keep_the_whole_storage() {
    runtime().block_on(async {
        let c = content().await;
        let member = make_user(&c.db, "cs_storage_member", "pw").await;
        add_to_group(&c.db, &member, c.stor.default_group).await;
        // A share inside a storage the caller reaches whole changes nothing.
        c.share("docs", &[member.id], &[], false, None).await;
        for user in [c.owner.clone(), member] {
            let auth = bearer(&c.db, &user).await;
            assert_eq!(c.face_keys(&auth).await, keys(&ALL));
            let photos = c.photos(&auth).await;
            assert_eq!(photos.len(), ALL.len(), "{photos:?}");
            assert_eq!(c.meta_status(&auth, "secret").await, StatusCode::OK);
        }
        c.cleanup();
    });
}

#[test]
fn contact_face_counts_cover_only_faces_the_caller_sees() {
    runtime().block_on(async {
        let c = content().await;
        let r = make_user(&c.db, "cs_counts", "pw").await;
        c.share("photos", &[r.id], &[], false, None).await;
        let counts = |auth: String| {
            let c = &c;
            async move {
                let (s, body) = c.get(&auth, "/api/face/contacts").await;
                assert_eq!(s, StatusCode::OK, "{body}");
                let v: serde_json::Value = serde_json::from_str(&body).expect("json");
                let me = v
                    .as_array()
                    .expect("array")
                    .iter()
                    .find(|x| x["id"] == c.contact.id.to_string())
                    .cloned()
                    .expect("global contact list");
                (me["total_faces"].as_i64(), me["confirmed_faces"].as_i64())
            }
        };
        // b and c under photos/.
        assert_eq!(counts(bearer(&c.db, &r).await).await, (Some(2), Some(0)));
        let stranger = make_user(&c.db, "cs_counts_none", "pw").await;
        assert_eq!(
            counts(bearer(&c.db, &stranger).await).await,
            (Some(0), Some(0))
        );
        let owner = bearer(&c.db, &c.owner).await;
        let all = i64::try_from(ALL.len()).expect("small");
        assert_eq!(counts(owner).await, (Some(all), Some(0)));
        c.cleanup();
    });
}

#[test]
fn a_share_root_gone_from_disk_reaches_nothing() {
    runtime().block_on(async {
        let c = content().await;
        let r = make_user(&c.db, "cs_gone", "pw").await;
        c.share("photos", &[r.id], &[], false, None).await;
        c.share("docs/a.jpg", &[r.id], &[], false, None).await;
        std::fs::remove_dir_all(c.root.join("photos")).expect("rm photos");
        let auth = bearer(&c.db, &r).await;
        let photos = c.photos(&auth).await;
        assert_eq!(photos.keys().copied().collect::<Vec<_>>(), ["a"]);
        assert_eq!(c.face_keys(&auth).await, keys(&["a"]));
        assert_eq!(c.meta_status(&auth, "b").await, StatusCode::FORBIDDEN);
        assert_eq!(c.meta_status(&auth, "a").await, StatusCode::OK);
        c.cleanup();
    });
}

#[test]
fn renaming_a_contact_returns_its_real_face_counts() {
    runtime().block_on(async {
        let c = content().await;
        let admin = make_user(&c.db, "cs_rename_admin", "pw").await;
        let mut active: user::ActiveModel = admin.into();
        active.admin = Set(true);
        let admin = active.update(&c.db).await.expect("make admin");
        let auth = bearer(&c.db, &admin).await;
        let uri = format!("/api/face/contacts/{}", c.contact.id);
        let name = format!("{} renamed", c.contact.name);
        let (s, body) = c
            .call(
                "PUT",
                &uri,
                &[("authorization", auth.as_str())],
                Some(serde_json::json!({ "name": name })),
            )
            .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        let v: serde_json::Value = serde_json::from_str(&body).expect("json");
        assert_eq!(v["name"], name);
        let all = i64::try_from(ALL.len()).expect("small");
        assert_eq!(v["total_faces"].as_i64(), Some(all));
        assert_eq!(v["confirmed_faces"].as_i64(), Some(0));
        c.cleanup();
    });
}
