//! How much work a connected worker can take now (#121): its capacity
//! minus its leases, where a task waiting on the LLM is let off.

use std::collections::HashSet;

use uuid::Uuid;

use crate::job::queue;

/// What [`Session::fill`] may claim now.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Room {
    /// Tasks in all.
    pub free: u64,
    /// Of them `analyze` (only counted with a wait budget).
    pub analyze: u64,
}

/// The worker's free capacity given its `leases`: every lease counts but
/// the `waiting` ones, of which at most `waits` are let off. With a wait
/// budget the worker holds at most `waits` `analyze` tasks — more would
/// queue for its LLM inside the capacity.
pub(super) fn room(
    capacity: u32,
    waits: u32,
    leases: &[queue::Lease],
    waiting: &HashSet<Uuid>,
) -> Room {
    let waiting_held = leases.iter().filter(|l| waiting.contains(&l.id)).count() as u64;
    let busy = (leases.len() as u64).saturating_sub(waiting_held.min(u64::from(waits)));
    let free = u64::from(capacity).saturating_sub(busy);
    let analyze_held = leases
        .iter()
        .filter(|l| l.kind == queue::KIND_ANALYZE)
        .count() as u64;
    let analyze = u64::from(waits).saturating_sub(analyze_held).min(free);
    Room { free, analyze }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lease(n: u128, kind: &str) -> queue::Lease {
        queue::Lease {
            id: Uuid::from_u128(n),
            kind: kind.into(),
        }
    }

    #[test]
    fn a_waiting_analyze_leaves_the_capacity_and_blocks_more_analyze() {
        let leases = [lease(1, queue::KIND_ANALYZE)];
        // Not yet waiting: the one slot is taken.
        let none = HashSet::new();
        assert_eq!(
            room(1, 1, &leases, &none),
            Room {
                free: 0,
                analyze: 0
            }
        );
        // Waiting: the slot is free again, but not for another analyze.
        let waiting = HashSet::from([Uuid::from_u128(1)]);
        assert_eq!(
            room(1, 1, &leases, &waiting),
            Room {
                free: 1,
                analyze: 0
            }
        );
        // No analyze held: one may be claimed, never past the free slots.
        assert_eq!(
            room(2, 1, &[], &none),
            Room {
                free: 2,
                analyze: 1
            }
        );
        let busy = [lease(2, queue::KIND_THUMBNAILS)];
        assert_eq!(
            room(1, 1, &busy, &none),
            Room {
                free: 0,
                analyze: 0
            }
        );
    }

    #[test]
    fn without_a_wait_budget_waiting_changes_nothing() {
        let leases = [
            lease(1, queue::KIND_ANALYZE),
            lease(2, queue::KIND_METADATA),
        ];
        let waiting = HashSet::from([Uuid::from_u128(1)]);
        assert_eq!(
            room(2, 0, &leases, &waiting),
            Room {
                free: 0,
                analyze: 0
            }
        );
        assert_eq!(room(3, 0, &leases, &waiting).free, 1);
        // Waiting beyond the budget counts again.
        let both = HashSet::from([Uuid::from_u128(1), Uuid::from_u128(2)]);
        assert_eq!(room(2, 1, &leases, &both).free, 1);
    }
}
