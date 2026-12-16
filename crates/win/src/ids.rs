// Gives every UI Automation element a small stable number.
// Invariants: the same RuntimeId always maps to the same ElementId for as long as the element
// keeps being seen; ids are never reused for a different RuntimeId; ids start at 1 and stay
// small so they cost the model few tokens. Pure: unit-tested on any host.

use std::collections::HashMap;

use opendive_core::types::ElementId;

/// Entries not seen for this many snapshots may be forgotten once the table is large.
const STALE_AFTER: u64 = 64;
/// The table is only pruned above this size.
const PRUNE_ABOVE: usize = 20_000;

/// RuntimeId to ElementId table shared by all snapshots of one backend.
#[derive(Debug, Default)]
pub struct IdTable {
    map: HashMap<Vec<i32>, (ElementId, u64)>,
    next: ElementId,
    generation: u64,
}

impl IdTable {
    pub fn new() -> Self {
        Self::default()
    }

    /// Call once at the start of every snapshot.
    pub fn begin_snapshot(&mut self) {
        self.generation += 1;
        if self.map.len() > PRUNE_ABOVE {
            let cutoff = self.generation.saturating_sub(STALE_AFTER);
            self.map.retain(|_, (_, seen)| *seen >= cutoff);
        }
    }

    /// The id for a RuntimeId. An empty RuntimeId (the provider gave none) gets a fresh id
    /// every time, because nothing identifies the element across snapshots.
    pub fn id_for(&mut self, runtime_id: &[i32]) -> ElementId {
        if runtime_id.is_empty() {
            return self.fresh();
        }
        if let Some(entry) = self.map.get_mut(runtime_id) {
            entry.1 = self.generation;
            return entry.0;
        }
        let id = self.fresh();
        self.map.insert(runtime_id.to_vec(), (id, self.generation));
        id
    }

    fn fresh(&mut self) -> ElementId {
        // Wrapping after four billion elements would reuse ids; skip 0 so it never names one.
        self.next = self.next.wrapping_add(1);
        if self.next == 0 {
            self.next = 1;
        }
        self.next
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_runtime_id_keeps_its_id_across_snapshots() {
        let mut t = IdTable::new();
        t.begin_snapshot();
        let a = t.id_for(&[42, 1, 7]);
        let b = t.id_for(&[42, 1, 8]);
        assert_ne!(a, b);
        t.begin_snapshot();
        assert_eq!(t.id_for(&[42, 1, 8]), b);
        assert_eq!(t.id_for(&[42, 1, 7]), a);
        assert_eq!(t.len(), 2);
    }

    #[test]
    fn ids_start_at_one_and_stay_small() {
        let mut t = IdTable::new();
        t.begin_snapshot();
        assert_eq!(t.id_for(&[1]), 1);
        assert_eq!(t.id_for(&[2]), 2);
        assert_eq!(t.id_for(&[1]), 1);
        assert_eq!(t.id_for(&[3]), 3);
    }

    #[test]
    fn empty_runtime_id_never_collides() {
        let mut t = IdTable::new();
        t.begin_snapshot();
        let a = t.id_for(&[]);
        let b = t.id_for(&[]);
        assert_ne!(a, b);
        assert!(t.is_empty());
    }

    #[test]
    fn stale_entries_are_pruned_only_when_the_table_is_large() {
        let mut t = IdTable::new();
        t.begin_snapshot();
        let keep = t.id_for(&[9, 9]);
        for i in 0..(PRUNE_ABOVE as i32 + 10) {
            t.id_for(&[1, i]);
        }
        for _ in 0..(STALE_AFTER + 2) {
            t.begin_snapshot();
            assert_eq!(t.id_for(&[9, 9]), keep);
        }
        assert_eq!(t.len(), 1);
        // A forgotten element gets a new id, never one that was handed out before.
        let again = t.id_for(&[1, 0]);
        assert!(again > PRUNE_ABOVE as u32);
    }
}
