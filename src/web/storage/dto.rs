//! Request and response bodies of the storage CRUD handlers.

use super::s3::{S3SettingsRequest, S3SettingsResponse};
use crate::entity::storage::{self, StorageBackend};
use serde::Deserialize;
use uuid::Uuid;

/// Storage response
#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct StorageResponse {
    pub id: Uuid,
    pub name: String,
    pub description: Option<String>,
    /// Filesystem root of a local storage; empty for an S3 storage.
    pub path: String,
    pub default_user: Uuid,
    pub default_group: Uuid,
    pub ignore_patterns: String,
    pub backend: StorageBackend,
    /// An S3 storage's settings (never its secret), shown to admins only.
    pub s3: Option<S3SettingsResponse>,
    /// Exposed read-only to the LAN by the UPnP/DLNA server (ADR 0022).
    pub dlna: bool,
    /// Symlinks leaving the storage root are followed, read and write
    /// (ADR 0023; a local storage only).
    pub follow_external_symlinks: bool,
}

impl StorageResponse {
    /// `storage` as a response; its S3 settings only for an admin.
    pub fn new(storage: storage::Model, admin: bool) -> Self {
        let s3 = admin.then(|| S3SettingsResponse::of(&storage)).flatten();
        Self {
            id: storage.id,
            name: storage.name,
            description: storage.description,
            path: storage.path,
            default_user: storage.default_user,
            default_group: storage.default_group,
            ignore_patterns: storage.ignore_patterns,
            backend: storage.backend,
            s3,
            dlna: storage.dlna,
            follow_external_symlinks: storage.follow_external_symlinks,
        }
    }
}

/// Create storage request
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct CreateStorageRequest {
    pub name: String,
    pub description: Option<String>,
    /// Filesystem directory path (a local storage only).
    #[serde(default)]
    pub path: String,
    pub default_user: Uuid,
    pub default_group: Uuid,
    pub ignore_patterns: Option<String>,
    /// `local` (default) or `s3`; fixed after creation.
    #[serde(default)]
    pub backend: StorageBackend,
    /// Required for (and only for) an S3 storage; checked against the
    /// server before the storage is created.
    pub s3: Option<S3SettingsRequest>,
    /// Expose it read-only to the LAN over UPnP/DLNA (ADR 0022; default
    /// `false`).
    #[serde(default)]
    pub dlna: bool,
    /// Follow symlinks leaving the storage root, read and write — exposes
    /// everything the server user can read and write (ADR 0023; default
    /// `false`; a local storage only, 422 for S3).
    #[serde(default)]
    pub follow_external_symlinks: bool,
}

/// Update storage request (all fields optional)
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct UpdateStorageRequest {
    pub name: Option<String>,
    pub description: Option<String>,
    pub path: Option<String>,
    pub default_user: Option<Uuid>,
    pub default_group: Option<Uuid>,
    pub ignore_patterns: Option<String>,
    /// New settings of an S3 storage (the secret kept when omitted);
    /// checked against the server before they are saved.
    pub s3: Option<S3SettingsRequest>,
    /// Expose it read-only to the LAN over UPnP/DLNA (ADR 0022).
    pub dlna: Option<bool>,
    /// Follow symlinks leaving the storage root, read and write (ADR 0023;
    /// a local storage only, `true` is 422 for S3).
    pub follow_external_symlinks: Option<bool>,
}
