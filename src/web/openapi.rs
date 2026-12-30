//! The OpenAPI document served at `/api/docs/openapi.json`.

use super::{
    ErrorResponse, MessageResponse, Page, app_password, entries, face, ftp_drop, group, meta::*,
    photo, share_by_id, share_token, share_token::ShareTokenPaths, shares, storage, tag, user,
    worker,
};
use utoipa::{
    Modify, OpenApi,
    openapi::security::{HttpAuthScheme, HttpBuilder, SecurityScheme},
};

/// OpenAPI documentation
#[derive(OpenApi)]
#[openapi(
    info(
        title = "ByteBurrow API",
        version = "1.0.0",
        description = "REST API for ByteBurrow personal cloud storage",
    ),
    paths(
        // Meta endpoints
        health_handler,
        version_handler,
        // User endpoints
        user::login_handler,
        user::logout_handler,
        user::me_handler,
        user::list_users_handler,
        user::get_user_handler,
        user::create_user_handler,
        user::update_user_handler,
        user::delete_user_handler,
        user::change_password_handler,
        // Group endpoints
        group::list_groups_handler,
        group::get_group_handler,
        group::create_group_handler,
        group::update_group_handler,
        group::delete_group_handler,
        // Tag endpoints
        tag::list_tags_handler,
        tag::get_tag_handler,
        tag::create_tag_handler,
        tag::update_tag_handler,
        tag::delete_tag_handler,
        // Storage CRUD endpoints
        storage::list_storages_handler,
        storage::get_storage_handler,
        storage::create_storage_handler,
        storage::update_storage_handler,
        storage::delete_storage_handler,
        storage::scan_storage_handler,
        // Entry + file content endpoints (also under /api/share with X-Share-Token)
        entries::list_entries_handler,
        entries::create_entry_handler,
        entries::rename_entry_handler,
        entries::remove_entry_handler,
        entries::update_entry_tags_handler,
        entries::get_raw_handler,
        entries::put_raw_handler,
        // Share endpoints
        shares::list_entry_shares_handler,
        shares::create_share_handler,
        shares::list_my_shares_handler,
        shares::list_shares_with_me_handler,
        share_by_id::get_share_handler,
        share_by_id::update_share_handler,
        share_by_id::delete_share_handler,
        share_token::share_info_handler,
        // Thumbnail endpoints
        storage::trigger_hash_handler,
        // Meta endpoints
        storage::get_meta_handler,
        // Photo endpoints
        photo::list_photos,
        photo::list_by_year,
        photo::list_by_year_month,
        photo::list_by_year_month_day,
        photo::search_photos,
        // Face endpoints (contacts/faces management, #26/#27)
        face::contacts::list_contacts_handler,
        face::contacts::create_contact_handler,
        face::contacts::update_contact_handler,
        face::contacts::delete_contact_handler,
        face::faces::list_faces_handler,
        face::faces::assign_face_handler,
        face::faces::confirm_face_handler,
        face::faces::unconfirm_face_handler,
        face::faces::rematch_handler,
        face::clusters::list_clusters_handler,
        face::clusters::name_cluster_handler,
        face::clusters::remove_face_handler,
        face::clusters::refresh_clusters_handler,
    ),
    components(
        schemas(
            ErrorResponse,
            MessageResponse,
            HealthResponse,
            VersionResponse,
            Page<user::UserResponse>,
            Page<group::GroupResponse>,
            Page<tag::TagResponse>,
            Page<storage::StorageResponse>,
            user::MeResponse,
            user::LoginRequest,
            user::LoginResponse,
            user::UserResponse,
            user::CreateUserRequest,
            user::UpdateUserRequest,
            user::ChangePasswordRequest,
            group::GroupResponse,
            group::CreateGroupRequest,
            group::UpdateGroupRequest,
            tag::TagResponse,
            tag::CreateTagRequest,
            tag::UpdateTagRequest,
            storage::StorageResponse,
            storage::ScanResponse,
            storage::CreateStorageRequest,
            storage::UpdateStorageRequest,
            storage::s3::S3SettingsRequest,
            storage::s3::S3SettingsResponse,
            crate::entity::storage::StorageBackend,
            entries::CreateEntryRequest,
            entries::RenameEntryRequest,
            entries::UpdateEntryTagsRequest,
            shares::ShareEntryRequest,
            shares::ShareResponse,
            crate::entity::entry::EntryType,
            crate::storage::DirectoryEntry,
            photo::PhotoResponse,
            photo::PhotoColor,
            storage::MetaResponse,
            entries::DirectoryListingResponse,
            share_token::ShareInfoResponse,
            face::contacts::ContactResponse,
            face::FaceResponse,
            face::FaceBox,
            face::clusters::ClusterResponse,
            face::clusters::NameClusterRequest,
            face::clusters::NameClusterResponse,
            Page<face::clusters::ClusterResponse>,
            face::contacts::CreateContactRequest,
            face::contacts::UpdateContactRequest,
            face::AssignFaceRequest,
            face::ConfirmFaceRequest,
            Page<face::FaceResponse>,
            photo::PhotoSearchResponse,
        )
    ),
    nest(
        (path = "/api/user/me", api = app_password::AppPasswordApi),
        (path = "/api/user/me", api = ftp_drop::FtpDropApi),
        (path = "/api/admin", api = worker::admin::WorkerAdminApi),
    ),
    modifiers(&SecurityAddon, &ShareTokenPaths),
    tags(
        (name = "user", description = "User management endpoints"),
        (name = "group", description = "Group management endpoints"),
        (name = "tag", description = "Tag management endpoints"),
        (name = "storage", description = "Storage CRUD endpoints"),
        (name = "file", description = "File content (raw bytes)"),
        (name = "entry", description = "Entry management (create, rename, remove, list)"),
        (name = "share", description = "Sharing operations"),
        (name = "thumbnail", description = "Content processing triggers (hash, metadata, thumbnails)"),
        (name = "meta", description = "File meta information endpoints"),
        (name = "photo", description = "Photo management endpoints"),
        (name = "worker", description = "Processing-worker credentials (admin)"),
    )
)]
pub(super) struct ApiDoc;

/// Serialize the OpenAPI spec as pretty-printed JSON.
///
/// Exposed so tooling (the `byteburrow openapi` command) can dump the exact
/// same document served at `/api/docs/openapi.json` without starting the server
/// or touching the database. The frontend TypeScript client is generated from
/// this output, so it stays the single source of truth for request/response
/// types and endpoints.
pub fn openapi_json() -> String {
    ApiDoc::openapi()
        .to_pretty_json()
        .expect("OpenAPI document is always serializable")
}

struct SecurityAddon;

impl Modify for SecurityAddon {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        if let Some(components) = openapi.components.as_mut() {
            components.add_security_scheme(
                "bearer",
                SecurityScheme::Http(
                    HttpBuilder::new()
                        .scheme(HttpAuthScheme::Bearer)
                        .bearer_format("JWT")
                        .build(),
                ),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    /// openapi-typescript keys `operations` by operationId, so a duplicate
    /// silently gives one endpoint another's request/response types.
    #[test]
    fn operation_ids_are_unique() {
        let spec = ApiDoc::openapi();
        let mut seen = HashSet::new();
        for (path, item) in &spec.paths.paths {
            for op in [
                &item.get,
                &item.put,
                &item.post,
                &item.delete,
                &item.patch,
                &item.head,
                &item.options,
                &item.trace,
            ]
            .into_iter()
            .flatten()
            {
                if let Some(id) = &op.operation_id {
                    assert!(
                        seen.insert(id.clone()),
                        "duplicate operationId {id} ({path})"
                    );
                }
            }
        }
    }
}
