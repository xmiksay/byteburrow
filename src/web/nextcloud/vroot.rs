//! The virtual root of the Nextcloud WebDAV tree (ADR 0017 decision 4):
//! `/remote.php/dav/files/{user}/` lists, as top-level folders, every
//! storage the user reaches whole (owner, default group; an admin all of
//! them), and for a storage reached only through shares, each received
//! share root (the outermost ones). Folders are named after the storage —
//! a share root always as `Storage (folder)`, even when it is the only one,
//! so sharing a second folder of the same storage later renames nothing —
//! made path-safe and unique in a stable order (storage name, then id, then
//! root path). Renaming a storage or a shared folder still renames its
//! top-level folder (ADR 0017). The root itself is read-only.

use axum::{
    body::Bytes,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use chrono::{DateTime, Utc};
use sea_orm::{DatabaseConnection, EntityTrait, QueryOrder};
use std::sync::Arc;
use uuid::Uuid;

use crate::auth::Auth;
use crate::entity::{entry::EntryType, storage};
use crate::storage::{EntryStat, Storage, etag};
use crate::web::access::ContentAccess;
use crate::web::dav::nc_props::{self, NcResource};
use crate::web::dav::propfind::build_response;
use crate::web::dav::util::{DavProp, DavResponse, PropFind, multistatus};
use crate::web::dav::{DavMount, webdav::parse_depth};
use crate::web::{ApiError, AppState, storage_path_access};

/// One top-level folder.
#[derive(Debug, Clone)]
pub struct VMount {
    pub name: String,
    pub storage: storage::Model,
    /// Storage path the folder shows (`""` = the whole storage).
    pub prefix: String,
}

impl VMount {
    pub fn dav(&self, user_root: &str, db: &DatabaseConnection) -> DavMount {
        DavMount::nextcloud(
            Storage::open(self.storage.clone(), db),
            user_root,
            &self.name,
            &self.prefix,
        )
    }
}

/// The top-level folders of a caller reaching `access`, in their stable
/// order.
pub async fn mounts(
    access: &ContentAccess,
    db: &DatabaseConnection,
) -> Result<Vec<VMount>, ApiError> {
    let storages = storage::Entity::find()
        .order_by_asc(storage::Column::Name)
        .order_by_asc(storage::Column::Id)
        .all(db)
        .await?;
    let mut candidates = Vec::new();
    for s in storages {
        let roots: Vec<String> = match access {
            ContentAccess::All => vec![String::new()],
            ContentAccess::Scoped { full, .. } if full.contains(&s.id) => vec![String::new()],
            ContentAccess::Scoped { roots, .. } => outermost(
                roots
                    .iter()
                    .filter(|r| r.storage_id == s.id)
                    .map(|r| r.path.clone()),
            ),
        };
        for root in roots {
            let base = folder_base(&s.name, &root);
            candidates.push((base, s.clone(), root));
        }
    }
    let names = unique_names(candidates.iter().map(|(base, _, _)| base.as_str()));
    Ok(candidates
        .into_iter()
        .zip(names)
        .map(|((_, storage, prefix), name)| VMount {
            name,
            storage,
            prefix,
        })
        .collect())
}

/// The unsanitized name of the folder showing `root` of storage `name`:
/// the storage name for the whole storage, `name (leaf)` for a share root.
fn folder_base(name: &str, root: &str) -> String {
    match root.rsplit('/').next() {
        Some(leaf) if !leaf.is_empty() => format!("{name} ({leaf})"),
        _ => name.to_string(),
    }
}

/// Sorted share roots without the ones nested in another.
fn outermost(roots: impl Iterator<Item = String>) -> Vec<String> {
    let mut roots: Vec<String> = roots.collect();
    roots.sort();
    roots.dedup();
    let mut kept: Vec<String> = Vec::new();
    for r in roots {
        let nested = kept.iter().any(|k| {
            k.is_empty()
                || r.strip_prefix(k.as_str())
                    .is_some_and(|t| t.starts_with('/'))
        });
        if !nested {
            kept.push(r);
        }
    }
    kept
}

/// A folder name that is one safe path segment: `/`, `\` and control
/// characters become `_`; an empty, `.` or `..` name becomes `_`.
pub fn sanitize(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| match c {
            '/' | '\\' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let cleaned = cleaned.trim().to_string();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        "_".to_string()
    } else {
        cleaned
    }
}

/// [`sanitize`]d names, made unique in order with ` (2)`, ` (3)`, ….
fn unique_names<'a>(bases: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut taken = std::collections::HashSet::new();
    let mut out = Vec::new();
    for base in bases {
        let base = sanitize(base);
        let mut name = base.clone();
        let mut n = 2;
        while !taken.insert(name.clone()) {
            name = format!("{base} ({n})");
            n += 1;
        }
        out.push(name);
    }
    out
}

/// `PROPFIND` of the virtual root: the root collection and, for `Depth: 1`,
/// each top-level folder (a folder whose root is gone is left out).
pub async fn propfind(
    auth: &Auth,
    state: &Arc<AppState>,
    user_root: &str,
    headers: &HeaderMap,
    body: &Bytes,
) -> Result<Response, ApiError> {
    let pf = PropFind::parse(body);
    let access = ContentAccess::load(auth, &state.db).await?;
    let mounts = mounts(&access, &state.db).await?;
    let mut children = Vec::new();
    let mut newest: Option<DateTime<Utc>> = None;
    if parse_depth(headers) >= 1 {
        for m in &mounts {
            let dav = m.dav(user_root, &state.db);
            let Ok(stat) = dav.storage.stat_entry(&m.prefix).await else {
                tracing::warn!(storage = %m.storage.id, root = %m.prefix, "top-level folder missing");
                continue;
            };
            newest = newest.max(Some(stat.modified_at));
            let writable = storage_path_access(auth, &m.storage, &m.prefix, true, &state.db)
                .await
                .is_ok();
            children.push(build_response(
                &dav,
                &m.prefix,
                &stat,
                stat.is_dir(),
                "",
                &pf,
                writable,
            ));
        }
    }
    let root_stat = EntryStat {
        entry_type: EntryType::Directory,
        size: 0,
        modified_at: newest.unwrap_or_else(Utc::now),
        created_at: None,
    };
    let mut responses = vec![root_response(user_root, &pf, &root_stat, mounts.len())];
    responses.extend(children);
    let (_, hdrs, xml) = multistatus(&responses);
    Ok((StatusCode::MULTI_STATUS, hdrs, xml).into_response())
}

/// The root collection itself: read-only (`oc:permissions` `G`).
fn root_response(user_root: &str, pf: &PropFind, stat: &EntryStat, count: usize) -> DavResponse {
    let mut props = Vec::new();
    if pf.wants("resourcetype") {
        props.push(DavProp::raw("resourcetype", "<D:collection/>"));
    }
    if pf.wants("displayname") {
        props.push(DavProp::text("displayname", ""));
    }
    if pf.wants("getlastmodified") {
        let s = stat.modified_at.format("%a, %d %b %Y %H:%M:%S GMT");
        props.push(DavProp::text("getlastmodified", s.to_string()));
    }
    if pf.wants("getetag") {
        // Changes when a folder is added or removed, or one changes.
        props.push(DavProp::text(
            "getetag",
            etag(count as u64, stat.modified_at),
        ));
    }
    let resource = NcResource {
        storage_id: Uuid::nil(),
        path: user_root,
        stat,
        is_collection: true,
        permissions: "G",
    };
    nc_props::push(&mut props, pf, &resource);
    DavResponse {
        href: format!("{}/", crate::web::index::encode_path(user_root)),
        missing: pf.missing(&props),
        props,
        status: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_path_safe_and_unique_in_order() {
        assert_eq!(sanitize(" a/b\\c\n "), "a_b_c_");
        assert_eq!(sanitize(".."), "_");
        assert_eq!(sanitize(""), "_");
        assert_eq!(
            unique_names(["Photos", "Photos", "a/b", "a_b", "Photos"].into_iter()),
            ["Photos", "Photos (2)", "a_b", "a_b (2)", "Photos (3)"]
        );
    }

    #[test]
    fn a_share_root_is_named_with_its_leaf_even_alone() {
        assert_eq!(folder_base("Photos", ""), "Photos");
        assert_eq!(folder_base("Photos", "family"), "Photos (family)");
        assert_eq!(folder_base("Photos", "a/b/2024"), "Photos (2024)");
    }

    #[test]
    fn nested_share_roots_collapse_to_the_outermost() {
        let roots = ["a/b", "a", "ab", "a/b/c", "x"].map(String::from);
        assert_eq!(outermost(roots.into_iter()), ["a", "ab", "x"]);
        let whole = ["", "a"].map(String::from);
        assert_eq!(outermost(whole.into_iter()), [""]);
    }
}
