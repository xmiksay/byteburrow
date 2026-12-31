//! CalDAV (RFC 4791) — calendar collections stored as directories of `.ics`
//! (iCalendar) files inside a ByteBurrow storage.
//!
//! The HTTP method surface (GET/PUT/DELETE/PROPFIND/…) is reused from
//! [`super::webdav`]; CalDAV only adds:
//!
//! - `MKCALENDAR` — create a calendar collection (a directory flagged with the
//!   `calendar` resourcetype). We model this as `MKCOL` + a sidecar marker
//!   file (`.caldav-calendar`) so a directory survives a DAV-only client
//!   roundtrip and still reads back as a calendar.
//! - `REPORT` with `calendar-query` / `calendar-multiget` — select calendar
//!   object resources by time range / UID list and return their bodies.
//!
//! Both REPORTs return a `207 Multi-Status`. We don't parse iCalendar to
//! evaluate `time-range` filters precisely — a full icalendar parser is a
//! heavy dependency — so `calendar-query` without a filter returns all objects
//! in the collection, and a `time-range` filter is best-effort (we fall back
//! to returning all when we can't confidently exclude). This is acceptable for
//! read-mostly calendar clients, which then filter client-side.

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

/// Marker file placed in a calendar collection's directory so we can report
/// `<calendar/>` in its `resourcetype` on PROPFIND.
pub const CALENDAR_MARKER: &str = ".caldav-calendar";

/// A calendar object resource.
const CALENDAR_OBJECT: ObjectKind = ObjectKind {
    extension: ".ics",
    content_type: "text/calendar",
    data_prop: "calendar-data",
};

/// Dispatcher for `REPORT` requests. Examines the XML body to decide whether
/// it's a CalDAV `calendar-query` / `calendar-multiget` or something else; if
/// it doesn't recognize the report, it delegates to CardDAV.
pub async fn report_dispatcher(
    auth: &Auth,
    state: &Arc<AppState>,
    mount: &DavMount,
    path: &str,
    body: &[u8],
) -> Result<Response, ApiError> {
    match parse_report_element(body).as_deref() {
        Some("calendar-query") => {
            report::query(auth, state, mount, path, body, &CALENDAR_OBJECT).await
        }
        Some("calendar-multiget") => {
            report::multiget(auth, state, mount, body, &CALENDAR_OBJECT).await
        }
        // Not a CalDAV report — try CardDAV.
        _ => super::carddav::report_dispatcher(auth, state, mount, path, body).await,
    }
}

/// Create a calendar collection at `path`: a directory containing the marker
/// file. Called from the MKCALENDAR handler, which itself is dispatched from
/// the main [`super::webdav::dispatch`] when method == `MKCALENDAR`.
pub async fn mkcalendar(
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
    // marker so PROPFIND can report <calendar/> in resourcetype
    storage
        .put_bytes(&state.db, &format!("{path}/{CALENDAR_MARKER}"), b"")
        .await
        .map_err(|e| super::webdav::map_write_err(e, path))?;
    let mut hdrs = axum::http::HeaderMap::new();
    hdrs.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/xml; charset=utf-8"),
    );
    Ok((StatusCode::CREATED, hdrs, Body::empty()).into_response())
}

/// Is this path a calendar collection? (Directory containing the marker.)
pub async fn is_calendar_collection(storage: &Storage, path: &str) -> bool {
    let marker = if path.is_empty() {
        CALENDAR_MARKER.to_string()
    } else {
        format!("{path}/{CALENDAR_MARKER}")
    };
    storage.entry_exists(&marker).await
}
