//! No-op eviction policy - cache grows unbounded.
//!
//! This is the default eviction policy when no LRU capacity is specified.

use crate::Id;
use crate::function::EvictionPolicy;
use crate::function::eviction::{PageVisits, Pages};

/// No eviction - cache grows unbounded.
pub struct NoopEviction;

impl EvictionPolicy for NoopEviction {
    fn new(_cap: usize) -> Self {
        Self
    }

    #[inline(always)]
    fn record_use<'v, P: Pages>(
        &self,
        _id: Id<crate::table::column::Many>,
        _visits: impl FnOnce() -> Option<&'v PageVisits>,
        _pages: impl FnOnce() -> P,
    ) {
    }

    #[inline(always)]
    fn evicted<'s>(
        &'s mut self,
        _pages: &impl Pages,
        _limits: &super::Limits,
    ) -> &'s [Id<crate::table::column::Many>] {
        &[]
    }
}
