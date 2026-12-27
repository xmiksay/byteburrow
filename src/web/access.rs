//! Content reached by hash — photos, faces, meta, thumbnails (#109, ADR 0005
//! / 0016): what a logged-in caller may see or change of content that is
//! addressed by its hash rather than by a storage path.
//!
//! A storage the caller owns, or whose default group they are in, is reached
//! whole (read and write); an admin reaches everything. A storage reached only
//! through shares is reached **only under the roots of the caller's unexpired
//! shares** (as a recipient by user or group) — the same subtree rule as for
//! paths. A hash is reachable iff some `entry` row carrying it is.
//!
//! The rule runs in SQL ([`ContentAccess::entry_filter`] /
//! [`ContentAccess::hash_filter`]: a path-prefix match of `entry.path` on the
//! share roots, bound as three arrays, so no id list grows with the data).
//! Entry rows hold real storage paths, but a symlink inside a share is indexed
//! at its own path with its target's content: like path access (`Scope`), an
//! entry reached only through a share must also *resolve* inside the share
//! root ([`ContentAccess::first_reachable`]). Listings apply that check to the
//! rows they return; a paginated face list counts its `total` by the SQL rule.

use crate::auth::Auth;
use crate::entity::{entry, shared, storage};
use crate::storage::Storage;
use crate::web::{ApiError, forbidden, user_group_ids};
use sea_orm::sea_query::{Condition, Expr, SimpleExpr};
use sea_orm::{
    ColumnTrait, DatabaseConnection, EntityTrait, JoinType, QueryFilter, QuerySelect,
    RelationTrait, Value,
};
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};

/// The root of a share the caller receives, in a storage they do not reach
/// whole.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareRoot {
    pub storage_id: i32,
    /// Storage path of the shared entry, slash-trimmed (`""` = whole storage).
    pub path: String,
    pub can_write: bool,
}

/// What content a logged-in caller reaches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContentAccess {
    /// Admin: everything, including content no entry references.
    All,
    /// Whole storages (owner, default group) plus share subtrees elsewhere.
    Scoped {
        full: Vec<i32>,
        roots: Vec<ShareRoot>,
    },
}

impl ContentAccess {
    /// The caller's access: two queries (storages, shares) after the groups.
    pub async fn load(auth: &Auth, db: &DatabaseConnection) -> Result<Self, ApiError> {
        if auth.user.admin {
            return Ok(Self::All);
        }
        let user_id = auth.user.id;
        let groups = user_group_ids(db, user_id).await?;
        let full: Vec<i32> = storage::Entity::find()
            .filter(
                Condition::any()
                    .add(storage::Column::DefaultUser.eq(user_id))
                    .add(storage::Column::DefaultGroup.is_in(groups.clone())),
            )
            .select_only()
            .column(storage::Column::Id)
            .into_tuple()
            .all(db)
            .await?;

        let now = chrono::Utc::now().naive_utc();
        let shares: Vec<(i32, String, bool)> = shared::Entity::find()
            .join(JoinType::InnerJoin, shared::Relation::Path.def())
            .filter(
                Condition::any()
                    .add(shared::Column::ExpiresAt.is_null())
                    .add(shared::Column::ExpiresAt.gt(now)),
            )
            .filter(
                Condition::any()
                    .add(Expr::cust_with_expr("$1 = ANY(shared.user_ids)", user_id))
                    .add(Expr::cust_with_expr("shared.group_ids && $1", groups)),
            )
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
        Ok(Self::Scoped { full, roots })
    }

    /// The share roots that count (only writable ones for `write`).
    fn roots(&self, write: bool) -> impl Iterator<Item = &ShareRoot> {
        let roots: &[ShareRoot] = match self {
            Self::All => &[],
            Self::Scoped { roots, .. } => roots,
        };
        roots.iter().filter(move |r| !write || r.can_write)
    }

    /// SQL over `"entry"` rows the caller may read (`write`: change), or
    /// `None` when nothing is filtered (admin).
    fn entry_sql(&self, write: bool) -> Option<(String, Vec<Value>)> {
        let Self::Scoped { full, .. } = self else {
            return None;
        };
        let roots: Vec<&ShareRoot> = self.roots(write).collect();
        let sids: Vec<i32> = roots.iter().map(|r| r.storage_id).collect();
        let paths: Vec<String> = roots.iter().map(|r| r.path.clone()).collect();
        let pats: Vec<String> = roots.iter().map(|r| like_prefix(&r.path)).collect();
        let sql = r#"("entry"."storage_id" = ANY($1) OR EXISTS (SELECT 1 FROM unnest($2::int4[], $3::text[], $4::text[]) AS r(sid, root, pat) WHERE "entry"."storage_id" = r.sid AND (r.root = '' OR "entry"."path" = r.root OR "entry"."path" LIKE r.pat)))"#;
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

    /// Filter on a hash column (e.g. `"face_reference"."hash"`): some entry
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
    /// the share pointing elsewhere does not count). Unreadable storages
    /// count as unreachable.
    pub async fn first_reachable<'a>(
        &self,
        candidates: impl IntoIterator<Item = &'a entry::Model>,
        write: bool,
        db: &DatabaseConnection,
    ) -> Result<Option<&'a entry::Model>, ApiError> {
        let Self::Scoped { full, .. } = self else {
            return Ok(candidates.into_iter().next());
        };
        let mut storages: HashMap<i32, Storage> = HashMap::new();
        for e in candidates {
            if full.contains(&e.storage_id) {
                return Ok(Some(e));
            }
            for root in self
                .roots(write)
                .filter(|r| r.storage_id == e.storage_id && covers(&r.path, &e.path))
            {
                let wrapper = match storages.entry(e.storage_id) {
                    Entry::Occupied(o) => o.into_mut(),
                    Entry::Vacant(v) => {
                        match storage::Entity::find_by_id(e.storage_id).one(db).await? {
                            Some(model) => v.insert(Storage::new(model)),
                            None => break,
                        }
                    }
                };
                match wrapper.resolves_within(&root.path, &e.path).await {
                    Ok(true) => return Ok(Some(e)),
                    Ok(false) => {}
                    Err(err) => {
                        tracing::warn!(storage_id = e.storage_id, error = %err, "share root unresolvable");
                    }
                }
            }
        }
        Ok(None)
    }

    /// Of `hashes` (already passing [`Self::hash_filter`]), those the caller
    /// really reaches ([`Self::first_reachable`]); `None` when every one is
    /// (no share root is involved). One query over at most `hashes.len()`
    /// hashes — callers pass one page.
    pub async fn reachable_hashes(
        &self,
        hashes: &[Vec<u8>],
        write: bool,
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
            if self.first_reachable(entries, write, db).await?.is_some() {
                reachable.insert(hash.clone());
            }
        }
        Ok(Some(reachable))
    }

    /// 403 unless the caller reaches `hash` (`write`: may change what hangs
    /// on it — tags, faces). An admin always does.
    pub async fn require_hash(
        &self,
        hash: &[u8],
        write: bool,
        db: &DatabaseConnection,
    ) -> Result<(), ApiError> {
        let Some(filter) = self.entry_filter(write) else {
            return Ok(());
        };
        let candidates = entry::Entity::find()
            .filter(entry::Column::Hash.eq(hash.to_vec()))
            .filter(filter)
            .all(db)
            .await?;
        match self.first_reachable(&candidates, write, db).await? {
            Some(_) => Ok(()),
            None => Err(forbidden("Access denied to this content")),
        }
    }
}

/// [`ContentAccess::require_hash`] for one request.
pub async fn require_hash_access(
    auth: &Auth,
    hash: &[u8],
    write: bool,
    db: &DatabaseConnection,
) -> Result<(), ApiError> {
    ContentAccess::load(auth, db)
        .await?
        .require_hash(hash, write, db)
        .await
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
mod tests {
    use super::*;
    use sea_orm::sea_query::{PostgresQueryBuilder, Query};

    #[test]
    fn covers_matches_whole_segments_only() {
        assert!(covers("", "anything/at/all"));
        assert!(covers("docs", "docs"));
        assert!(covers("docs", "docs/a.pdf"));
        assert!(!covers("docs", "docsx/a.pdf"));
        assert!(!covers("docs/a", "docs"));
    }

    #[test]
    fn like_prefix_escapes_wildcards() {
        assert_eq!(like_prefix("docs"), "docs/%");
        assert_eq!(like_prefix("100%_x"), r"100\%\_x/%");
        assert_eq!(like_prefix(r"a\b"), r"a\\b/%");
    }

    fn scoped(write_root: bool) -> ContentAccess {
        ContentAccess::Scoped {
            full: vec![1],
            roots: vec![
                ShareRoot {
                    storage_id: 2,
                    path: "ro".into(),
                    can_write: false,
                },
                ShareRoot {
                    storage_id: 2,
                    path: "rw".into(),
                    can_write: write_root,
                },
            ],
        }
    }

    #[test]
    fn write_filter_binds_only_writable_roots() {
        let render = |e: SimpleExpr| {
            Query::select()
                .expr(Expr::val(1))
                .and_where(e)
                .to_string(PostgresQueryBuilder)
        };
        let a = scoped(true);
        let read = render(a.entry_filter(false).expect("scoped"));
        assert!(read.contains("'ro'") && read.contains("'rw/%'"), "{read}");
        let write = render(a.entry_filter(true).expect("scoped"));
        assert!(!write.contains("'ro'") && write.contains("'rw'"), "{write}");
        let none = render(scoped(false).entry_filter(true).expect("scoped"));
        assert!(!none.contains("'rw'"), "{none}");
        let hash = render(
            a.hash_filter(r#""face_reference"."hash""#, false)
                .expect("scoped"),
        );
        assert!(
            hash.starts_with(r#"SELECT 1 WHERE EXISTS (SELECT 1 FROM "entry""#),
            "{hash}"
        );
        assert!(ContentAccess::All.entry_filter(false).is_none());
    }
}
