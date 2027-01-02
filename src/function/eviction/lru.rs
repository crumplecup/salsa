//! Least Recently Used (LRU) eviction policy.
//!
//! This policy tracks the most recently accessed items and evicts
//! the least recently used ones when the cache exceeds its capacity.

use std::num::NonZeroUsize;

use crate::Id;
use crate::hash::FxLinkedHashSet;
use crate::sync::Mutex;

use super::{EvictionPolicy, HasCapacity, Limits, PageVisits, Pages};

/// Least Recently Used eviction policy.
///
/// When the number of memoized values exceeds the configured capacity,
/// the least recently accessed values are evicted at the start of each
/// new revision.
pub struct Lru {
    capacity: Option<NonZeroUsize>,
    set: Mutex<FxLinkedHashSet<Id<crate::table::column::Many>>>,
    /// What the last sweep chose, which is the buffer that the next one fills.
    victims: Vec<Id<crate::table::column::Many>>,
}

impl Lru {
    #[inline(never)]
    fn insert(&self, id: Id<crate::table::column::Many>) {
        // Track the slot, not the generation: a reused slot's stale `Id` would otherwise
        // stay queued and evict the memo of the slot's new occupant.
        self.set.lock().insert(id.with_generation(0));
    }
}

impl EvictionPolicy for Lru {
    fn new(cap: usize) -> Self {
        Self {
            capacity: NonZeroUsize::new(cap),
            set: Mutex::default(),
            victims: Vec::new(),
        }
    }

    #[inline(always)]
    fn record_use<'v, P: Pages>(
        &self,
        id: Id<crate::table::column::Many>,
        _visits: impl FnOnce() -> Option<&'v PageVisits>,
        _pages: impl FnOnce() -> P,
    ) {
        if self.capacity.is_some() {
            self.insert(id);
        }
    }

    fn evicted<'s>(
        &'s mut self,
        _pages: &impl Pages,
        limits: &Limits,
    ) -> &'s [Id<crate::table::column::Many>] {
        self.victims.clear();
        let Some(cap) = self.capacity else {
            return &[];
        };
        if limits.lifted() {
            return &[];
        }
        let cap = limits.kept(cap.get());
        let set = self.set.get_mut();
        while set.len() > cap {
            if let Some(id) = set.pop_front() {
                self.victims.push(id);
            }
        }
        &self.victims
    }
}

impl HasCapacity for Lru {
    fn set_capacity(&mut self, capacity: usize) {
        self.capacity = NonZeroUsize::new(capacity);
        if self.capacity.is_none() {
            self.set.get_mut().clear();
        }
    }
}
