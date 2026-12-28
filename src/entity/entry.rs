use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

/// Entry type enum - File, Directory, or Symlink
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    EnumIter,
    DeriveActiveEnum,
    Serialize,
    Deserialize,
    utoipa::ToSchema,
)]
#[sea_orm(rs_type = "String", db_type = "Enum", enum_name = "entry_type_enum")]
pub enum EntryType {
    #[sea_orm(string_value = "file")]
    File,
    #[sea_orm(string_value = "directory")]
    Directory,
    #[sea_orm(string_value = "symlink")]
    Symlink,
}

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Eq, Serialize, Deserialize)]
#[sea_orm(table_name = "entry")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub storage_id: Uuid,
    pub user_id: Uuid,
    pub group_id: Uuid,
    pub parent_id: Option<Uuid>,
    pub path: String,
    pub hash: Option<Vec<u8>>,
    pub entry_type: EntryType,
    pub notify: bool,
    pub size: i64,
    pub modified_at: DateTimeUtc,
    pub created_at: DateTimeUtc,
    /// A file's detected content type (`storage::detect`, at write time:
    /// put, copy, re-hash); `NULL` for a directory or a file whose bytes
    /// were never read. Only `detect` writes it; readers' name-only hint
    /// (`storage::display_type`) is never stored here.
    pub content_type: Option<String>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::storage::Entity",
        from = "Column::StorageId",
        to = "super::storage::Column::Id"
    )]
    Storage,
    #[sea_orm(
        belongs_to = "super::user::Entity",
        from = "Column::UserId",
        to = "super::user::Column::Id"
    )]
    User,
    #[sea_orm(
        belongs_to = "super::group::Entity",
        from = "Column::GroupId",
        to = "super::group::Column::Id"
    )]
    Group,
    #[sea_orm(belongs_to = "Entity", from = "Column::ParentId", to = "Column::Id")]
    Parent,
}

impl Related<super::storage::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Storage.def()
    }
}

impl Related<super::user::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::User.def()
    }
}

impl Related<super::group::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Group.def()
    }
}

super::uuid_pk_behavior!();

impl Model {
    pub fn is_directory(&self) -> bool {
        self.entry_type == EntryType::Directory
    }

    pub fn is_file(&self) -> bool {
        self.entry_type == EntryType::File
    }

    pub fn is_symlink(&self) -> bool {
        self.entry_type == EntryType::Symlink
    }
}
