//! WebDAV PROPFIND (RFC 4918 §9.1). The listing is confined like every
//! other read (ADR 0016): the request path is authorized with
//! [`storage_path_access`], and children come from [`Storage::list_visible`]
//! bounded by that access — upload temp files hidden (and ignored names for
//! share-bounded callers), a symlink reported as its target and dropped when
//! broken or resolving outside the share (or storage) root. `Depth:
//! infinity` on a collection is refused for everyone (403
//! `propfind-finite-depth`): the whole subtree would be buffered in memory;
//! on a file it is Depth 0 (RFC 4918 §9.1).

use axum::{
    body::Bytes,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use std::sync::Arc;
use std::time::SystemTime;

use crate::auth::Auth;
use crate::entity::entry::EntryType;
use crate::storage::{EntryStat, etag};
use crate::web::{ApiError, AppState, internal, storage_path_access, write_roots};

use super::lock::LockManager;
use super::mount::DavMount;
use super::nc_props::{self, NcResource};
use super::util::{DavProp, DavResponse, PropFind, multistatus};
use super::webdav::{escape_html, map_io_to_api, parse_depth};

/// RFC 4918 §9.1: the precondition a refused `Depth: infinity` names.
const FINITE_DEPTH: &str = "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n\
<D:error xmlns:D=\"DAV:\"><D:propfind-finite-depth/></D:error>";

/// `PROPFIND` on `path`: the resource itself, plus its children for `Depth:
/// 1` (also when the header is absent). `Depth: infinity` gets 403 on a
/// collection and is Depth 0 on a file.
pub(super) async fn propfind(
    auth: &Auth,
    state: &Arc<AppState>,
    mount: &DavMount,
    path: &str,
    trailing_slash: bool,
    headers: &HeaderMap,
    body: &Bytes,
) -> Result<Response, ApiError> {
    let storage = &mount.storage;
    let access = storage_path_access(auth, &storage.model, path, false, &state.db).await?;
    let stat = storage
        .stat_entry(path)
        .await
        .map_err(|e| map_io_to_api(e, path))?;
    // RFC 4918 §9.1: on a non-collection `Depth: infinity` means Depth 0;
    // only a collection's whole subtree is refused.
    let depth = parse_depth(headers);
    if depth == 255 && stat.is_dir() {
        let xml = [(header::CONTENT_TYPE, "application/xml; charset=utf-8")];
        return Ok((StatusCode::FORBIDDEN, xml, FINITE_DEPTH).into_response());
    }
    let pf = PropFind::parse(body);
    // The stored content type (`stat_stored`), read only when asked for.
    let content_type = if pf.wants("getcontenttype") && !stat.is_dir() {
        storage
            .stat_stored(&state.db, path)
            .await
            .map_err(|e| map_io_to_api(e, path))?
            .content_type
    } else {
        String::new()
    };
    // Writable here means writable below too: write access comes from the
    // whole storage or a writable share root on an ancestor. Asked only on
    // the Nextcloud mount (`oc:permissions`).
    let writable = mount.is_nextcloud()
        && storage_path_access(auth, &storage.model, path, true, &state.db)
            .await
            .is_ok();
    let mut responses = vec![build_response(
        mount,
        path,
        &stat,
        trailing_slash || stat.is_dir(),
        &content_type,
        &pf,
        writable,
    )];

    if depth == 1 && stat.is_dir() {
        // Merged with the rows: each child's stored content type, else
        // the display-only name hint of a file never read (`display_type`).
        let children = storage
            .list_directory(&state.db, path, &access)
            .await
            .map_err(|e| internal(e.to_string()))?;
        // A child directory can be writable where its parent is not: a
        // writable share nested in a read-only one, collapsed into one
        // top-level folder. Such a child is itself a writable share root
        // (any ancestor root would make the parent writable too), so the
        // roots are loaded once and matched in memory.
        let nested_roots = if mount.is_nextcloud() && !writable {
            write_roots(auth, &storage.model, &state.db)
                .await?
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        for child in children {
            let stat = EntryStat {
                entry_type: child.entry_type,
                size: u64::try_from(child.size).unwrap_or(0),
                modified_at: child.modified_at,
                created_at: Some(child.created_at),
            };
            let is_dir = child.entry_type == EntryType::Directory;
            let writable = writable
                || (is_dir
                    && nested_roots
                        .iter()
                        .any(|r| r == child.path.trim_matches('/')));
            let content_type = child.content_type.as_deref().unwrap_or_default();
            responses.push(build_response(
                mount,
                &child.path,
                &stat,
                is_dir,
                content_type,
                &pf,
                writable,
            ));
        }
    }

    let (_, hdrs, xml) = multistatus(&responses);
    Ok((StatusCode::MULTI_STATUS, hdrs, xml).into_response())
}

/// Build a single `<response>` element for a resource. `writable` feeds
/// `oc:permissions` on the Nextcloud mount.
pub(crate) fn build_response(
    mount: &DavMount,
    path: &str,
    stat: &EntryStat,
    is_collection: bool,
    content_type: &str,
    pf: &PropFind,
    writable: bool,
) -> DavResponse {
    let storage = &mount.storage;
    let at = DavResponse::at(mount, path, is_collection);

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
        let name = if mount.is_nextcloud() && path.trim_matches('/') == mount.prefix() {
            mount.name()
        } else {
            path.rsplit('/').next().unwrap_or("")
        };
        props.push(DavProp::text("displayname", name));
    }
    if pf.wants("getcontentlength") {
        props.push(DavProp::text("getcontentlength", stat.size.to_string()));
    }
    if pf.wants("getcontenttype") && !is_collection {
        props.push(DavProp::text("getcontenttype", content_type));
    }
    if pf.wants("getlastmodified") {
        let s = stat
            .modified_at
            .format("%a, %d %b %Y %H:%M:%S GMT")
            .to_string();
        props.push(DavProp::text("getlastmodified", s));
    }
    if pf.wants("creationdate") {
        // `metadata.created()` when the platform has it, else the mtime —
        // the same fallback a listed child gets, so Depth 0 and 1 agree.
        let s = stat
            .created_at
            .unwrap_or(stat.modified_at)
            .format("%Y-%m-%dT%H:%M:%SZ")
            .to_string();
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
                escape_html(&at.href),
            );
            props.push(DavProp::raw("lockdiscovery", xml));
        } else {
            props.push(DavProp::raw("lockdiscovery", String::new()));
        }
    }

    if mount.is_nextcloud() {
        let mount_point = path.trim_matches('/') == mount.prefix();
        let resource = NcResource {
            storage_id: storage.model.id,
            path,
            stat,
            is_collection,
            permissions: nc_props::permissions(is_collection, writable, mount_point),
        };
        nc_props::push(&mut props, pf, &resource);
    }

    DavResponse {
        missing: pf.missing(&props),
        props,
        ..at
    }
}
