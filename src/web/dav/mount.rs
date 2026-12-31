//! Where a storage appears in a DAV URL space. The same WebDAV handlers
//! serve two mounts: the gateway's `/dav/storage/{id}/…` (one storage per
//! URL) and the Nextcloud-compatible virtual root (ADR 0017), where each
//! storage — or, for a share recipient, each received share root — is a
//! top-level folder of `/remote.php/dav/files/{user}/`. A mount turns a
//! storage path into the `href` a client sees and a `Destination` URL back
//! into a storage path.

use axum::http::{HeaderMap, HeaderName};
use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};

use crate::storage::Storage;
use crate::web::index::encode_path;
use crate::web::{ApiError, bad_request, forbidden, safe_path};

const H_DESTINATION: HeaderName = HeaderName::from_static("destination");

/// Characters a URI never holds raw; an href naming one (a client that
/// cached an unencoded href) has them encoded before parsing. `%`, `?` and
/// `#` stay: they keep their URI meaning.
const NOT_IN_URI: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'<')
    .add(b'>')
    .add(b'\\')
    .add(b'^')
    .add(b'`')
    .add(b'{')
    .add(b'|')
    .add(b'}');

/// Why a write at the top level of the virtual root is refused (ADR 0017
/// decision 4).
pub const ROOT_READ_ONLY: &str = "The top level is read-only: it lists your storages. \
     Choose a folder inside a storage (e.g. /<storage>/Photos) as the upload folder.";

/// Which DAV dialect a mount speaks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Dialect {
    /// The `/dav/storage/{id}` gateway (ADR 0005).
    Gateway,
    /// The Nextcloud-compatible virtual root (ADR 0017): `oc:`/`nc:`
    /// properties, `OC-*` response headers. `user_root` is the decoded URL
    /// path of the virtual root (`/remote.php/dav/files/{user}` or
    /// `/remote.php/webdav`), no trailing slash.
    Nextcloud { user_root: String },
}

/// A storage (or a subtree of it) mounted at a URL path.
#[derive(Debug, Clone)]
pub struct DavMount {
    pub storage: Storage,
    /// Decoded URL path of the mount point, no trailing slash.
    root: String,
    /// Storage path the mount point shows (`""` = the storage root).
    prefix: String,
    pub dialect: Dialect,
}

impl DavMount {
    /// The gateway mount of a whole storage at `/dav/storage/{id}`.
    pub fn gateway(storage: Storage) -> Self {
        Self {
            root: format!("/dav/storage/{}", storage.model.id),
            prefix: String::new(),
            dialect: Dialect::Gateway,
            storage,
        }
    }

    /// The folder `name` of the Nextcloud virtual root at `user_root`,
    /// showing the storage path `prefix`.
    pub fn nextcloud(storage: Storage, user_root: &str, name: &str, prefix: &str) -> Self {
        Self {
            root: format!("{user_root}/{name}"),
            prefix: prefix.trim_matches('/').to_string(),
            dialect: Dialect::Nextcloud {
                user_root: user_root.to_string(),
            },
            storage,
        }
    }

    pub fn is_nextcloud(&self) -> bool {
        matches!(self.dialect, Dialect::Nextcloud { .. })
    }

    /// The mount point's own name (its last URL segment).
    pub fn name(&self) -> &str {
        self.root.rsplit('/').next().unwrap_or_default()
    }

    /// The storage path the mount point shows.
    pub fn prefix(&self) -> &str {
        &self.prefix
    }

    /// The storage path of `rel`, a path relative to the mount point.
    pub fn storage_path(&self, rel: &str) -> String {
        join(&self.prefix, rel)
    }

    /// The absolute, percent-encoded `href` of the storage path `path`; a
    /// collection ends in `/`.
    pub fn href(&self, path: &str, collection: bool) -> String {
        let path = path.trim_matches('/');
        let rel = match path.strip_prefix(self.prefix.as_str()) {
            Some(rest) if self.prefix.is_empty() || rest.is_empty() || rest.starts_with('/') => {
                rest.trim_start_matches('/')
            }
            _ => path,
        };
        let mut href = encode_path(&self.root);
        if !rel.is_empty() {
            href.push('/');
            href.push_str(&encode_path(rel));
        }
        if collection || rel.is_empty() {
            href.push('/');
        }
        href
    }

    /// The storage path an href of this mount names (a CalDAV/CardDAV
    /// multiget asks for objects by href): an absolute URI or path,
    /// percent-decoded and validated like a request path. Lenient on input:
    /// characters a URI cannot hold raw (a space, non-ASCII) are taken as
    /// themselves. `None` when it is malformed or lies outside the mount.
    pub fn path_of_href(&self, href: &str) -> Option<String> {
        let href = utf8_percent_encode(href, NOT_IN_URI).to_string();
        let path = safe_path::destination_path(href.as_bytes()).ok()?;
        let rest = path.strip_prefix(self.root.as_str())?;
        if !(rest.is_empty() || rest.starts_with('/')) {
            return None;
        }
        Some(self.storage_path(rest))
    }

    /// The storage path the `Destination` header (COPY/MOVE) names; it
    /// must lie in this mount.
    pub fn destination(&self, headers: &HeaderMap) -> Result<String, ApiError> {
        match &self.dialect {
            Dialect::Gateway => super::destination::parse(headers, self.storage.model.id),
            Dialect::Nextcloud { user_root } => {
                let raw = headers
                    .get(&H_DESTINATION)
                    .ok_or_else(|| bad_request("Destination header required"))?;
                let path = safe_path::destination_path(raw.as_bytes())?;
                let (name, rest) = split_virtual(&path, user_root)?;
                let own = self.root.strip_prefix(user_root.as_str()).unwrap_or("");
                if own.trim_start_matches('/') != name {
                    return Err(bad_request(
                        "COPY/MOVE between top-level folders is not supported",
                    ));
                }
                Ok(self.storage_path(rest))
            }
        }
    }
}

/// Split a decoded URL path under the virtual root `user_root` into the
/// top-level folder name and the path below it, which must not be empty:
/// the top level itself is read-only (403).
pub fn split_virtual<'a>(path: &'a str, user_root: &str) -> Result<(&'a str, &'a str), ApiError> {
    let below = path
        .strip_prefix(user_root)
        .filter(|rest| rest.is_empty() || rest.starts_with('/'))
        .ok_or_else(|| bad_request(format!("Destination must be under {user_root}/")))?;
    let below = below.trim_matches('/');
    match below.split_once('/') {
        Some((name, rest)) if !rest.trim_matches('/').is_empty() => {
            Ok((name, rest.trim_matches('/')))
        }
        _ => Err(forbidden(ROOT_READ_ONLY)),
    }
}

/// `prefix` + `/` + `rel`, either side possibly empty.
pub fn join(prefix: &str, rel: &str) -> String {
    let (prefix, rel) = (prefix.trim_matches('/'), rel.trim_matches('/'));
    match (prefix.is_empty(), rel.is_empty()) {
        (true, _) => rel.to_string(),
        (_, true) => prefix.to_string(),
        _ => format!("{prefix}/{rel}"),
    }
}

#[cfg(test)]
#[path = "mount_tests.rs"]
mod tests;
