use sea_orm::entity::prelude::*;

/// An FTP drop (ADR 0018, #96): an upload-only credential of its owner bound
/// to one folder of one storage. `name` is also the FTP username; only the
/// keyed hash of the password is stored. A separate kind from app passwords:
/// nothing but the FTP server accepts it. Not `Serialize` and no derived
/// `Debug`: the hash never reaches a response or a log.
#[derive(Clone, PartialEq, DeriveEntityModel, Eq)]
#[sea_orm(table_name = "ftp_drop")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub user_id: Uuid,
    pub storage_id: Uuid,
    /// Normalized storage path of the folder (`""` = the storage root).
    pub folder: String,
    #[sea_orm(unique)]
    pub name: String,
    #[sea_orm(unique)]
    pub password_hash: String,
    pub created_at: DateTimeUtc,
    pub last_used_at: Option<DateTimeUtc>,
}

impl std::fmt::Debug for Model {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ftp_drop::Model")
            .field("id", &self.id)
            .field("user_id", &self.user_id)
            .field("storage_id", &self.storage_id)
            .field("folder", &self.folder)
            .field("name", &self.name)
            .field("password_hash", &"[REDACTED]")
            .field("created_at", &self.created_at)
            .field("last_used_at", &self.last_used_at)
            .finish()
    }
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::user::Entity",
        from = "Column::UserId",
        to = "super::user::Column::Id"
    )]
    User,
    #[sea_orm(
        belongs_to = "super::storage::Entity",
        from = "Column::StorageId",
        to = "super::storage::Column::Id"
    )]
    Storage,
}

impl Related<super::user::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::User.def()
    }
}

impl Related<super::storage::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Storage.def()
    }
}

super::uuid_pk_behavior!();

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_redacts_password_hash() {
        let m = Model {
            id: Uuid::from_u128(1),
            user_id: Uuid::from_u128(2),
            storage_id: Uuid::from_u128(3),
            folder: "scans".into(),
            name: "printer".into(),
            password_hash: "deadbeefsecret".into(),
            created_at: chrono::Utc::now(),
            last_used_at: None,
        };
        let out = format!("{m:?}");
        assert!(!out.contains("deadbeefsecret"));
        assert!(out.contains("printer"));
    }
}
