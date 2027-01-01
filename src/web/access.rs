//! Content reached by hash — photos, faces, meta (#109, ADR 0005 / 0016;
//! thumbnails are public by hash since #119): what a logged-in caller may
//! see or change of content that is addressed by its hash rather than by a
//! storage path.
//!
//! A storage the caller owns, or whose default group they are in, is reached
//! whole (read and write); an admin reaches everything. A storage reached only
//! through shares is reached **only under the roots of the caller's unexpired
//! shares** (as a recipient by user or group, [`received_shares`]) — the same
//! subtree rule as for paths. A hash is reachable iff some `entry` row
//! carrying it is.
//!
//! The rule runs in SQL ([`ContentAccess::entry_filter`] /
//! [`ContentAccess::hash_filter`]: a path-prefix match of `entry.path` on the
//! share roots, bound as three arrays, so no id list grows with the data).
//! Entry rows hold real storage paths, but a symlink inside a share is indexed
//! at its own path with its target's content: like path access (`Scope`), an
//! entry reached only through a share must also *resolve* inside the share
//! root ([`ContentAccess::first_reachable`], each root resolved once per
//! request; by storage path alone in a storage following external symlinks,
//! ADR 0023). Listings apply that check to the rows they return; a paginated
//! face list counts its `total` by the SQL rule, so a page may come back
//! short. A real I/O error resolving a share root (or an entry below it) is
//! a 500 in a single-item check or a face mutation (naming a cluster too)
//! and, in a listing, logged with that root (or entry) skipped
//! ([`OnIoError`]); EACCES only hides what it guards.

use uuid::Uuid;
mod resolve;

pub use resolve::{OnIoError, RootCache};

use crate::auth::Auth;
use crate::entity::{entry, shared, storage};
use crate::web::{ApiError, forbidden, user_group_ids};
use sea_orm::sea_query::{Condition, Expr, SimpleExpr};
use sea_orm::{
    ColumnTrait, DatabaseConnection, EntityTrait, JoinType, QueryFilter, QuerySelect,
    RelationTrait, Select, Value,
};
use std::collections::{HashMap, HashSet};

/// The unexpired shares `user_id` receives — named in `user_ids`, or one of
/// `groups` in `group_ids` — joined to their shared `entry`. The one place
/// that rule is written (content access and path access build on it).
pub fn received_shares(user_id: Uuid, groups: &[Uuid]) -> Select<shared::Entity> {
    let now = chrono::Utc::now();
    shared::Entity::find()
        .join(JoinType::InnerJoin, shared::Relation::Path.def())
        .filter(
            Condition::any()
                .add(shared::Column::ExpiresAt.is_null())
                .add(shared::Column::ExpiresAt.gt(now)),
        )
        .filter(
            Condition::any()
                .add(Expr::cust_with_expr("$1 = ANY(shared.user_ids)", user_id))
                .add(Expr::cust_with_expr(
                    "shared.group_ids && $1",
                    groups.to_vec(),
                )),
        )
}

/// Storages `user_id` (in `groups`) reaches whole: owner or default group.
pub(crate) fn whole_storages(user_id: Uuid, groups: &[Uuid]) -> Condition {
    Condition::any()
        .add(storage::Column::DefaultUser.eq(user_id))
        .add(storage::Column::DefaultGroup.is_in(groups.to_vec()))
}

/// The root of a share the caller receives, in a storage they do not reach
/// whole.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareRoot {
    pub storage_id: Uuid,
    /// Storage path of the shared entry, slash-trimmed (`""` = whole storage).
    pub path: String,
    pub can_write: bool,
}

/// What content a logged-in caller reaches; loaded once per request.
#[derive(Debug)]
pub enum ContentAccess {
    /// Admin: everything, including content no entry references.
    All,
    /// Whole storages (owner, default group) plus share subtrees elsewhere.
    Scoped {
        full: Vec<Uuid>,
        roots: Vec<ShareRoot>,
        /// Share roots resolved so far in this request.
        resolved: RootCache,
    },
}

impl ContentAccess {
    /// The caller's access: two queries (storages, shares) after the groups.
    pub async fn load(auth: &Auth, db: &DatabaseConnection) -> Result<Self, ApiError> {
        if auth.user.admin {
            return Ok(Self::All);
        }
        let groups = user_group_ids(db, auth.user.id).await?;
        Self::load_scoped(auth.user.id, &groups, db).await
    }

    async fn load_scoped(
        user_id: Uuid,
        groups: &[Uuid],
        db: &DatabaseConnection,
    ) -> Result<Self, ApiError> {
        let full: Vec<Uuid> = storage::Entity::find()
            .filter(whole_storages(user_id, groups))
            .select_only()
            .column(storage::Column::Id)
            .into_tuple()
            .all(db)
            .await?;
        let shares: Vec<(Uuid, String, bool)> = received_shares(user_id, groups)
            .select_only()
            .column(entry::Column::StorageId)
            .column(entry::Column::Path)
            .column(shared::Column::CanWrite)
            .into_tuple()
            .all(db)
            .await?;
        let mut roots: Vec<ShareRoot> = shares
            .into_iter()
            .filter(|(storage_id, _, _)| !full.contains(storage_id))
            .map(|(storage_id, path, can_write)| ShareRoot {
                storage_id,
                path: path.trim_matches('/').to_string(),
                can_write,
            })
            .collect();
        roots.sort_by(|a, b| {
            (a.storage_id, &a.path, !a.can_write).cmp(&(b.storage_id, &b.path, !b.can_write))
        });
        roots.dedup_by(|b, a| a.storage_id == b.storage_id && a.path == b.path);
        Ok(Self::Scoped {
            full,
            roots,
            resolved: RootCache::default(),
        })
    }

    /// The share roots that count (only writable ones for `write`).
    fn roots(&self, write: bool) -> impl Iterator<Item = &ShareRoot> {
        let roots: &[ShareRoot] = match self {
            Self::All => &[],
            Self::Scoped { roots, .. } => roots,
        };
        writable(roots, write)
    }

    /// SQL over `"entry"` rows the caller may read (`write`: change), or
    /// `None` when nothing is filtered (admin).
    fn entry_sql(&self, write: bool) -> Option<(String, Vec<Value>)> {
        let Self::Scoped { full, .. } = self else {
            return None;
        };
        let roots: Vec<&ShareRoot> = self.roots(write).collect();
        let sids: Vec<Uuid> = roots.iter().map(|r| r.storage_id).collect();
        let paths: Vec<String> = roots.iter().map(|r| r.path.clone()).collect();
        let pats: Vec<String> = roots.iter().map(|r| like_prefix(&r.path)).collect();
        let sql = r#"("entry"."storage_id" = ANY($1) OR EXISTS (SELECT 1 FROM unnest($2::uuid[], $3::text[], $4::text[]) AS r(sid, root, pat) WHERE "entry"."storage_id" = r.sid AND (r.root = '' OR "entry"."path" = r.root OR "entry"."path" LIKE r.pat)))"#;
        Some((
            sql.to_string(),
            vec![full.clone().into(), sids.into(), paths.into(), pats.into()],
        ))
    }

    /// Filter on `entry` rows the caller may read (`write`: change); `None`
    /// for an admin.
    pub fn entry_filter(&self, write: bool) -> Option<SimpleExpr> {
        self.entry_sql(write)
            .map(|(sql, values)| Expr::cust_with_values(sql, values))
    }

    /// Filter on a hash column (e.g. `"face"."hash"`): some entry
    /// the caller may read (`write`: change) carries it. `None` for an admin.
    pub fn hash_filter(&self, hash_column: &str, write: bool) -> Option<SimpleExpr> {
        self.entry_sql(write).map(|(sql, values)| {
            Expr::cust_with_values(
                format!(
                    r#"EXISTS (SELECT 1 FROM "entry" WHERE "entry"."hash" = {hash_column} AND {sql})"#
                ),
                values,
            )
        })
    }

    /// The first of `candidates` — rows that passed [`Self::entry_filter`] —
    /// the caller really reaches: any for an admin, one in a whole storage,
    /// or one under a share root that also resolves inside it (a symlink in
    /// the share pointing elsewhere does not count). A share root that is
    /// gone or unresolvable reaches nothing; a real I/O error resolving one
    /// is handled by `on_err`.
    pub async fn first_reachable<'a>(
        &mut self,
        candidates: impl IntoIterator<Item = &'a entry::Model>,
        write: bool,
        on_err: OnIoError,
        db: &DatabaseConnection,
    ) -> Result<Option<&'a entry::Model>, ApiError> {
        let Self::Scoped {
            full,
            roots,
            resolved,
        } = self
        else {
            return Ok(candidates.into_iter().next());
        };
        for e in candidates {
            if full.contains(&e.storage_id) {
                return Ok(Some(e));
            }
            for root in writable(roots, write)
                .filter(|r| r.storage_id == e.storage_id && covers(&r.path, &e.path))
            {
                if resolved
                    .within(e.storage_id, &root.path, &e.path, on_err, db)
                    .await?
                {
                    return Ok(Some(e));
                }
            }
        }
        Ok(None)
    }

    /// Of `hashes` (already passing [`Self::hash_filter`]), those the caller
    /// really reaches ([`Self::first_reachable`]); `None` when every one is
    /// (no share root is involved). One query over at most `hashes.len()`
    /// hashes — callers pass one page. A real I/O error is handled by
    /// `on_err`: [`OnIoError::Skip`] in a listing, [`OnIoError::Fail`] when
    /// the hashes are about to be changed (naming a cluster).
    pub async fn reachable_hashes(
        &mut self,
        hashes: &[Vec<u8>],
        write: bool,
        on_err: OnIoError,
        db: &DatabaseConnection,
    ) -> Result<Option<HashSet<Vec<u8>>>, ApiError> {
        if self.roots(write).next().is_none() || hashes.is_empty() {
            return Ok(None);
        }
        let mut find = entry::Entity::find().filter(entry::Column::Hash.is_in(hashes.to_vec()));
        if let Some(f) = self.entry_filter(write) {
            find = find.filter(f);
        }
        let mut by_hash: HashMap<Vec<u8>, Vec<entry::Model>> = HashMap::new();
        for e in find.all(db).await? {
            if let Some(h) = e.hash.clone() {
                by_hash.entry(h).or_default().push(e);
            }
        }
        let mut reachable = HashSet::new();
        for (hash, entries) in &by_hash {
            if self
                .first_reachable(entries, write, on_err, db)
                .await?
                .is_some()
            {
                reachable.insert(hash.clone());
            }
        }
        Ok(Some(reachable))
    }

    /// Whether the caller reaches `hash` (`write`: may change what hangs on
    /// it — tags, faces). An admin always does. A single-item check: a real
    /// I/O error is a 500 ([`OnIoError::Fail`]).
    pub async fn reaches_hash(
        &mut self,
        hash: &[u8],
        write: bool,
        db: &DatabaseConnection,
    ) -> Result<bool, ApiError> {
        let Some(filter) = self.entry_filter(write) else {
            return Ok(true);
        };
        let candidates = entry::Entity::find()
            .filter(entry::Column::Hash.eq(hash.to_vec()))
            .filter(filter)
            .all(db)
            .await?;
        Ok(self
            .first_reachable(&candidates, write, OnIoError::Fail, db)
            .await?
            .is_some())
    }

    /// 403 unless [`Self::reaches_hash`].
    pub async fn require_hash(
        &mut self,
        hash: &[u8],
        write: bool,
        db: &DatabaseConnection,
    ) -> Result<(), ApiError> {
        if self.reaches_hash(hash, write, db).await? {
            Ok(())
        } else {
            Err(forbidden("Access denied to this content"))
        }
    }
}

/// [`ContentAccess::require_hash`] for one request. Fast path first: an
/// entry with `hash` in a storage the caller reaches whole (one query); the
/// share roots are loaded only when there is none.
pub async fn require_hash_access(
    auth: &Auth,
    hash: &[u8],
    write: bool,
    db: &DatabaseConnection,
) -> Result<(), ApiError> {
    if auth.user.admin {
        return Ok(());
    }
    let user_id = auth.user.id;
    let groups = user_group_ids(db, user_id).await?;
    let whole = entry::Entity::find()
        .join(JoinType::InnerJoin, entry::Relation::Storage.def())
        .filter(entry::Column::Hash.eq(hash.to_vec()))
        .filter(whole_storages(user_id, &groups))
        .one(db)
        .await?;
    if whole.is_some() {
        return Ok(());
    }
    ContentAccess::load_scoped(user_id, &groups, db)
        .await?
        .require_hash(hash, write, db)
        .await
}

/// The roots that count: all of them, or only writable ones for `write`.
fn writable(roots: &[ShareRoot], write: bool) -> impl Iterator<Item = &ShareRoot> {
    roots.iter().filter(move |r| !write || r.can_write)
}

/// `path` is the share root `root` or lies below it (`""` = whole storage).
fn covers(root: &str, path: &str) -> bool {
    root.is_empty()
        || path == root
        || path
            .strip_prefix(root)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// A `LIKE` pattern for the paths strictly below `root`: `%`, `_` and the
/// escape character `\` in the root match only themselves.
fn like_prefix(root: &str) -> String {
    let mut pat = String::with_capacity(root.len() + 2);
    for c in root.chars() {
        if matches!(c, '\\' | '%' | '_') {
            pat.push('\\');
        }
        pat.push(c);
    }
    pat.push_str("/%");
    pat
}

#[cfg(test)]
mod tests;
