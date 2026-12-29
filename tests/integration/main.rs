//! The one integration-test binary (#108): every former `tests/*.rs`
//! suite is a module here, so the suites link once and share one
//! runtime, one migrated test database and one global `Config`
//! (`common`).

mod common;

mod app_password_integration;
mod app_password_scope_integration;
mod auth_integration;
mod basic_auth_hardening_integration;
mod content_type_integration;
mod dav_integration;
mod dav_read_integration;
mod db_pool_integration;
mod face_cluster_scope_integration;
mod face_management_integration;
mod face_matching_integration;
mod face_worker_integration;
mod inotify_integration;
mod job_metadata_integration;
mod listing_scope_integration;
mod path_safety_integration;
mod public_link_integration;
mod rate_limit_integration;
mod request_id_integration;
mod schema_baseline_integration;
mod security_hardening_integration;
mod security_headers_integration;
mod share_confinement_integration;
mod share_content_scope_integration;
mod share_content_write_integration;
mod share_expiry_integration;
mod share_file_integration;
mod share_link_owner_integration;
mod share_ownership_integration;
mod share_recipient_symlink_integration;
mod share_token_integration;
mod share_traversal_integration;
mod storage_access_integration;
mod storage_api_integration;
mod storage_hash_integration;
mod storage_index_integration;
mod storage_list_leak_integration;
mod storage_scan_integration;
mod storage_share_scope_integration;
mod storage_tags_integration;
mod task_queue_integration;
mod thumbnail_integration;
mod thumbnail_requeue_integration;
mod worker_api_integration;
mod worker_grace_integration;
mod worker_ws_integration;
mod write_path_edge_integration;
mod write_path_integration;
mod write_path_ordering_integration;
mod write_path_safety_integration;
