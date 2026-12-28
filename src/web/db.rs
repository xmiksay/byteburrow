//! Handler-side DB helpers: unique-name checks, insert/save mapped to
//! [`ApiError`], and existence checks for referenced ids.

use super::{ApiError, bad_request};
use sea_orm::DatabaseConnection;
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Unique-name validation (DRY-2)
// ---------------------------------------------------------------------------

use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};

/// Per-entity uniqueness checks. Each helper queries the right column and
/// returns `Ok(true)` if the name/path is already in use. Combine with the
/// [`conflict`] helper at call sites:
///
/// ```ignore
/// if user_name_taken(db, &payload.username).await? {
///     return Err(conflict(format!("Username '{}' already exists", payload.username)));
/// }
/// ```
pub async fn user_name_taken(db: &DatabaseConnection, name: &str) -> Result<bool, ApiError> {
    use crate::entity::user;
    Ok(user::Entity::find()
        .filter(user::Column::Username.eq(name))
        .one(db)
        .await?
        .is_some())
}

pub async fn group_name_taken(db: &DatabaseConnection, name: &str) -> Result<bool, ApiError> {
    use crate::entity::group;
    Ok(group::Entity::find()
        .filter(group::Column::Name.eq(name))
        .one(db)
        .await?
        .is_some())
}

pub async fn tag_name_taken(db: &DatabaseConnection, name: &str) -> Result<bool, ApiError> {
    use crate::entity::tag;
    Ok(tag::Entity::find()
        .filter(tag::Column::Name.eq(name))
        .one(db)
        .await?
        .is_some())
}

pub async fn storage_name_taken(db: &DatabaseConnection, name: &str) -> Result<bool, ApiError> {
    use crate::entity::storage;
    Ok(storage::Entity::find()
        .filter(storage::Column::Name.eq(name))
        .one(db)
        .await?
        .is_some())
}

pub async fn storage_path_taken(db: &DatabaseConnection, path: &str) -> Result<bool, ApiError> {
    use crate::entity::storage;
    Ok(storage::Entity::find()
        .filter(storage::Column::Path.eq(path))
        .one(db)
        .await?
        .is_some())
}

// ---------------------------------------------------------------------------
// Generic SeaORM persistence helpers (DRY-3)
// ---------------------------------------------------------------------------

use sea_orm::{ActiveModelBehavior, ActiveModelTrait, IntoActiveModel};

/// Insert an active model, mapping any DB error to [`ApiError`].
pub async fn insert_or_err<A, E>(am: A, db: &DatabaseConnection) -> Result<E::Model, ApiError>
where
    E: EntityTrait,
    A: ActiveModelTrait<Entity = E> + ActiveModelBehavior + Send + Sync + 'static,
    E::Model: IntoActiveModel<A>,
{
    Ok(am.insert(db).await?)
}

/// Save (update) an active model, mapping any DB error to [`ApiError`].
pub async fn save_or_err<A, E>(am: A, db: &DatabaseConnection) -> Result<E::Model, ApiError>
where
    E: EntityTrait,
    A: ActiveModelTrait<Entity = E> + ActiveModelBehavior + Send + Sync + 'static,
    E::Model: IntoActiveModel<A>,
{
    Ok(am.update(db).await?)
}

/// If `value` is `Some`, overwrite `*field` with it. Used to apply optional
/// `Option<T>` fields from update payloads without repeating `if let Some`.
pub fn apply_optional<T>(field: &mut T, value: Option<T>) {
    if let Some(v) = value {
        *field = v;
    }
}

/// Helper function to verify a user exists by ID
pub async fn require_user_exists(user_id: Uuid, db: &DatabaseConnection) -> Result<(), ApiError> {
    let exists = crate::auth::user_exists(user_id, db).await?;
    if !exists {
        return Err(bad_request(format!("User with id {user_id} not found")));
    }
    Ok(())
}

/// Helper function to verify a group exists by ID
pub async fn require_group_exists(group_id: Uuid, db: &DatabaseConnection) -> Result<(), ApiError> {
    let exists = crate::auth::group_exists(group_id, db).await?;
    if !exists {
        return Err(bad_request(format!("Group with id {group_id} not found")));
    }
    Ok(())
}

/// Helper function to verify a face contact exists by ID (#26).
pub async fn require_contact_exists(
    contact_id: Uuid,
    db: &DatabaseConnection,
) -> Result<(), ApiError> {
    use crate::entity::contact;
    use sea_orm::QueryFilter;

    let exists = contact::Entity::find()
        .filter(contact::Column::Id.eq(contact_id))
        .one(db)
        .await?
        .is_some();
    if !exists {
        return Err(bad_request(format!(
            "Contact with id {contact_id} not found"
        )));
    }
    Ok(())
}
