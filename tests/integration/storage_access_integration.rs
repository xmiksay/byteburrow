//! Integration tests for `byteburrow::web::require_storage_access` — the
//! authorization gate that guards the storage file-content endpoints against
//! IDOR (issue #4). Verifies a non-owner is denied while the owner, a
//! group member, and admins are granted.
//!
//! Shares the process-lifetime runtime/DB setup pattern with
//! `auth_integration.rs` (see that file for why a single runtime is reused).

use crate::common;
use common::{runtime, test_db};
use uuid::Uuid;

use byteburrow::auth::Auth;
use byteburrow::entity::{group, group_user, storage, user};
use byteburrow::web::{ApiError, accessible_storages, require_storage_access};
use sea_orm::{ActiveModelTrait, DatabaseConnection, EntityTrait, QueryFilter, QuerySelect, Set};
use std::sync::atomic::{AtomicU32, Ordering};

static COUNTER: AtomicU32 = AtomicU32::new(0);

/// Unique suffix so parallel tests don't collide on unique columns.
fn uniq() -> u32 {
    COUNTER.fetch_add(1, Ordering::Relaxed)
}

/// The ids `accessible_storages` lets through — the filter `GET
/// /api/storage` applies in SQL; `None` for an admin (no filter).
async fn accessible_storage_ids(auth: &Auth, db: &DatabaseConnection) -> Option<Vec<Uuid>> {
    let condition = accessible_storages(auth, db).await.expect("condition")?;
    let ids = storage::Entity::find()
        .select_only()
        .column(storage::Column::Id)
        .filter(condition)
        .into_tuple()
        .all(db)
        .await
        .expect("ids");
    Some(ids)
}

async fn make_user(db: &DatabaseConnection, tag: &str, admin: bool) -> user::Model {
    let name = format!("sa_{tag}_{}", uniq());
    user::ActiveModel {
        name: Set(name.clone()),
        description: Set(None),
        username: Set(name),
        password: Set(Auth::hash_password_sync("pw").expect("hash password")),
        enabled: Set(true),
        admin: Set(admin),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("insert user")
}

async fn make_group(db: &DatabaseConnection) -> group::Model {
    group::ActiveModel {
        name: Set(format!("sa_group_{}", uniq())),
        description: Set(None),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("insert group")
}

async fn make_storage(db: &DatabaseConnection, owner: Uuid, default_group: Uuid) -> storage::Model {
    storage::ActiveModel {
        name: Set(format!("sa_storage_{}", uniq())),
        description: Set(None),
        path: Set("/tmp".to_string()),
        default_user: Set(owner),
        default_group: Set(default_group),
        ignore_patterns: Set(String::new()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("insert storage")
}

#[test]
fn owner_is_granted_access() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "owner", false).await;
        let grp = make_group(db).await;
        let stor = make_storage(db, owner.id, grp.id).await;

        require_storage_access(&Auth::new(owner), &stor, db)
            .await
            .expect("owner must be allowed");
    });
}

#[test]
fn non_owner_is_denied_access() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "owner", false).await;
        let stranger = make_user(db, "stranger", false).await;
        let grp = make_group(db).await;
        let stor = make_storage(db, owner.id, grp.id).await;

        let err = require_storage_access(&Auth::new(stranger), &stor, db)
            .await
            .expect_err("non-owner must be denied");
        assert!(matches!(err, ApiError::Forbidden { .. }), "got {err:?}");
    });
}

#[test]
fn group_member_is_granted_access() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "owner", false).await;
        let member = make_user(db, "member", false).await;
        let grp = make_group(db).await;
        let stor = make_storage(db, owner.id, grp.id).await;

        group_user::ActiveModel {
            user_id: Set(member.id),
            group_id: Set(grp.id),
            admin: Set(false),
            ..Default::default()
        }
        .insert(db)
        .await
        .expect("insert group membership");

        require_storage_access(&Auth::new(member), &stor, db)
            .await
            .expect("group member must be allowed");
    });
}

#[test]
fn admin_is_granted_access() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "owner", false).await;
        let admin = make_user(db, "admin", true).await;
        let grp = make_group(db).await;
        let stor = make_storage(db, owner.id, grp.id).await;

        require_storage_access(&Auth::new(admin), &stor, db)
            .await
            .expect("admin must be allowed");
    });
}

/// A share of `path` in `stor` to the groups `groups` (no users), expiring
/// at `expires_at`.
async fn share_to_groups(
    db: &DatabaseConnection,
    stor: &storage::Model,
    path: &str,
    groups: Vec<Uuid>,
    expires_at: Option<chrono::DateTime<chrono::Utc>>,
) {
    let e = common::dir_entry(db, stor, path).await;
    byteburrow::entity::shared::ActiveModel {
        path_id: Set(e.id),
        owner_id: Set(stor.default_user),
        token: Set(None),
        can_write: Set(false),
        user_ids: Set(vec![]),
        group_ids: Set(groups),
        expires_at: Set(expires_at),
        created_at: Set(chrono::Utc::now()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("insert group share");
}

/// The `group_ids &&` branch of the share check: a share to one of the
/// caller's groups grants access, one to another group or an expired one
/// does not.
#[test]
fn a_share_to_a_group_of_the_user_grants_access() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "owner", false).await;
        let member = make_user(db, "gshare", false).await;
        let shared_grp = make_group(db).await;
        let other_grp = make_group(db).await;
        common::content::add_to_group(db, &member, shared_grp.id).await;
        let stor = make_storage(db, owner.id, make_group(db).await.id).await;
        let other = make_storage(db, owner.id, make_group(db).await.id).await;
        let expired = make_storage(db, owner.id, make_group(db).await.id).await;
        share_to_groups(db, &stor, "album", vec![other_grp.id, shared_grp.id], None).await;
        share_to_groups(db, &other, "album", vec![other_grp.id], None).await;
        let past = chrono::Utc::now() - chrono::Duration::hours(1);
        share_to_groups(db, &expired, "album", vec![shared_grp.id], Some(past)).await;

        let auth = Auth::new(member);
        require_storage_access(&auth, &stor, db)
            .await
            .expect("a share to the member's group grants access");
        for denied in [&other, &expired] {
            let err = require_storage_access(&auth, denied, db)
                .await
                .expect_err("another group's or an expired share grants nothing");
            assert!(matches!(err, ApiError::Forbidden { .. }), "got {err:?}");
        }
        let ids = accessible_storage_ids(&auth, db).await.expect("not admin");
        assert!(ids.contains(&stor.id));
        assert!(!ids.contains(&other.id) && !ids.contains(&expired.id));
    });
}

/// The `accessible_storages` filter (one query for every storage) agrees with
/// `require_storage_access` storage by storage: owned, default-group and
/// shared (by user and by group) storages, nothing else; admins get `None`.
#[test]
fn accessible_storages_matches_the_per_storage_check() {
    runtime().block_on(async {
        let db = test_db().await;
        let me = make_user(db, "acc_me", false).await;
        let owner = make_user(db, "acc_owner", false).await;
        let my_grp = make_group(db).await;
        common::content::add_to_group(db, &me, my_grp.id).await;
        let owned = make_storage(db, me.id, make_group(db).await.id).await;
        let by_group = make_storage(db, owner.id, my_grp.id).await;
        let by_user = make_storage(db, owner.id, make_group(db).await.id).await;
        let by_group_share = make_storage(db, owner.id, make_group(db).await.id).await;
        let foreign = make_storage(db, owner.id, make_group(db).await.id).await;
        common::share_dir(db, &by_user, "docs", &me, false).await;
        share_to_groups(db, &by_group_share, "docs", vec![my_grp.id], None).await;

        let auth = Auth::new(me);
        let ids = accessible_storage_ids(&auth, db).await.expect("not admin");
        for stor in [&owned, &by_group, &by_user, &by_group_share, &foreign] {
            let allowed = require_storage_access(&auth, stor, db).await.is_ok();
            assert_eq!(ids.contains(&stor.id), allowed, "{}", stor.name);
        }
        assert!(!ids.contains(&foreign.id));
        assert_eq!(ids.iter().filter(|id| **id == by_user.id).count(), 1);

        let admin = Auth::new(make_user(db, "acc_admin", true).await);
        assert_eq!(accessible_storage_ids(&admin, db).await, None);
    });
}
