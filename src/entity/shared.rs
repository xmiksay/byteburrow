use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Eq, Serialize, Deserialize)]
#[sea_orm(table_name = "shared")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = true)]
    pub id: i32,
    pub path_id: i32,
    /// User who created this share (issue #32 / G1). Authoritative record of
    /// "my shares" ownership, independent of the backing entry's ownership.
    pub owner_id: i32,
    /// Public-link token: identifies the share (a capability link), stored
    /// plain so the owner can read the link back (ADR 0016).
    #[sea_orm(unique)]
    pub token: Option<String>,
    pub can_write: bool,
    pub user_ids: Vec<i32>,
    pub group_ids: Vec<i32>,
    pub expires_at: Option<DateTime>,
    pub created_at: DateTime,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::entry::Entity",
        from = "Column::PathId",
        to = "super::entry::Column::Id"
    )]
    Path,
    #[sea_orm(
        belongs_to = "super::user::Entity",
        from = "Column::OwnerId",
        to = "super::user::Column::Id"
    )]
    Owner,
}

impl Related<super::entry::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Path.def()
    }
}

impl Related<super::user::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Owner.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}

impl Model {
    /// The share has an expiry and it is not after `now` (UTC): it grants
    /// nothing any more — not to its token, nor to its recipients.
    pub fn is_expired(&self, now: DateTime) -> bool {
        self.expires_at.is_some_and(|t| t <= now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expiry_is_checked_against_now() {
        let now = chrono::Utc::now().naive_utc();
        let share = |expires_at| Model {
            id: 1,
            path_id: 1,
            owner_id: 1,
            token: None,
            can_write: false,
            user_ids: vec![],
            group_ids: vec![],
            expires_at,
            created_at: now,
        };
        assert!(!share(None).is_expired(now));
        assert!(!share(Some(now + chrono::Duration::seconds(1))).is_expired(now));
        assert!(share(Some(now)).is_expired(now));
        assert!(share(Some(now - chrono::Duration::days(1))).is_expired(now));
    }
}
