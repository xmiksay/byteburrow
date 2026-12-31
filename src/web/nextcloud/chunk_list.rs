//! `PROPFIND` of a chunked upload (ADR 0017): the upload directory and its
//! complete chunks, which the app reads to resume an interrupted upload.

use axum::{
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use std::sync::Arc;
use std::time::SystemTime;

use super::chunked::{locate, read_chunks};
use crate::auth::Auth;
use crate::storage::etag;
use crate::web::access::ContentAccess;
use crate::web::dav::util::{DavProp, DavResponse, PropFind, multistatus};
use crate::web::dav::webdav::parse_depth;
use crate::web::{ApiError, AppState};

/// `PROPFIND` of an upload: the directory and its chunks (for resuming).
pub(super) async fn list(
    auth: &Auth,
    state: &Arc<AppState>,
    user: &str,
    id: &str,
    headers: &HeaderMap,
    body: &[u8],
) -> Result<Response, ApiError> {
    let access = ContentAccess::load(auth, &state.db).await?;
    let (_, dir) = locate(&access, state, id, auth.user.id, None).await?;
    let pf = PropFind::parse(body);
    let base = format!(
        "/remote.php/dav/uploads/{}/{}",
        crate::web::index::encode_segment(user),
        id
    );
    let modified = dir.modified().await.unwrap_or(SystemTime::UNIX_EPOCH);
    let mut responses = vec![item(&pf, format!("{base}/"), true, 0, modified)];
    if parse_depth(headers) >= 1 {
        for c in read_chunks(&dir).await? {
            responses.push(item(
                &pf,
                format!("{base}/{}", c.name),
                false,
                c.size,
                c.modified,
            ));
        }
    }
    let (_, hdrs, xml) = multistatus(&responses);
    Ok((StatusCode::MULTI_STATUS, hdrs, xml).into_response())
}

fn item(pf: &PropFind, href: String, dir: bool, size: u64, modified: SystemTime) -> DavResponse {
    let modified: chrono::DateTime<chrono::Utc> = modified.into();
    let mut props = Vec::new();
    if pf.wants("resourcetype") {
        props.push(DavProp::raw(
            "resourcetype",
            if dir { "<D:collection/>" } else { "" },
        ));
    }
    if pf.wants("getcontentlength") {
        props.push(DavProp::text("getcontentlength", size.to_string()));
    }
    if pf.wants("getlastmodified") {
        let s = modified.format("%a, %d %b %Y %H:%M:%S GMT");
        props.push(DavProp::text("getlastmodified", s.to_string()));
    }
    if pf.wants("getetag") {
        props.push(DavProp::text("getetag", etag(size, modified)));
    }
    DavResponse {
        href,
        missing: pf.missing(&props),
        props,
        status: None,
    }
}
