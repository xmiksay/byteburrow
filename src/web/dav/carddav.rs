//! CardDAV (RFC 6352) — address book collections stored as directories of
//! `.vcf` (vCard) files inside a ByteBurrow storage.
//!
//! As with CalDAV, the HTTP method surface is reused from [`super::webdav`];
//! CardDAV adds the `addressbook-query` / `addressbook-multiget` REPORTs and
//! the notion of an "addressbook collection". We mark an addressbook
//! directory with a sidecar `.carddav-addressbook` file so PROPFIND can report
//! `<addressbook/>` in its `resourcetype`.

use axum::{
    body::Body,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use std::sync::Arc;

use crate::auth::Auth;
use crate::storage::Storage;
use crate::web::{ApiError, AppState};

use super::mount::DavMount;
use super::report::{self, ObjectKind, parse_report_element};

/// Marker file placed in an address book collection's directory.
pub const ADDRESSBOOK_MARKER: &str = ".carddav-addressbook";

/// An address object resource (a vCard).
const ADDRESS_OBJECT: ObjectKind = ObjectKind {
    extension: ".vcf",
    content_type: "text/vcard",
    data_prop: "address-data",
};

/// Dispatcher for CardDAV `REPORT` requests. Called as the fallback from
/// [`super::caldav::report_dispatcher`] when the report isn't a CalDAV one.
pub async fn report_dispatcher(
    auth: &Auth,
    state: &Arc<AppState>,
    mount: &DavMount,
    path: &str,
    body: &[u8],
) -> Result<Response, ApiError> {
    let kind = parse_report_element(body);
    match kind.as_deref() {
        Some("addressbook-query") => {
            report::query(auth, state, mount, path, body, &ADDRESS_OBJECT).await
        }
        Some("addressbook-multiget") => {
            report::multiget(auth, state, mount, body, &ADDRESS_OBJECT).await
        }
        _ => Err(crate::web::bad_request(format!(
            "Unsupported REPORT: {kind:?}"
        ))),
    }
}

/// Create an address book collection at `path`: a directory containing the
/// marker file. Called from MKCOL-with-body when the body declares an
/// addressbook resourcetype; here we expose it directly for tests and for a
/// future typed MKCOL handler.
pub async fn mk_addressbook(
    auth: &Auth,
    state: &Arc<AppState>,
    storage: &Storage,
    path: &str,
) -> Result<Response, ApiError> {
    use crate::web::require_storage_path_write_access;
    require_storage_path_write_access(auth, &storage.model, path, &state.db).await?;
    storage
        .mkdir(&state.db, path)
        .await
        .map_err(|e| super::webdav::map_write_err(e, path))?;
    storage
        .put_bytes(&state.db, &format!("{path}/{ADDRESSBOOK_MARKER}"), b"")
        .await
        .map_err(|e| super::webdav::map_write_err(e, path))?;
    let mut hdrs = axum::http::HeaderMap::new();
    hdrs.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/xml; charset=utf-8"),
    );
    Ok((StatusCode::CREATED, hdrs, Body::empty()).into_response())
}

/// Is this path an address book collection? (Directory containing the marker.)
pub async fn is_addressbook_collection(storage: &Storage, path: &str) -> bool {
    let marker = if path.is_empty() {
        ADDRESSBOOK_MARKER.to_string()
    } else {
        format!("{path}/{ADDRESSBOOK_MARKER}")
    };
    storage.entry_exists(&marker).await
}
