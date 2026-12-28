use sea_orm::entity::prelude::*;

/// A named per-device app password (ADR 0014). Only the keyed hash of the
/// token is stored. Not `Serialize` and no derived `Debug`: the hash never
/// reaches a response or a log — API responses go through DTOs.
#[derive(Clone, PartialEq, DeriveEntityModel, Eq)]
#[sea_orm(table_name = "app_password")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub user_id: Uuid,
    pub name: String,
    #[sea_orm(unique)]
    pub token_hash: String,
    pub created_at: DateTimeUtc,
    pub last_used_at: Option<DateTimeUtc>,
}

impl std::fmt::Debug for Model {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("app_password::Model")
            .field("id", &self.id)
            .field("user_id", &self.user_id)
            .field("name", &self.name)
            .field("token_hash", &"[REDACTED]")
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
}

impl Related<super::user::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::User.def()
    }
}

super::uuid_pk_behavior!();

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_redacts_token_hash() {
        let m = Model {
            id: Uuid::from_u128(1),
            user_id: Uuid::from_u128(2),
            name: "phone".into(),
            token_hash: "deadbeefsecret".into(),
            created_at: chrono::Utc::now(),
            last_used_at: None,
        };
        let out = format!("{m:?}");
        assert!(!out.contains("deadbeefsecret"));
        assert!(out.contains("phone"));
    }
}
