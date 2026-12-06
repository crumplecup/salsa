//! Ordered contributor links, kept separately from flattened value dependencies.
//!
//! A query that has no side outputs of its own can be bypassed in the contributor
//! walk. Its value dependencies still have to be saved: they determine whether it
//! might execute differently (including accumulating values) in a later revision.

use crate::DatabaseKeyIndex;
use crate::hash::{FxHashMap, FxIndexSet};
use crate::sync::Arc;
use crate::zalsa::Zalsa;
use crate::zalsa_local::{QueryEdge, QueryEdgeKind, QueryOriginRef};

#[derive(Default)]
pub(crate) struct AccumulatorGraph {
    // Shared with the save's flattener so shared forwarding queries are walked
    // once, rather than once for every persisted caller.
    transparent: FxHashMap<DatabaseKeyIndex, Option<Arc<[QueryEdge]>>>,
}

impl AccumulatorGraph {
    /// # Safety
    ///
    /// The caller must prevent database writes, including query execution,
    /// throughout the traversal and subsequent use of this save's cached graph.
    pub(crate) unsafe fn preserves(&mut self, zalsa: &Zalsa, origin: QueryOriginRef<'_>) -> bool {
        // SAFETY: The caller prevents database writes throughout this save.
        unsafe { self.inputs(zalsa, origin) }.is_some()
    }

    // SAFETY: As for `preserves`.
    unsafe fn inputs(
        &mut self,
        zalsa: &Zalsa,
        origin: QueryOriginRef<'_>,
    ) -> Option<Arc<[QueryEdge]>> {
        let mut inputs = FxIndexSet::default();
        for key in origin.inputs() {
            let ingredient = zalsa.lookup_ingredient(key.ingredient_index());
            if ingredient.as_function().is_none() {
                // A forwarded query can be keyed by an interned value made in
                // this frame. Preserve its validation edge before the query as
                // native execution did.
                if ingredient.is_persistable() && ingredient.answers_without_a_revision() {
                    inputs.insert(QueryEdge::input(key));
                }
                continue;
            }
            if ingredient.is_persistable() {
                inputs.insert(QueryEdge::input(key));
            } else {
                // SAFETY: The caller prevents database writes throughout this save.
                inputs.extend(
                    unsafe { self.transparent_inputs(zalsa, key) }?
                        .iter()
                        .copied(),
                );
            }
        }

        // Older flattened origins may hide function links inside unordered sets.
        // A set alone cannot recover execution order. New saves also retain the
        // ordered links explicitly; require those before allowing reuse.
        for edge in origin.edges() {
            if let Some(set) = edge.restored_set() {
                for member in crate::flatten::shared_set(set).edges() {
                    if member.kind() == QueryEdgeKind::Input
                        && !member.is_summary()
                        && zalsa
                            .lookup_ingredient(member.key().ingredient_index())
                            .as_function()
                            .is_some()
                        && !inputs.contains(&member)
                    {
                        return None;
                    }
                }
            }
        }
        Some(inputs.into_iter().collect())
    }

    /// # Safety
    ///
    /// As for [`Self::preserves`]. Idle interned keys need not have been
    /// validated in this revision, so reading their memos requires exclusive
    /// save access rather than an ordinary checked memo lookup.
    pub(crate) unsafe fn transparent_inputs(
        &mut self,
        zalsa: &Zalsa,
        key: DatabaseKeyIndex,
    ) -> Option<Arc<[QueryEdge]>> {
        if let Some(inputs) = self.transparent.get(&key) {
            return inputs.clone();
        }
        // An unfinished node is conservatively unsupported if a cycle reaches it.
        self.transparent.insert(key, None);
        // A value fingerprint can hide changes to this query's own inputs while
        // its return value stays equal. Those changes could make an initially
        // empty query start accumulating, so its bypass would lose diagnostics.
        if zalsa.cutoff_of(key.ingredient_index()).is_some() {
            return None;
        }
        let function = zalsa
            .lookup_ingredient(key.ingredient_index())
            .as_function()?;
        // SAFETY: The caller prevents writes that could reuse slots or memos.
        let memo = unsafe { function.memo_unchecked(zalsa, key.key_index()) }?;
        let header = memo.header();
        if header.revisions.accumulated().is_some()
            || header.was_cycle_participant()
            || header
                .revisions
                .out_of_date(std::sync::atomic::Ordering::Acquire)
            || !matches!(header.origin(), QueryOriginRef::Derived(_))
            || header.origin().outputs().next().is_some()
        {
            return None;
        }
        // SAFETY: The caller prevents database writes throughout this save.
        let inputs = unsafe { self.inputs(zalsa, header.origin()) }?;
        self.transparent.insert(key, Some(Arc::clone(&inputs)));
        Some(inputs)
    }
}
