//! WebDAV PROPFIND (RFC 4918 §9.1). The listing is confined like every
//! other read (ADR 0016): the request path is authorized with
//! [`storage_path_access`], and children come from
//! [`Storage::list_visible_links`] bounded by its `within` — upload temp files
//! and ignored names hidden, a symlink reported as its target and dropped when
//! broken or resolving outside the share (or storage) root. A `Depth:
//! infinity` walk never descends into a symlink, so `loop -> .` ends.

use axum::{
    body::Bytes,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use std::sync::Arc;
use std::time::SystemTime;

use crate::auth::Auth;
use crate::storage::{EntryStat, Storage, determine_content_type, etag};
use crate::web::{ApiError, AppState, internal, storage_path_access};

use super::util::{DavProp, DavResponse, LockManager, PropFind, multistatus};
use super::webdav::{escape_html, map_io_to_api, parse_depth};

/// `PROPFIND` on `path`: the resource itself, plus its children for `Depth:
/// 1` or its whole subtree for `Depth: infinity`.
pub(super) async fn propfind(
    auth: &Auth,
    state: &Arc<AppState>,
    storage: &Storage,
    path: &str,
    trailing_slash: bool,
    headers: &HeaderMap,
    body: &Bytes,
) -> Result<Response, ApiError> {
    let access = storage_path_access(auth, &storage.model, path, false, &state.db).await?;
    let depth = parse_depth(headers);
    let pf = PropFind::parse(body);

    let stat = storage
        .stat_entry(path)
        .await
        .map_err(|e| map_io_to_api(e, path))?;
    let mut responses = vec![build_response(
        storage,
        path,
        &stat,
        trailing_slash || stat.is_dir(),
        &pf,
    )];

    // Depth: 0 → self only; 1 → immediate children; infinity → whole subtree.
    let mut pending = if depth != 0 && stat.is_dir() {
        vec![path.to_string()]
    } else {
        vec![]
    };
    while let Some(dir) = pending.pop() {
        let children = storage
            .list_visible_links(&dir, access.within())
            .await
            .map_err(|e| internal(e.to_string()))?;
        for (child, via_link) in children {
            let is_dir = child.entry_type == crate::entity::entry::EntryType::Directory;
            let stat = EntryStat {
                entry_type: child.entry_type,
                size: u64::try_from(child.size).unwrap_or(0),
                modified_at: child.modified_at,
                created_at: Some(child.created_at),
            };
            responses.push(build_response(storage, &child.path, &stat, is_dir, &pf));
            if depth == 255 && is_dir && !via_link {
                pending.push(child.path);
            }
        }
    }

    let (_, hdrs, xml) = multistatus(&responses);
    Ok((StatusCode::MULTI_STATUS, hdrs, xml).into_response())
}

/// Build a single `<response>` element for a resource.
fn build_response(
    storage: &Storage,
    path: &str,
    stat: &EntryStat,
    is_collection: bool,
    pf: &PropFind,
) -> DavResponse {
    let href = format!(
        "/dav/storage/{}/{}{}",
        storage.model.id,
        path,
        if is_collection { "/" } else { "" }
    );

    let mut props = Vec::new();

    if pf.wants("resourcetype") {
        let rt = if is_collection {
            "<D:collection/>".to_string()
        } else {
            String::new()
        };
        props.push(DavProp::raw("resourcetype", rt));
    }
    if pf.wants("displayname") {
        let name = path.rsplit('/').next().unwrap_or("").to_string();
        props.push(DavProp::text("displayname", name));
    }
    if pf.wants("getcontentlength") {
        props.push(DavProp::text("getcontentlength", stat.size.to_string()));
    }
    if pf.wants("getcontenttype") && !is_collection {
        // Extension-based lookup on the file name (final path segment).
        let ct = determine_content_type(std::path::Path::new(path), &[]);
        props.push(DavProp::text("getcontenttype", ct));
    }
    if pf.wants("getlastmodified") {
        let s = stat
            .modified_at
            .format("%a, %d %b %Y %H:%M:%S GMT")
            .to_string();
        props.push(DavProp::text("getlastmodified", s));
    }
    if pf.wants("creationdate") {
        // `metadata.created()` when the platform has it.
        let s = stat
            .created_at
            .map(|dt| dt.format("%Y-%m-%dT%H:%M:%SZ").to_string())
            .unwrap_or_default();
        props.push(DavProp::text("creationdate", s));
    }
    if pf.wants("getetag") {
        props.push(DavProp::text("getetag", etag(stat.size, stat.modified_at)));
    }
    if pf.wants("supportedlock") {
        props.push(DavProp::raw(
            "supportedlock",
            "<D:lockentry><D:lockscope><D:exclusive/></D:lockscope>\
             <D:locktype><D:write/></D:locktype></D:lockentry>"
                .to_string(),
        ));
    }
    if pf.wants("lockdiscovery") {
        if let Some(lock) = LockManager::active(storage.model.id, path) {
            let expires_secs = lock
                .expires
                .duration_since(SystemTime::now())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let xml = format!(
                "<D:activelock>\
                 <D:locktype><D:write/></D:locktype>\
                 <D:lockscope><D:exclusive/></D:lockscope>\
                 <D:depth>{}</D:depth>\
                 <D:owner>{}</D:owner>\
                 <D:timeout>Second-{}</D:timeout>\
                 <D:locktoken><D:href>{}</D:href></D:locktoken>\
                 <D:lockroot><D:href>{}</D:href></D:lockroot>\
                 </D:activelock>",
                if lock.depth == 255 { "infinity" } else { "0" },
                escape_html(&lock.owner),
                expires_secs,
                escape_html(&lock.token),
                escape_html(&href),
            );
            props.push(DavProp::raw("lockdiscovery", xml));
        } else {
            props.push(DavProp::raw("lockdiscovery", String::new()));
        }
    }

    DavResponse {
        href,
        props,
        status: None,
    }
}
