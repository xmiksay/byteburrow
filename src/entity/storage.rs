use sea_orm::entity::prelude::*;

/// Not `Serialize`: responses go through `StorageResponse`.
#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Eq)]
#[sea_orm(table_name = "storage")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub name: String,
    pub description: Option<String>,
    pub path: String,
    pub default_user: Uuid,
    pub default_group: Uuid,
    pub ignore_patterns: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::user::Entity",
        from = "Column::DefaultUser",
        to = "super::user::Column::Id"
    )]
    DefaultUser,
    #[sea_orm(
        belongs_to = "super::group::Entity",
        from = "Column::DefaultGroup",
        to = "super::group::Column::Id"
    )]
    DefaultGroup,
    #[sea_orm(has_many = "super::entry::Entity")]
    Path,
}

impl Related<super::entry::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Path.def()
    }
}

super::uuid_pk_behavior!();
