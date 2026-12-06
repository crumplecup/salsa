//! Ordered contributor links, kept separately from flattened value dependencies.
//!
//! A query that has no side outputs of its own can be bypassed in the contributor
//! walk. Its value dependencies still have to be saved: they determine whether it
//! might execute differently (including accumulating values) in a later revision.

use crate::DatabaseKeyIndex;
use crate::database::RawDatabase;
use crate::function::memo::MemoHeader;
use crate::hash::{FxHashMap, FxHashSet, FxIndexSet};
use crate::sync::Arc;
use crate::zalsa::Zalsa;
use crate::zalsa_local::{QueryEdge, QueryEdgeKind, QueryOriginRef};

#[derive(Default)]
pub(crate) struct AccumulatorGraph {
    // Shared with the save's flattener so shared forwarding queries are walked
    // once, rather than once for every persisted caller.
    transparent: FxHashMap<DatabaseKeyIndex, Option<Arc<[QueryEdge]>>>,
}

pub(crate) struct CapturedContributors {
    pub(crate) edges: Arc<[QueryEdge]>,
    /// Validation edges for the argument tuples of queries bypassed by `edges`.
    /// Those tuples need not be saved or compared once their queries are gone.
    pub(crate) bypassed_keys: FxHashSet<DatabaseKeyIndex>,
}

impl AccumulatorGraph {
    /// # Safety
    ///
    /// The caller must prevent database writes, including query execution,
    /// throughout the traversal and subsequent use of this save's cached graph.
    pub(crate) unsafe fn preserves(&mut self, zalsa: &Zalsa, origin: QueryOriginRef<'_>) -> bool {
        self.inputs(zalsa, origin, &mut |key| {
            let function = zalsa
                .lookup_ingredient(key.ingredient_index())
                .as_function()?;
            // SAFETY: The caller prevents database writes throughout this save.
            Some(unsafe { function.memo_unchecked(zalsa, key.key_index()) }?.header())
        })
        .is_some()
    }

    /// Capture a variant's contributor links while its dependencies are current.
    /// The cache belongs only to this traversal: fingerprinting or later query
    /// execution may replace the live forwarding memos.
    pub(crate) fn capture_current(
        zalsa: &Zalsa,
        db: RawDatabase<'_>,
        header: &MemoHeader,
    ) -> Option<CapturedContributors> {
        let origin = header.origin();
        // A watermark has discarded the exact dependencies needed for value
        // comparisons. Restored sets retain them; `inputs` separately checks
        // that their function links also have an explicit execution order.
        if !header.is_verified_at(zalsa.current_revision())
            || header.was_cycle_participant()
            || header.tracked_output_ids().next().is_some()
            || !matches!(origin, QueryOriginRef::Derived(_))
            || origin.outputs().next().is_some()
            || origin.edges().iter().any(QueryEdge::is_watermark)
        {
            return None;
        }
        let mut graph = Self::default();
        let edges = graph.inputs(zalsa, origin, &mut |key| {
            let key_ingredient = zalsa.lookup_ingredient(zalsa.ingredient_index(key.key_index()));
            // Unsaved forwarding queries also have unsaved argument tuples.
            // Validate their interned slots without requiring a storage codec.
            let key_is_there = if key_ingredient.answers_without_a_revision() {
                // SAFETY: `db` and this ingredient belong to `zalsa`.
                unsafe {
                    key_ingredient.maybe_changed_after(
                        zalsa,
                        db,
                        key.key_index(),
                        zalsa.current_revision(),
                    )
                }
                .is_unchanged()
            } else {
                key_ingredient.key_is_there(zalsa, db, key.key_index())
            };
            if !key_is_there {
                return None;
            }
            let ingredient = zalsa.lookup_ingredient(key.ingredient_index());
            let function = ingredient.as_function()?;
            if !function
                .memo(zalsa, key.key_index())?
                .header()
                .is_verified_at(zalsa.current_revision())
            {
                // A shallowly verified parent need not have visited every
                // forwarding memo this revision. Verify those without running
                // queries; changed or unavailable graphs remain unsupported.
                crate::function::maybe_changed_after::running_nothing(|| {
                    // SAFETY: `db` and this ingredient belong to `zalsa`, and
                    // the key was validated above before looking up its memo.
                    unsafe {
                        ingredient.maybe_changed_after(
                            zalsa,
                            db,
                            key.key_index(),
                            zalsa.current_revision(),
                        )
                    }
                });
            }
            let header = function.memo(zalsa, key.key_index())?.header();
            if header.tracked_output_ids().next().is_some() {
                return None;
            }
            header
                .is_verified_at(zalsa.current_revision())
                .then_some(header)
        })?;
        let bypassed_keys = graph
            .transparent
            .keys()
            .filter_map(|key| {
                let index = zalsa.ingredient_index(key.key_index());
                let ingredient = zalsa.lookup_ingredient(index);
                (!ingredient.is_persistable() && ingredient.answers_without_a_revision())
                    .then_some(DatabaseKeyIndex::new(index, key.key_index()))
            })
            .collect();
        Some(CapturedContributors {
            edges,
            bypassed_keys,
        })
    }

    fn inputs<'db>(
        &mut self,
        zalsa: &Zalsa,
        origin: QueryOriginRef<'_>,
        lookup: &mut impl FnMut(DatabaseKeyIndex) -> Option<&'db MemoHeader>,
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
                inputs.extend(
                    self.transparent_inputs_with(zalsa, key, lookup)?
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
        self.transparent_inputs_with(zalsa, key, &mut |key| {
            let function = zalsa
                .lookup_ingredient(key.ingredient_index())
                .as_function()?;
            // SAFETY: The caller prevents writes that could reuse slots or memos.
            Some(unsafe { function.memo_unchecked(zalsa, key.key_index()) }?.header())
        })
    }

    fn transparent_inputs_with<'db>(
        &mut self,
        zalsa: &Zalsa,
        key: DatabaseKeyIndex,
        lookup: &mut impl FnMut(DatabaseKeyIndex) -> Option<&'db MemoHeader>,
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
        let header = lookup(key)?;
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
        let inputs = self.inputs(zalsa, header.origin(), lookup)?;
        self.transparent.insert(key, Some(Arc::clone(&inputs)));
        Some(inputs)
    }
}
