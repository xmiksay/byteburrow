//! Shares as an auth scope (ADR 0016 decision 3): one extractor resolves
//! either *(principal, storage id)* — `/api/storage/{id}/…` — or
//! *(share token → share root, storage, permission)* — `/api/share/…` with
//! the token in the `X-Share-Token` header — so one handler per operation
//! serves owners, share recipients and token holders.
//!
//! Handlers only ever pass *client* paths through [`Scope::read`] /
//! [`Scope::write`], which validate them (`safe_path`, ADR 0005), map them to
//! a storage path and authorize them. For a token holder client paths are
//! share-relative, and [`Scope::client_path`] maps storage paths back, so the
//! share's location in the storage is never revealed. A path reached only
//! through a share — token or recipient — must also *resolve* inside the
//! share root (a symlink in it does not widen the share).

use crate::auth::Auth;
use crate::entity::entry::{self, EntryType};
use crate::entity::shared;
use crate::storage::{DirectoryEntry, PathAccess, Storage};
use crate::web::content::read_err;
use crate::web::storage::storage_lookup_err;
use crate::web::{
    ApiError, AppState, bad_request, forbidden, not_found_msg, rate_limit,
    require_storage_path_write_access, safe_path, storage_path_access, unauthorized_msg,
};
use axum::extract::{FromRequestParts, RawPathParams};
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter};
use std::sync::Arc;
use uuid::Uuid;

/// Header carrying a public share token on `/api/share/…` (never a cookie, so
/// there is no CSRF surface).
pub const SHARE_TOKEN_HEADER: &str = "x-share-token";

fn share_root_err() -> ApiError {
    bad_request("Cannot modify the share root")
}

/// Who is asking, and over which part of which storage.
pub struct Scope {
    pub storage: Storage,
    kind: Kind,
}

enum Kind {
    /// Logged-in principal: owners, group members, recipients, admins.
    User(Auth),
    /// Public-link token: confined to the share's subtree.
    Token {
        share: shared::Model,
        /// Storage path of the shared entry, slash-trimmed.
        root: String,
        /// Basename of the shared entry.
        name: String,
        /// `File` or `Directory` (from the entry row; no filesystem access).
        root_type: EntryType,
    },
}

impl Scope {
    /// Scope of a logged-in caller on storage `storage_id`.
    pub async fn for_user(
        auth: Auth,
        storage_id: Uuid,
        db: &DatabaseConnection,
    ) -> Result<Self, ApiError> {
        let storage = Storage::find_by_id(db, storage_id)
            .await
            .map_err(|e| storage_lookup_err(e, storage_id))?;
        Ok(Self {
            storage,
            kind: Kind::User(auth),
        })
    }

    /// Scope of a public share token (a share identifier stored plain, not a
    /// secret — ADR 0016). 404 for an unknown token, 410 once the share has
    /// expired.
    pub async fn for_token(token: &str, db: &DatabaseConnection) -> Result<Self, ApiError> {
        let share = shared::Entity::find()
            .filter(shared::Column::Token.eq(token))
            .one(db)
            .await?
            .ok_or_else(|| not_found_msg("Share not found"))?;
        if share.is_expired(chrono::Utc::now()) {
            return Err(ApiError::Gone {
                msg: "Share has expired".to_string(),
            });
        }
        let root_entry = entry::Entity::find_by_id(share.path_id)
            .one(db)
            .await?
            .ok_or_else(|| not_found_msg("Share not found"))?;
        let storage = Storage::find_by_id(db, root_entry.storage_id).await?;
        let root = root_entry.path.trim_matches('/').to_string();
        let name = root.rsplit('/').next().unwrap_or_default().to_string();
        Ok(Self {
            storage,
            kind: Kind::Token {
                share,
                root,
                name,
                root_type: root_entry.entry_type,
            },
        })
    }

    /// The logged-in principal; `None` for a token holder.
    pub fn auth(&self) -> Option<&Auth> {
        match &self.kind {
            Kind::User(auth) => Some(auth),
            Kind::Token { .. } => None,
        }
    }

    /// The share behind a token scope, with the shared entry's type.
    pub fn share(&self) -> Option<(&shared::Model, EntryType)> {
        match &self.kind {
            Kind::User(_) => None,
            Kind::Token {
                share, root_type, ..
            } => Some((share, *root_type)),
        }
    }

    /// Human label of the scope's root: the storage name, or the shared
    /// entry's basename for a token holder.
    pub fn label(&self) -> &str {
        match &self.kind {
            Kind::User(_) => &self.storage.model.name,
            Kind::Token { name, .. } => name,
        }
    }

    /// Validate a client path and map it to a storage path (no authz).
    fn storage_path(&self, client: &str) -> Result<String, ApiError> {
        safe_path::validate(client)?;
        let client = client.trim_matches('/');
        Ok(match &self.kind {
            Kind::User(_) => client.to_string(),
            Kind::Token { root, .. } if root.is_empty() => client.to_string(),
            Kind::Token { root, .. } if client.is_empty() => root.clone(),
            Kind::Token { root, .. } => format!("{root}/{client}"),
        })
    }

    /// Map a storage path inside the scope back to the client's view.
    pub fn client_path(&self, storage_path: &str) -> String {
        let path = storage_path.trim_matches('/');
        match &self.kind {
            Kind::Token { root, .. } if !root.is_empty() => {
                if path == root {
                    return String::new();
                }
                match path
                    .strip_prefix(root.as_str())
                    .and_then(|r| r.strip_prefix('/'))
                {
                    Some(rest) => rest.to_string(),
                    // Fail closed: a path outside the share never reveals
                    // where the share lives in the storage.
                    None => {
                        tracing::warn!("client_path called with a path outside the share root");
                        path.rsplit('/').next().unwrap_or_default().to_string()
                    }
                }
            }
            _ => path.to_string(),
        }
    }

    /// Refuse a token path that a symlink resolves outside the share root.
    async fn confine(&self, path: &str) -> Result<(), ApiError> {
        let Kind::Token { root, .. } = &self.kind else {
            return Ok(());
        };
        match self.storage.resolves_within(root, path).await {
            Ok(true) => Ok(()),
            Ok(false) => Err(bad_request("Invalid path")),
            Err(e) => Err(read_err(e)),
        }
    }

    /// Authorize reading `client` and return its storage path.
    pub async fn read(&self, client: &str, db: &DatabaseConnection) -> Result<String, ApiError> {
        Ok(self.read_bounded(client, db).await?.0)
    }

    /// [`Self::read`], plus how the caller reaches it — what a listing of it
    /// is bounded by: the share when access comes only from a share (token or
    /// recipient), else the whole storage.
    pub async fn read_bounded(
        &self,
        client: &str,
        db: &DatabaseConnection,
    ) -> Result<(String, PathAccess), ApiError> {
        let path = self.storage_path(client)?;
        let access = match &self.kind {
            Kind::User(auth) => {
                storage_path_access(auth, &self.storage.model, &path, false, db).await?
            }
            Kind::Token { root, .. } => {
                self.confine(&path).await?;
                PathAccess::Share(root.clone())
            }
        };
        Ok((path, access))
    }

    /// Authorize writing `client` and return its storage path.
    pub async fn write(&self, client: &str, db: &DatabaseConnection) -> Result<String, ApiError> {
        let path = self.storage_path(client)?;
        match &self.kind {
            Kind::User(auth) => {
                require_storage_path_write_access(auth, &self.storage.model, &path, db).await?;
            }
            Kind::Token { share, .. } if !share.can_write => {
                return Err(forbidden("This share does not allow write access"));
            }
            Kind::Token { .. } => self.confine(&path).await?,
        }
        Ok(path)
    }

    /// [`Self::write`] for removing or moving an entry (or moving onto it):
    /// nobody whose access comes only from a share may remove or move that
    /// share's root (it would end the share). For a token holder that is the
    /// empty client path; a logged-in caller must also be able to write the
    /// parent directory, which a recipient cannot when the path is the root
    /// of the share granting access.
    pub async fn write_entry(
        &self,
        client: &str,
        db: &DatabaseConnection,
    ) -> Result<String, ApiError> {
        if matches!(self.kind, Kind::Token { .. }) && client.trim_matches('/').is_empty() {
            return Err(share_root_err());
        }
        let path = self.write(client, db).await?;
        if let Kind::User(auth) = &self.kind
            && !path.is_empty()
        {
            let parent = path.rsplit_once('/').map_or("", |(parent, _)| parent);
            match require_storage_path_write_access(auth, &self.storage.model, parent, db).await {
                Ok(()) => {}
                Err(ApiError::Forbidden { .. }) => return Err(share_root_err()),
                Err(e) => return Err(e),
            }
        }
        Ok(path)
    }

    /// Strip what a token holder must not learn from a listed entry: ids of
    /// the storage, the entry and its parent (the share root's id for
    /// top-level entries) and the owner's user and group. Paths are mapped
    /// share-relative for every scope.
    pub fn client_entry(&self, mut e: DirectoryEntry) -> DirectoryEntry {
        e.path = self.client_path(&e.path);
        if matches!(self.kind, Kind::Token { .. }) {
            e.id = None;
            e.storage_id = None;
            e.user_id = None;
            e.group_id = None;
            e.parent_id = None;
        }
        e
    }

    /// The storage id, for a logged-in caller only.
    pub fn storage_id(&self) -> Option<Uuid> {
        self.auth().map(|_| self.storage.model.id)
    }
}

/// `{id}` in the route → logged-in scope on that storage; otherwise the
/// `X-Share-Token` header → token scope.
impl FromRequestParts<Arc<AppState>> for Scope {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<AppState>,
    ) -> Result<Self, Self::Rejection> {
        let params = RawPathParams::from_request_parts(parts, state)
            .await
            .map_err(IntoResponse::into_response)?;
        if let Some((_, id)) = params.iter().find(|(k, _)| *k == "id") {
            let id: Uuid = id
                .parse()
                .map_err(|_| bad_request("Invalid storage id").into_response())?;
            let auth = Auth::from_request_parts(parts, state)
                .await
                .map_err(IntoResponse::into_response)?;
            return Self::for_user(auth, id, &state.db)
                .await
                .map_err(IntoResponse::into_response);
        }
        let token = parts
            .headers
            .get(SHARE_TOKEN_HEADER)
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| unauthorized_msg("X-Share-Token header required").into_response())?;
        let connect_info = parts
            .extensions
            .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
            .map(|ci| ci.0);
        let lookup = Self::for_token(token, &state.db);
        rate_limit::share_token_lookup(&parts.headers, connect_info, lookup).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entity::storage;

    fn token_scope(root: &str) -> Scope {
        let now = chrono::Utc::now();
        Scope {
            storage: Storage::new(storage::Model {
                id: Uuid::from_u128(1),
                name: "s".into(),
                description: None,
                path: "/srv".into(),
                default_user: Uuid::from_u128(1),
                default_group: Uuid::from_u128(1),
                ignore_patterns: String::new(),
                ..Default::default()
            }),
            kind: Kind::Token {
                share: shared::Model {
                    id: Uuid::from_u128(1),
                    path_id: Uuid::from_u128(1),
                    owner_id: Uuid::from_u128(1),
                    token: None,
                    can_write: false,
                    user_ids: vec![],
                    group_ids: vec![],
                    expires_at: None,
                    created_at: now,
                },
                root: root.to_string(),
                name: root.rsplit('/').next().unwrap_or_default().to_string(),
                root_type: EntryType::Directory,
            },
        }
    }

    #[test]
    fn token_paths_are_share_relative() {
        let s = token_scope("photos/2024");
        assert_eq!(s.storage_path("").expect("root"), "photos/2024");
        assert_eq!(
            s.storage_path("/a/b.jpg").expect("p"),
            "photos/2024/a/b.jpg"
        );
        assert_eq!(s.client_path("photos/2024/a/b.jpg"), "a/b.jpg");
        assert_eq!(s.client_path("photos/2024"), "");
        // Outside the root (or only sharing a name prefix) fails closed.
        assert_eq!(s.client_path("photos/2024b/c.jpg"), "c.jpg");
        assert_eq!(s.client_path("secret/x.txt"), "x.txt");
        assert_eq!(s.label(), "2024");
        // A whole-storage share has an empty root.
        let s = token_scope("");
        assert_eq!(s.storage_path("x").expect("p"), "x");
        assert_eq!(s.client_path("x"), "x");
    }

    #[test]
    fn dot_segments_are_rejected_before_mapping() {
        let s = token_scope("shared");
        for p in ["..", "../secret", "a/../../x", "./a", "a\0b"] {
            assert!(s.storage_path(p).is_err(), "{p:?}");
        }
    }

    #[tokio::test]
    async fn read_only_token_cannot_write_or_touch_its_root() {
        // No DB access happens on these paths: the decision is made before.
        let db = sea_orm::DatabaseConnection::default();
        let s = token_scope("shared");
        assert!(matches!(
            s.write("a.txt", &db).await,
            Err(ApiError::Forbidden { .. })
        ));
        assert!(matches!(
            s.write_entry("", &db).await,
            Err(ApiError::BadRequest { .. })
        ));
    }
}
