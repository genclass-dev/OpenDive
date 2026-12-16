// Stable small integer ids for UI elements across snapshots.
// Invariants: a key keeps its id for as long as it keeps being seen (with a short grace period
// for snapshots that were cut short); an id is never handed to a different key until it has
// been unused for `QUARANTINE` snapshots, so a model that still refers to a vanished element
// cannot hit a new one by accident; ids start at 1 and the smallest free id is reused first.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, VecDeque};
use std::hash::Hash;

/// Snapshots an entry may go unseen before it is dropped.
pub const GRACE: u64 = 2;
/// Snapshots a freed id stays unused before it can be given out again.
pub const QUARANTINE: u64 = 8;

struct Entry {
    id: u32,
    seen: u64,
}

/// Maps keys (the backend's element handles) to stable ids.
pub struct IdMap<K> {
    map: HashMap<K, Entry>,
    generation: u64,
    next: u32,
    /// Freed ids waiting out their quarantine, oldest first: (generation freed, id).
    cooling: VecDeque<(u64, u32)>,
    /// Ids free to reuse, smallest first.
    free: BinaryHeap<Reverse<u32>>,
}

impl<K: Hash + Eq + Clone> Default for IdMap<K> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K: Hash + Eq + Clone> IdMap<K> {
    pub fn new() -> Self {
        Self {
            map: HashMap::new(),
            generation: 0,
            next: 1,
            cooling: VecDeque::new(),
            free: BinaryHeap::new(),
        }
    }

    /// Start a new snapshot.
    pub fn begin(&mut self) {
        self.generation += 1;
        while let Some(&(freed, id)) = self.cooling.front() {
            if freed + QUARANTINE <= self.generation {
                self.cooling.pop_front();
                self.free.push(Reverse(id));
            } else {
                break;
            }
        }
    }

    /// The id of `key`, allocating one when the key is new. Marks the key as seen.
    pub fn id_for(&mut self, key: &K) -> u32 {
        if let Some(e) = self.map.get_mut(key) {
            e.seen = self.generation;
            return e.id;
        }
        let id = match self.free.pop() {
            Some(Reverse(id)) => id,
            None => {
                let id = self.next;
                self.next = self.next.saturating_add(1);
                id
            }
        };
        self.map.insert(
            key.clone(),
            Entry {
                id,
                seen: self.generation,
            },
        );
        id
    }

    /// The id of `key` if it has one, without marking it as seen.
    pub fn peek(&self, key: &K) -> Option<u32> {
        self.map.get(key).map(|e| e.id)
    }

    /// End the snapshot: drop keys that have not been seen for more than `GRACE` snapshots.
    pub fn finish(&mut self) {
        let generation = self.generation;
        let cooling = &mut self.cooling;
        self.map.retain(|_, e| {
            if e.seen + GRACE < generation {
                cooling.push_back((generation, e.id));
                false
            } else {
                true
            }
        });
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

    fn snap(m: &mut IdMap<&'static str>, keys: &[&'static str]) -> Vec<u32> {
        m.begin();
        let ids = keys.iter().map(|k| m.id_for(k)).collect();
        m.finish();
        ids
    }

    #[test]
    fn ids_start_at_one_and_are_stable() {
        let mut m = IdMap::new();
        assert_eq!(snap(&mut m, &["a", "b", "c"]), vec![1, 2, 3]);
        assert_eq!(snap(&mut m, &["c", "a", "b"]), vec![3, 1, 2]);
        assert_eq!(snap(&mut m, &["b", "d"]), vec![2, 4]);
        assert_eq!(m.peek(&"a"), Some(1));
        assert_eq!(m.peek(&"zzz"), None);
    }

    #[test]
    fn same_key_twice_in_one_snapshot_gets_one_id() {
        let mut m = IdMap::new();
        assert_eq!(snap(&mut m, &["a", "a", "b"]), vec![1, 1, 2]);
        assert_eq!(m.len(), 2);
    }

    #[test]
    fn a_key_survives_the_grace_period() {
        let mut m = IdMap::new();
        snap(&mut m, &["a", "b"]);
        for _ in 0..GRACE {
            snap(&mut m, &["a"]);
        }
        // "b" was unseen for GRACE snapshots and comes back with its old id.
        assert_eq!(snap(&mut m, &["a", "b"]), vec![1, 2]);
    }

    #[test]
    fn vanished_keys_are_pruned() {
        let mut m = IdMap::new();
        snap(&mut m, &["a", "b"]);
        for _ in 0..=GRACE {
            snap(&mut m, &["a"]);
        }
        assert_eq!(m.len(), 1);
        assert_eq!(m.peek(&"b"), None);
    }

    #[test]
    fn a_freed_id_is_not_reused_during_quarantine() {
        let mut m = IdMap::new();
        snap(&mut m, &["a", "b"]);
        for _ in 0..=GRACE {
            snap(&mut m, &["a"]);
        }
        // "b" (id 2) has just been pruned. New keys must not get id 2 yet.
        let mut fresh = Vec::new();
        for (i, k) in ["n1", "n2", "n3", "n4", "n5", "n6", "n7"]
            .iter()
            .enumerate()
        {
            let ids = snap(&mut m, &["a", k]);
            assert_ne!(ids[1], 2, "id 2 reused after {i} snapshots");
            fresh.push(ids[1]);
        }
        fresh.dedup();
        assert_eq!(fresh.len(), 7);
    }

    #[test]
    fn a_freed_id_comes_back_after_quarantine_smallest_first() {
        let mut m = IdMap::new();
        snap(&mut m, &["a", "b", "c"]);
        for _ in 0..(GRACE + 1 + QUARANTINE) {
            snap(&mut m, &["a"]);
        }
        // Ids 2 and 3 are free again; the smallest is given out first.
        assert_eq!(snap(&mut m, &["a", "x", "y", "z"]), vec![1, 2, 3, 4]);
    }

    #[test]
    fn works_with_owned_keys() {
        let mut m: IdMap<String> = IdMap::new();
        m.begin();
        let a = m.id_for(&"one".to_string());
        let b = m.id_for(&"two".to_string());
        m.finish();
        assert_ne!(a, b);
        assert!(!m.is_empty());
    }
}
