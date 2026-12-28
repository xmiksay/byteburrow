use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Eq, Serialize, Deserialize)]
#[sea_orm(table_name = "shared")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub path_id: Uuid,
    /// User who created this share (issue #32 / G1). Authoritative record of
    /// "my shares" ownership, independent of the backing entry's ownership.
    pub owner_id: Uuid,
    /// Public-link token: identifies the share (a capability link), stored
    /// plain so the owner can read the link back (ADR 0016).
    #[sea_orm(unique)]
    pub token: Option<String>,
    pub can_write: bool,
    pub user_ids: Vec<Uuid>,
    pub group_ids: Vec<Uuid>,
    pub expires_at: Option<DateTimeUtc>,
    pub created_at: DateTimeUtc,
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

super::uuid_pk_behavior!();

impl Model {
    /// The share has an expiry and it is not after `now` (UTC): it grants
    /// nothing any more — not to its token, nor to its recipients.
    pub fn is_expired(&self, now: DateTimeUtc) -> bool {
        self.expires_at.is_some_and(|t| t <= now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expiry_is_checked_against_now() {
        let now = chrono::Utc::now();
        let share = |expires_at| Model {
            id: Uuid::from_u128(1),
            path_id: Uuid::from_u128(1),
            owner_id: Uuid::from_u128(1),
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
