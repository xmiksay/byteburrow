//! inotify watcher: reconciles changes made **outside** ByteBurrow into the
//! `entry` rows (ADR 0011). Changes made through ByteBurrow already went
//! through the write path; their echoes here find the rows up to date and
//! cost a `stat`. Rename halves are paired so a moved file or directory keeps
//! its rows — and with them shares and flags (`events.rs`). Watches never
//! follow symlinks, and a `notify` directory resolving outside the storage
//! root is not watched at all: what changes behind a symlink (a followed
//! external one included, ADR 0023) is reconciled by a scan only.

use uuid::Uuid;
mod events;

use crate::entity::{entry, storage};
use crate::storage::{Storage, is_temp_name};
use events::{Action, EventQueue};
use notify::{Event, RecommendedWatcher, RecursiveMode, Result as NotifyResult, Watcher};
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryTrait};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tracing::{debug, error, info, warn};

/// How often pending (unpaired / debounced) events are checked.
const TICK: Duration = Duration::from_millis(250);

/// Metadata for a watched directory entry.
struct WatchedEntry {
    storage: storage::Model,
    /// Absolute path being watched (storage root + entry path).
    abs_path: PathBuf,
}

pub struct InotifyHandler {
    db: Arc<DatabaseConnection>,
    watcher: Option<RecommendedWatcher>,
    /// entry_id -> watched entry metadata
    watched_entries: HashMap<Uuid, WatchedEntry>,
    /// Signal from the web layer that watched entries changed (H12).
    notify_reload: Arc<tokio::sync::Notify>,
    queue: EventQueue,
    /// Watch only this storage's `notify` directories ([`Self::only_storage`]);
    /// `None` (production) watches every storage.
    storage_filter: Option<Uuid>,
}

impl InotifyHandler {
    pub fn new(db: DatabaseConnection, notify_reload: Arc<tokio::sync::Notify>) -> Self {
        Self {
            db: Arc::new(db),
            watcher: None,
            watched_entries: HashMap::new(),
            notify_reload,
            queue: EventQueue::default(),
            storage_filter: None,
        }
    }

    /// Restrict the handler to one storage — for tests sharing a database
    /// with other suites, whose `notify` directories it must not reconcile.
    pub fn only_storage(mut self, storage_id: Uuid) -> Self {
        self.storage_filter = Some(storage_id);
        self
    }

    /// Start the inotify handler
    pub async fn run(mut self) {
        info!("Inotify handler started");

        let (tx, mut rx) = mpsc::unbounded_channel();

        let handler = move |res: NotifyResult<Event>| match res {
            Ok(event) => {
                if let Err(e) = tx.send(event) {
                    error!("Failed to send filesystem event: {}", e);
                }
            }
            Err(e) => error!("Filesystem watch error: {:?}", e),
        };
        // A recursive watch never enters a symlinked directory: changes
        // behind a followed external symlink are picked up by a scan only
        // (ADR 0023).
        let config = notify::Config::default().with_follow_symlinks(false);
        let watcher = match RecommendedWatcher::new(handler, config) {
            Ok(w) => w,
            Err(e) => {
                error!("Failed to create filesystem watcher: {}", e);
                return;
            }
        };

        self.watcher = Some(watcher);

        if let Err(e) = self.reload_watched_entries().await {
            error!("Failed to load initial watched entries: {}", e);
        }

        // H12: shrink the reload interval from 60s to 15s to reduce the
        // window where new watch dirs aren't watched.
        let mut reload_timer = tokio::time::interval(Duration::from_secs(15));
        let mut tick = tokio::time::interval(TICK);

        loop {
            tokio::select! {
                Some(event) = rx.recv() => {
                    debug!("Filesystem event: {:?}", event);
                    let actions = self.queue.push(&event, Instant::now());
                    self.apply(actions).await;
                }
                _ = tick.tick() => {
                    let actions = self.queue.due(Instant::now());
                    self.apply(actions).await;
                }
                _ = reload_timer.tick() => {
                    if let Err(e) = self.reload_watched_entries().await {
                        error!("Failed to reload watched entries: {}", e);
                    }
                }
                // H12: immediate reload when the web layer signals a change
                // (e.g. after `set_notify`).
                _ = self.notify_reload.notified() => {
                    info!("Notify-reload signal received; reloading watched entries");
                    if let Err(e) = self.reload_watched_entries().await {
                        error!("Failed to reload watched entries: {}", e);
                    }
                }
            }
        }
    }

    /// Reload the list of watched directory entries (notify=true) from the
    /// database and (un)watch accordingly.
    async fn reload_watched_entries(&mut self) -> Result<(), sea_orm::DbErr> {
        debug!("Reloading watched entries");

        let notify_entries = entry::Entity::find()
            .filter(entry::Column::Notify.eq(true))
            .filter(entry::Column::EntryType.eq(entry::EntryType::Directory))
            .apply_if(self.storage_filter, |q, id| {
                q.filter(entry::Column::StorageId.eq(id))
            })
            .all(self.db.as_ref())
            .await?;

        let mut new_watched: HashMap<Uuid, WatchedEntry> = HashMap::new();

        for entry_model in notify_entries {
            let Some(storage_model) = storage::Entity::find_by_id(entry_model.storage_id)
                .one(self.db.as_ref())
                .await?
            else {
                warn!(
                    "Storage {} not found for entry {}",
                    entry_model.storage_id, entry_model.id
                );
                continue;
            };

            // notify dereferences the watch root itself: a directory that
            // is, or lies behind, a followed external symlink would have
            // its target watched (ADR 0023: scan only).
            let outside = Storage::new(storage_model.clone())
                .resolves_outside_root(&entry_model.path)
                .await;
            match outside {
                Ok(false) => {}
                Ok(true) => {
                    warn!(
                        entry_id = %entry_model.id,
                        path = %entry_model.path,
                        "Not watching a directory outside the storage root; a scan picks up its changes"
                    );
                    continue;
                }
                Err(e) => {
                    error!("Failed to resolve watched entry {}: {}", entry_model.id, e);
                    continue;
                }
            }
            let base = PathBuf::from(&storage_model.path);
            let abs_path = if entry_model.path.is_empty() {
                base
            } else {
                base.join(&entry_model.path)
            };
            let watched = WatchedEntry {
                storage: storage_model,
                abs_path,
            };

            let already = self
                .watched_entries
                .get(&entry_model.id)
                .is_some_and(|w| w.abs_path == watched.abs_path);
            if already {
                new_watched.insert(entry_model.id, watched);
                continue;
            }

            if let Some(watcher) = &mut self.watcher {
                match watcher.watch(&watched.abs_path, RecursiveMode::Recursive) {
                    Ok(_) => {
                        info!(
                            "Watching entry {} at {}",
                            entry_model.id,
                            watched.abs_path.display()
                        );
                        new_watched.insert(entry_model.id, watched);
                    }
                    Err(e) => error!("Failed to watch entry {}: {}", entry_model.id, e),
                }
            }
        }

        if let Some(watcher) = &mut self.watcher {
            for (entry_id, watched) in &self.watched_entries {
                let moved = new_watched
                    .get(entry_id)
                    .is_none_or(|w| w.abs_path != watched.abs_path);
                if moved && let Err(e) = watcher.unwatch(&watched.abs_path) {
                    warn!("Failed to unwatch entry {}: {}", entry_id, e);
                }
            }
        }

        self.watched_entries = new_watched;
        Ok(())
    }

    /// The storage holding `path` and the path relative to its root, unless
    /// it is ignored or an in-flight upload.
    fn locate(&self, path: &Path) -> Option<(Storage, String)> {
        let watched = self
            .watched_entries
            .values()
            .filter(|w| path.starts_with(&w.abs_path))
            .max_by_key(|w| w.abs_path.components().count())?;
        let rel = path
            .strip_prefix(&watched.storage.path)
            .ok()?
            .to_string_lossy()
            .into_owned();
        let patterns = crate::ignore::parse_patterns(&watched.storage.ignore_patterns);
        if rel.is_empty() || crate::ignore::is_ignored(&rel, &patterns) || is_temp_name(&rel) {
            return None;
        }
        Some((Storage::new(watched.storage.clone()), rel))
    }

    async fn apply(&self, actions: Vec<Action>) {
        let db = self.db.as_ref();
        for action in actions {
            let result = match &action {
                Action::Rename { from, to } => match (self.locate(from), self.locate(to)) {
                    (Some((s, f)), Some((d, t))) if s.model.id == d.model.id => {
                        info!(storage_id = %s.model.id, from = %f, to = %t, "Renamed outside ByteBurrow");
                        s.reconcile_rename(db, &f, &t).await
                    }
                    (src, dst) => {
                        let mut r = Ok(());
                        if let Some((s, f)) = src {
                            r = s.reconcile_remove(db, &f).await;
                        }
                        if let Some((d, t)) = dst {
                            r = r.and(d.scan(db, &t).await.map(|_| ()));
                        }
                        r
                    }
                },
                Action::Remove(path) => match self.locate(path) {
                    Some((s, rel)) => s.reconcile_remove(db, &rel).await,
                    None => Ok(()),
                },
                Action::Changed(path) => match self.locate(path) {
                    Some((s, rel)) => s.scan(db, &rel).await.map(|_| ()),
                    None => Ok(()),
                },
            };
            if let Err(e) = result {
                error!(?action, error = %e, "Failed to reconcile filesystem change");
            }
        }
    }
}
