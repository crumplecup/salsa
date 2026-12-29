//! Pluggable cache eviction strategies for memoized function values.
//!
//! This module provides the [`EvictionPolicy`] trait that allows different
//! eviction strategies to be used for salsa tracked functions.

mod lru;
mod noop;
#[cfg(feature = "salsa_unstable")]
mod sieve;

pub use lru::{Lru, cap_capacities, lift_capacities};
pub use noop::NoopEviction;
#[cfg(feature = "salsa_unstable")]
pub use sieve::Sieve;

use crate::Id;
pub use crate::table::column::PageVisits;

/// Where a policy finds what it keeps of the slot it was told of: in the page of the slot, among the memos of the query. A page is found by
/// the index of a slot that is in it, and is not there if the slot is not of a struct the query is of.
pub trait Pages {
    /// What the policy keeps of the page of the slot at `slot`.
    fn of(&self, slot: u32) -> Option<&PageVisits>;
}

/// Trait for cache eviction strategies.
///
/// Implementations control when memoized values are evicted from the cache.
/// The eviction policy is selected at compile time via the `Configuration` trait.
pub trait EvictionPolicy: Send + Sync {
    /// Create a new eviction policy with the given capacity.
    fn new(capacity: usize) -> Self;

    /// Record that an item was accessed. What a policy keeps of a slot is in the page of the slot, which `visits` finds (a policy that
    /// keeps none never asks), and `pages` finds the pages of the slots that it keeps of the others, when it has to choose among them.
    fn record_use<'v, P: Pages>(
        &self,
        id: Id<crate::table::column::Many>,
        visits: impl FnOnce() -> Option<&'v PageVisits>,
        pages: impl FnOnce() -> P,
    );

    /// Says the items that should be evicted.
    ///
    /// Called once per revision during `reset_for_new_revision`. The items are said and not called back, so that what is done with
    /// each can borrow what `pages` does, and they are in a buffer of the policy, which is made once and not for each revision.
    fn evicted<'s>(&'s mut self, pages: &impl Pages) -> &'s [Id<crate::table::column::Many>];
}

/// An eviction policy whose capacity can be changed at runtime.
pub trait HasCapacity: EvictionPolicy {
    /// Sets the maximum capacity. Zero disables eviction.
    fn set_capacity(&mut self, capacity: usize);
}
