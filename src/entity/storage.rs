use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

/// Where a storage keeps its content (ADR 0015, ADR 0021).
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    EnumIter,
    DeriveActiveEnum,
    Serialize,
    Deserialize,
    utoipa::ToSchema,
)]
#[serde(rename_all = "lowercase")]
#[sea_orm(rs_type = "String", db_type = "Text")]
pub enum StorageBackend {
    /// A directory on the server's filesystem (`path`).
    #[default]
    #[sea_orm(string_value = "local")]
    Local,
    /// A bucket + prefix on a self-hosted S3 server (MinIO, Garage).
    #[sea_orm(string_value = "s3")]
    S3,
}

/// Not `Serialize`: responses go through `StorageResponse`. No derived
/// `Debug` either: `s3_secret_access_key` (ciphertext, ADR 0009) is
/// redacted. `Default` serves test fixtures (`..Default::default()`).
#[derive(Clone, PartialEq, DeriveEntityModel, Eq, Default)]
#[sea_orm(table_name = "storage")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub name: String,
    pub description: Option<String>,
    /// The local root directory; empty for an S3 storage.
    pub path: String,
    pub default_user: Uuid,
    pub default_group: Uuid,
    pub ignore_patterns: String,
    pub backend: StorageBackend,
    pub s3_endpoint: Option<String>,
    pub s3_bucket: Option<String>,
    /// Key prefix inside the bucket, without leading or trailing `/`
    /// (empty = the whole bucket).
    pub s3_prefix: Option<String>,
    pub s3_region: Option<String>,
    pub s3_access_key: Option<String>,
    /// `v2:` ciphertext bound to this row and column (`crypto::Keys`).
    pub s3_secret_access_key: Option<String>,
    /// Exposed read-only to the LAN by the UPnP/DLNA server (ADR 0022).
    pub dlna: bool,
    /// A symlink may lead outside the root, read and write (ADR 0023; a
    /// local storage only).
    pub follow_external_symlinks: bool,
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

impl Model {
    pub fn is_s3(&self) -> bool {
        self.backend == StorageBackend::S3
    }
}

impl std::fmt::Debug for Model {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Model")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("path", &self.path)
            .field("backend", &self.backend)
            .field("dlna", &self.dlna)
            .field("follow_external_symlinks", &self.follow_external_symlinks)
            .field("s3_endpoint", &self.s3_endpoint)
            .field("s3_bucket", &self.s3_bucket)
            .field("s3_prefix", &self.s3_prefix)
            .field(
                "s3_secret_access_key",
                &self.s3_secret_access_key.as_ref().map(|_| "[REDACTED]"),
            )
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_redacts_the_secret_ciphertext() {
        let model = Model {
            backend: StorageBackend::S3,
            s3_access_key: Some("AKIDEXAMPLE".into()),
            s3_secret_access_key: Some("v2:c2VjcmV0LWNpcGhlcnRleHQ=".into()),
            ..Default::default()
        };
        let out = format!("{model:?}");
        assert!(!out.contains("c2VjcmV0"), "{out}");
        assert!(out.contains("[REDACTED]"), "{out}");
    }
}
