//! Turns raw `notify` events into reconcile actions: rename halves are
//! paired by their tracker (inotify cookie), unpaired halves fall back to a
//! removal / a change after [`PAIR_WINDOW`], and bursts of writes to one
//! path are debounced into a single change after [`DEBOUNCE`] of quiet.
//! Pure state machine — the caller passes the clock — so it is unit-tested
//! without a filesystem.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use notify::event::{AccessKind, AccessMode, ModifyKind, RenameMode};
use notify::{Event, EventKind};

/// Quiet period after the last write event before a file is re-hashed.
pub const DEBOUNCE: Duration = Duration::from_millis(1500);
/// How long a rename half waits for its partner.
pub const PAIR_WINDOW: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// A paired rename: move the rows (shares and flags survive).
    Rename { from: PathBuf, to: PathBuf },
    /// The path is gone.
    Remove(PathBuf),
    /// The path (file, or directory subtree) appeared or changed.
    Changed(PathBuf),
}

#[derive(Debug, Default)]
pub struct EventQueue {
    from: HashMap<usize, (PathBuf, Instant)>,
    to: HashMap<usize, (PathBuf, Instant)>,
    /// Rename sources without a tracker (a watched directory itself moved,
    /// `MOVE_SELF`): removed only after the pair window, so the paired
    /// rename of its parent's watch moves the rows first.
    moved_self: HashMap<PathBuf, Instant>,
    dirty: HashMap<PathBuf, Instant>,
}

impl EventQueue {
    /// Feed one event; returns the actions that are final right away.
    pub fn push(&mut self, event: &Event, now: Instant) -> Vec<Action> {
        let tracker = event.tracker();
        match event.kind {
            EventKind::Modify(ModifyKind::Name(RenameMode::Both)) if event.paths.len() >= 2 => {
                if let Some(t) = tracker {
                    self.from.remove(&t);
                    self.to.remove(&t);
                }
                let (from, to) = (event.paths[0].clone(), event.paths[1].clone());
                // Pending writes follow the file to its new name.
                if let Some(at) = self.dirty.remove(&from) {
                    self.dirty.insert(to.clone(), at);
                }
                vec![Action::Rename { from, to }]
            }
            EventKind::Modify(ModifyKind::Name(RenameMode::From)) => match tracker {
                Some(t) => {
                    if let Some(p) = event.paths.first() {
                        self.from.insert(t, (p.clone(), now));
                    }
                    Vec::new()
                }
                None => {
                    for p in &event.paths {
                        self.moved_self.insert(p.clone(), now);
                    }
                    Vec::new()
                }
            },
            EventKind::Modify(ModifyKind::Name(RenameMode::To)) if tracker.is_some() => {
                if let (Some(t), Some(p)) = (tracker, event.paths.first()) {
                    self.to.insert(t, (p.clone(), now));
                }
                Vec::new()
            }
            EventKind::Create(_)
            | EventKind::Modify(ModifyKind::Data(_))
            | EventKind::Modify(ModifyKind::Name(_))
            | EventKind::Modify(ModifyKind::Any)
            | EventKind::Access(AccessKind::Close(AccessMode::Write)) => {
                for p in &event.paths {
                    self.dirty.insert(p.clone(), now);
                }
                Vec::new()
            }
            EventKind::Remove(_) => event
                .paths
                .iter()
                .map(|p| {
                    self.dirty.remove(p);
                    Action::Remove(p.clone())
                })
                .collect(),
            _ => Vec::new(),
        }
    }

    /// Actions whose wait is over: unpaired rename halves and debounced
    /// writes. Removals come first, then changes, each sorted by path.
    pub fn due(&mut self, now: Instant) -> Vec<Action> {
        let expired = |at: &Instant, wait: Duration| now.duration_since(*at) >= wait;
        let mut removes: Vec<PathBuf> = Vec::new();
        let mut changes: Vec<PathBuf> = Vec::new();
        self.from.retain(|_, (p, at)| {
            let done = expired(at, PAIR_WINDOW);
            if done {
                removes.push(p.clone());
            }
            !done
        });
        self.moved_self.retain(|p, at| {
            let done = expired(at, PAIR_WINDOW);
            if done {
                removes.push(p.clone());
            }
            !done
        });
        self.to.retain(|_, (p, at)| {
            let done = expired(at, PAIR_WINDOW);
            if done {
                changes.push(p.clone());
            }
            !done
        });
        self.dirty.retain(|p, at| {
            let done = expired(at, DEBOUNCE);
            if done {
                changes.push(p.clone());
            }
            !done
        });
        removes.sort();
        removes.dedup();
        changes.sort();
        changes.dedup();
        removes
            .into_iter()
            .map(Action::Remove)
            .chain(changes.into_iter().map(Action::Changed))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::event::{CreateKind, DataChange, RemoveKind};

    fn ev(kind: EventKind, paths: &[&str], tracker: Option<usize>) -> Event {
        let mut e = Event::new(kind);
        for p in paths {
            e = e.add_path(PathBuf::from(p));
        }
        if let Some(t) = tracker {
            e = e.set_tracker(t);
        }
        e
    }

    fn name(mode: RenameMode) -> EventKind {
        EventKind::Modify(ModifyKind::Name(mode))
    }

    #[test]
    fn paired_rename_becomes_one_rename_and_leaves_nothing_pending() {
        let mut q = EventQueue::default();
        let t0 = Instant::now();
        assert!(
            q.push(&ev(name(RenameMode::From), &["/s/a"], Some(7)), t0)
                .is_empty()
        );
        assert!(
            q.push(&ev(name(RenameMode::To), &["/s/b"], Some(7)), t0)
                .is_empty()
        );
        let actions = q.push(&ev(name(RenameMode::Both), &["/s/a", "/s/b"], Some(7)), t0);
        assert_eq!(
            actions,
            vec![Action::Rename {
                from: "/s/a".into(),
                to: "/s/b".into()
            }]
        );
        assert!(q.due(t0 + Duration::from_secs(10)).is_empty());
    }

    #[test]
    fn unpaired_halves_fall_back_to_remove_and_change() {
        let mut q = EventQueue::default();
        let t0 = Instant::now();
        q.push(&ev(name(RenameMode::From), &["/s/out"], Some(1)), t0);
        q.push(&ev(name(RenameMode::To), &["/s/in"], Some(2)), t0);
        assert!(q.due(t0 + Duration::from_millis(100)).is_empty());
        assert_eq!(
            q.due(t0 + PAIR_WINDOW),
            vec![
                Action::Remove("/s/out".into()),
                Action::Changed("/s/in".into())
            ]
        );
    }

    #[test]
    fn moved_watch_root_is_removed_only_after_the_pair_window() {
        let mut q = EventQueue::default();
        let t0 = Instant::now();
        // MOVE_SELF of a watched subdirectory: no tracker.
        assert!(
            q.push(&ev(name(RenameMode::From), &["/s/sub"], None), t0)
                .is_empty()
        );
        assert!(q.due(t0 + Duration::from_millis(100)).is_empty());
        assert_eq!(
            q.due(t0 + PAIR_WINDOW),
            vec![Action::Remove("/s/sub".into())]
        );
    }

    #[test]
    fn writes_are_debounced_into_one_change() {
        let mut q = EventQueue::default();
        let t0 = Instant::now();
        let p = &["/s/big.bin"];
        q.push(&ev(EventKind::Create(CreateKind::File), p, None), t0);
        q.push(
            &ev(
                EventKind::Modify(ModifyKind::Data(DataChange::Any)),
                p,
                None,
            ),
            t0 + Duration::from_millis(500),
        );
        q.push(
            &ev(
                EventKind::Access(AccessKind::Close(AccessMode::Write)),
                p,
                None,
            ),
            t0 + Duration::from_millis(1000),
        );
        // Quiet period counts from the last event.
        assert!(q.due(t0 + Duration::from_millis(2000)).is_empty());
        assert_eq!(
            q.due(t0 + Duration::from_millis(2500)),
            vec![Action::Changed("/s/big.bin".into())]
        );
        assert!(q.due(t0 + Duration::from_secs(60)).is_empty());
    }

    #[test]
    fn remove_cancels_a_pending_write_and_is_immediate() {
        let mut q = EventQueue::default();
        let t0 = Instant::now();
        q.push(
            &ev(EventKind::Create(CreateKind::File), &["/s/tmp"], None),
            t0,
        );
        let actions = q.push(
            &ev(EventKind::Remove(RemoveKind::File), &["/s/tmp"], None),
            t0,
        );
        assert_eq!(actions, vec![Action::Remove("/s/tmp".into())]);
        assert!(q.due(t0 + Duration::from_secs(10)).is_empty());
    }

    #[test]
    fn pending_write_follows_a_rename() {
        let mut q = EventQueue::default();
        let t0 = Instant::now();
        q.push(
            &ev(
                EventKind::Modify(ModifyKind::Data(DataChange::Any)),
                &["/s/a"],
                None,
            ),
            t0,
        );
        q.push(&ev(name(RenameMode::Both), &["/s/a", "/s/b"], Some(3)), t0);
        assert_eq!(q.due(t0 + DEBOUNCE), vec![Action::Changed("/s/b".into())]);
    }
}
