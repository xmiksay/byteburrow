//! Authorization helpers: admin, storage, storage-path and entry-owner checks.

use super::{ApiError, access, app_password, content, forbidden, safe_path};
use crate::auth::Auth;
use sea_orm::DatabaseConnection;
use uuid::Uuid;

/// Admin only, and never through an app password (ADR 0014): an admin
/// endpoint could otherwise persist a stolen device token's access.
pub fn require_admin(auth: &Auth) -> Result<(), ApiError> {
    app_password::require_session(auth)?;
    auth.user
        .admin
        .then_some(())
        .ok_or_else(|| forbidden("Admin access required"))
}

/// Load all group ids the given user belongs to.
pub async fn user_group_ids(db: &DatabaseConnection, user_id: Uuid) -> Result<Vec<Uuid>, ApiError> {
    use crate::entity::group_user;
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};

    Ok(group_user::Entity::find()
        .filter(group_user::Column::UserId.eq(user_id))
        .all(db)
        .await?
        .into_iter()
        .map(|gu| gu.group_id)
        .collect())
}

/// Authorization check for accessing a storage.
///
/// A user may access a storage if any of the following holds:
/// - they are an admin;
/// - they are the storage's default owner (`storage.default_user`);
/// - they are a member of the storage's default group (`storage.default_group`);
/// - there is a share (in the `shared` table) whose `user_ids` contains the user
///   or whose `group_ids` intersects the user's groups, referencing any entry
///   within this storage.
///
/// This only establishes that the user has *some* connection to the storage
/// (e.g. for metadata/listing purposes) — a share only entitles its holder to
/// the shared entry's own subtree, not the whole storage. Handlers that serve
/// or mutate content at a specific path must use [`require_storage_path_access`]
/// or [`require_storage_path_write_access`] instead, which enforce that
/// scoping.
///
/// Use this on every storage file/entry handler to prevent IDOR. Returns `Ok`
/// on success; returns [`ApiError::Forbidden`] on denial.
///
/// The overall share-access model (share ⇒ shared entry's subtree, with this
/// function's storage-metadata visibility as the deliberate exception) is
/// recorded in ADR 0005 (`docs/adr/0005-share-access-scope.md`).
pub async fn require_storage_access(
    auth: &Auth,
    storage: &crate::entity::storage::Model,
    db: &DatabaseConnection,
) -> Result<(), ApiError> {
    // Admins can access everything.
    if auth.user.admin {
        return Ok(());
    }
    let user_id = auth.user.id;

    // Direct ownership.
    if is_owner(storage, user_id) {
        return Ok(());
    }

    // The user's group memberships — loaded ONCE and reused for both the
    // storage-default-group check and the share-recipient check.
    let groups = user_group_ids(db, user_id).await?;

    // Membership in the storage's default group.
    if groups.contains(&storage.default_group) {
        return Ok(());
    }

    // Shares referencing any entry in this storage.
    if has_share_for_storage(db, storage.id, user_id, &groups).await? {
        return Ok(());
    }

    Err(forbidden("Access denied to this storage"))
}

/// The storages the caller can access, as a filter on `storage` — the same
/// rule as [`require_storage_access`] for every storage at once: `None` for
/// an admin (all of them), else owned / default-group storages or one in
/// the `SELECT DISTINCT entry.storage_id` over the received shares joined
/// to their entries. Lets a listing filter, count and paginate in SQL.
pub async fn accessible_storages(
    auth: &Auth,
    db: &DatabaseConnection,
) -> Result<Option<sea_orm::sea_query::Condition>, ApiError> {
    use crate::entity::{entry, storage};
    use sea_orm::sea_query::Condition;
    use sea_orm::{ColumnTrait, QuerySelect, QueryTrait};

    if auth.user.admin {
        return Ok(None);
    }
    let user_id = auth.user.id;
    let groups = user_group_ids(db, user_id).await?;
    let shared = access::received_shares(user_id, &groups)
        .select_only()
        .column(entry::Column::StorageId)
        .distinct()
        .into_query();
    Ok(Some(
        Condition::any()
            .add(access::whole_storages(user_id, &groups))
            .add(storage::Column::Id.in_subquery(shared)),
    ))
}

/// The ids of the storages the caller can access ([`accessible_storages`]):
/// `None` for an admin (all of them), else the ids, in one query whatever
/// the number of storages.
pub async fn accessible_storage_ids(
    auth: &Auth,
    db: &DatabaseConnection,
) -> Result<Option<Vec<Uuid>>, ApiError> {
    use crate::entity::storage;
    use sea_orm::{EntityTrait, QueryFilter, QuerySelect};

    let Some(condition) = accessible_storages(auth, db).await? else {
        return Ok(None);
    };
    let ids = storage::Entity::find()
        .select_only()
        .column(storage::Column::Id)
        .filter(condition)
        .into_tuple()
        .all(db)
        .await?;
    Ok(Some(ids))
}

/// The user is the storage's default owner.
fn is_owner(storage: &crate::entity::storage::Model, user_id: Uuid) -> bool {
    storage.default_user == user_id
}

/// There is an unexpired share in this storage the user receives
/// ([`access::received_shares`]). One query joining each share to its entry,
/// so no list of the storage's entry ids is bound (that overflowed Postgres'
/// 65535 bind parameters).
async fn has_share_for_storage(
    db: &DatabaseConnection,
    storage_id: Uuid,
    user_id: Uuid,
    groups: &[Uuid],
) -> Result<bool, ApiError> {
    use crate::entity::entry;
    use sea_orm::{ColumnTrait, QueryFilter};

    let found = access::received_shares(user_id, groups)
        .filter(entry::Column::StorageId.eq(storage_id))
        .one(db)
        .await?;
    Ok(found.is_some())
}

pub use crate::storage::PathAccess;

/// Authorization check for accessing a specific path within a storage
/// (read: browsing/downloading). Unlike [`require_storage_access`], a
/// share only grants access to the shared entry's own subtree, not the
/// whole storage.
pub async fn require_storage_path_access(
    auth: &Auth,
    storage: &crate::entity::storage::Model,
    path: &str,
    db: &DatabaseConnection,
) -> Result<(), ApiError> {
    storage_path_access(auth, storage, path, false, db)
        .await
        .map(drop)
}

/// Authorization check for mutating a specific path within a storage
/// (create/rename/remove/update content). Same subtree scoping as
/// [`require_storage_path_access`], plus the share must have `can_write`.
pub async fn require_storage_path_write_access(
    auth: &Auth,
    storage: &crate::entity::storage::Model,
    path: &str,
    db: &DatabaseConnection,
) -> Result<(), ApiError> {
    storage_path_access(auth, storage, path, true, db)
        .await
        .map(drop)
}

/// Authorize `path` for reading (or writing, `require_write`) and say how
/// the caller reaches it. Access that comes only from a share is confined
/// like a share token's (ADR 0016): the path must *resolve* inside the share
/// root, so a symlink in the share does not widen it.
pub async fn storage_path_access(
    auth: &Auth,
    storage: &crate::entity::storage::Model,
    path: &str,
    require_write: bool,
    db: &DatabaseConnection,
) -> Result<PathAccess, ApiError> {
    // Defense in depth: the routers already reject these at the boundary
    // (`safe_path::reject_unsafe_paths`); body-borne paths land here too.
    safe_path::validate(path)?;
    // Admins can access everything.
    if auth.user.admin {
        return Ok(PathAccess::Storage);
    }
    let user_id = auth.user.id;

    // Direct ownership and default-group membership grant full read/write
    // access to the whole storage, regardless of shares.
    if is_owner(storage, user_id) {
        return Ok(PathAccess::Storage);
    }
    let groups = user_group_ids(db, user_id).await?;
    if groups.contains(&storage.default_group) {
        return Ok(PathAccess::Storage);
    }

    let prefixes = Some(path_prefixes(path));
    let roots = share_roots(db, storage.id, prefixes, user_id, &groups, require_write).await?;
    let wrapper = crate::storage::Storage::new(storage.clone());
    for root in roots {
        match wrapper.resolves_within(&root, path).await {
            Ok(true) => return Ok(PathAccess::Share(root)),
            Ok(false) => {}
            Err(e) => return Err(content::read_err(e)),
        }
    }

    Err(forbidden("Access denied to this path"))
}

/// The ordered list of ancestor paths of `path`, from the storage root
/// (`""`) down to `path` itself, e.g. `"a/b/c"` -> `["", "a", "a/b", "a/b/c"]`.
fn path_prefixes(path: &str) -> Vec<String> {
    let normalized = path.trim_matches('/');
    let mut prefixes = vec![String::new()];
    let mut acc = String::new();
    for segment in normalized.split('/').filter(|s| !s.is_empty()) {
        if !acc.is_empty() {
            acc.push('/');
        }
        acc.push_str(segment);
        prefixes.push(acc.clone());
    }
    prefixes
}

/// Where the caller may write in `storage`: everywhere (`None`: admin,
/// owner, default-group member) or only under these writable share roots
/// (`Some`, possibly empty). One lookup for a whole listing; a path below a
/// root still needs [`storage_path_access`] for the symlink confinement.
pub async fn write_roots(
    auth: &Auth,
    storage: &crate::entity::storage::Model,
    db: &DatabaseConnection,
) -> Result<Option<Vec<String>>, ApiError> {
    if auth.user.admin || is_owner(storage, auth.user.id) {
        return Ok(None);
    }
    let groups = user_group_ids(db, auth.user.id).await?;
    if groups.contains(&storage.default_group) {
        return Ok(None);
    }
    share_roots(db, storage.id, None, auth.user.id, &groups, true)
        .await
        .map(Some)
}

/// Storage paths (outermost first) of the shares the user receives
/// ([`access::received_shares`]) in the storage — only those at one of
/// `paths` when given. When `require_write` is set, only shares with
/// `can_write` count.
async fn share_roots(
    db: &DatabaseConnection,
    storage_id: Uuid,
    paths: Option<Vec<String>>,
    user_id: Uuid,
    groups: &[Uuid],
    require_write: bool,
) -> Result<Vec<String>, ApiError> {
    use crate::entity::{entry, shared};
    use sea_orm::{ColumnTrait, QueryFilter, QuerySelect};

    let mut find =
        access::received_shares(user_id, groups).filter(entry::Column::StorageId.eq(storage_id));
    if let Some(paths) = paths {
        find = find.filter(entry::Column::Path.is_in(paths));
    }
    if require_write {
        find = find.filter(shared::Column::CanWrite.eq(true));
    }
    let paths: Vec<String> = find
        .select_only()
        .column(entry::Column::Path)
        .into_tuple()
        .all(db)
        .await?;
    let mut roots: Vec<String> = paths
        .iter()
        .map(|p| p.trim_matches('/').to_string())
        .collect();
    roots.sort_by_key(String::len);
    roots.dedup();
    Ok(roots)
}

/// Authorization check for managing shares (list/create/update/delete) on an entry.
///
/// A user may manage shares on an entry if any of the following holds:
/// - they are an admin;
/// - they are the entry's owner (`entry.user_id`);
/// - they are a member of the entry's owning group (`entry.group_id`).
///
/// This is deliberately stricter than [`require_storage_access`]: merely having
/// a share of the entry (i.e. being a recipient) does not grant the right to
/// manage that entry's shares.
pub async fn require_entry_owner(
    auth: &Auth,
    entry: &crate::entity::entry::Model,
    db: &DatabaseConnection,
) -> Result<(), ApiError> {
    if auth.user.admin {
        return Ok(());
    }
    let user_id = auth.user.id;

    if entry.user_id == user_id {
        return Ok(());
    }

    let groups = user_group_ids(db, user_id).await?;
    if groups.contains(&entry.group_id) {
        return Ok(());
    }

    Err(forbidden("Access denied to this entry's shares"))
}
