use sea_orm::entity::prelude::*;

/// Not `Serialize` and no derived `Debug`: the password hash must never reach
/// a response or a log — API responses go through DTOs (`UserResponse`).
#[derive(Clone, PartialEq, DeriveEntityModel, Eq)]
#[sea_orm(table_name = "user")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub name: String,
    pub description: Option<String>,
    pub username: String,
    pub password: String,
    pub enabled: bool,
    pub admin: bool,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl Related<super::group::Entity> for Entity {
    fn to() -> RelationDef {
        super::group_user::Relation::Group.def()
    }

    fn via() -> Option<RelationDef> {
        Some(super::group_user::Relation::User.def().rev())
    }
}

super::uuid_pk_behavior!();

impl std::fmt::Debug for Model {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Model")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("description", &self.description)
            .field("username", &self.username)
            .field("password", &"[REDACTED]")
            .field("enabled", &self.enabled)
            .field("admin", &self.admin)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_redacts_password_hash() {
        let user = Model {
            id: Uuid::from_u128(1),
            name: "n".into(),
            description: None,
            username: "u".into(),
            password: "$argon2id$secret-hash".into(),
            enabled: true,
            admin: false,
        };
        let debug = format!("{user:?}");
        assert!(!debug.contains("secret-hash"), "{debug}");
        assert!(debug.contains("[REDACTED]"));
    }
}
