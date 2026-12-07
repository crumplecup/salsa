//! Ordered contributor links, kept separately from flattened value dependencies.
//!
//! A query that has no side outputs of its own can be bypassed in the contributor
//! walk. Its value dependencies still have to be saved: they determine whether it
//! might execute differently (including accumulating values) in a later revision.
//! In-memory variants can retain native producers with side outputs; snapshots
//! can also retain a native producer's contribution header when its argument
//! identity and accumulated payloads are persistent.

use crate::function::memo::MemoHeader;
use crate::hash::{FxHashMap, FxHashSet, FxIndexSet};
use crate::zalsa::Zalsa;
use crate::zalsa_local::{QueryEdge, QueryEdgeKind, QueryOriginRef};
use crate::{Database, DatabaseKeyIndex};
use std::sync::Arc;

#[derive(Default)]
pub(crate) struct AccumulatorGraph {
    // Shared with the save's flattener so shared forwarding queries are walked
    // once, rather than once for every persisted caller.
    links: FxHashMap<DatabaseKeyIndex, Option<Arc<[QueryEdge]>>>,
    // A shared value set may contain thousands of scalar edges and serve many
    // memos. Classify its function links once per save, restore or capture.
    ordered_sets: FxHashMap<u32, Box<[QueryEdge]>>,
    retain_native: bool,
    has_native: bool,
}

/// Native payloads or contributor identities remain local to the current database.
/// Only fully persisted contributions can be carried into a snapshot.
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum ContributorLinks {
    Persisted(Arc<[QueryEdge]>),
    Native(Arc<[QueryEdge]>),
}

impl ContributorLinks {
    pub(crate) fn edges(&self) -> &[QueryEdge] {
        match self {
            Self::Persisted(edges) | Self::Native(edges) => edges,
        }
    }

    pub(crate) fn is_persistable(&self) -> bool {
        matches!(self, Self::Persisted(_))
    }
}

pub(crate) struct CapturedContributors {
    pub(crate) links: ContributorLinks,
    /// Unsaved argument tuples cannot be fingerprinted. Their queries are
    /// either bypassed or validated and refreshed through native memo links.
    pub(crate) bypassed_keys: FxHashSet<DatabaseKeyIndex>,
}

impl AccumulatorGraph {
    /// A native producer's identity must survive independently of its return
    /// value. Its side outputs can then be saved in the original memo slot.
    pub(crate) fn can_save_producer(
        zalsa: &Zalsa,
        key: DatabaseKeyIndex,
        header: &MemoHeader,
    ) -> bool {
        let key_ingredient = zalsa.lookup_ingredient(zalsa.ingredient_index(key.key_index()));
        key_ingredient.is_persistable()
            && !header.was_cycle_participant()
            && !header
                .revisions
                .out_of_date(std::sync::atomic::Ordering::Acquire)
            && matches!(header.origin(), QueryOriginRef::Derived(_))
            && header
                .revisions
                .tracked_struct_ids()
                .iter()
                .all(|(identity, _)| {
                    zalsa
                        .lookup_ingredient(identity.ingredient_index())
                        .is_persistable()
                })
            && header.origin().outputs().all(|output| {
                let ingredient = zalsa.lookup_ingredient(output.ingredient_index());
                ingredient.is_persistable() && ingredient.is_tracked_struct()
            })
            && header
                .revisions
                .accumulated()
                .is_none_or(|map| map.is_persistable())
    }

    /// Validate a native query key without requiring an argument codec.
    pub(crate) fn validate_key(db: &dyn Database, key: DatabaseKeyIndex) -> bool {
        let zalsa = db.zalsa();
        let Some(input) = zalsa.table().initialized_ingredient_index(key.key_index()) else {
            return false;
        };
        let ingredient = zalsa.lookup_ingredient(input);
        if ingredient.answers_without_a_revision() {
            // SAFETY: `db` and this ingredient belong to `zalsa`.
            unsafe {
                ingredient.maybe_changed_after(
                    zalsa,
                    db.into(),
                    key.key_index(),
                    zalsa.current_revision(),
                )
            }
            .is_unchanged()
        } else {
            ingredient.key_is_there(zalsa, db.into(), key.key_index())
        }
    }

    /// Borrow a current contribution header after validating its argument identity.
    /// The database supplies the ingredient, registry and revision-protected reader.
    pub(crate) fn current_header(db: &dyn Database, key: DatabaseKeyIndex) -> Option<&MemoHeader> {
        let zalsa = db.zalsa();
        zalsa.memo_key_input(key)?;
        if !Self::validate_key(db, key) {
            return None;
        }
        let ingredient = zalsa.lookup_ingredient(key.ingredient_index());
        let function = ingredient.as_function()?;
        if !function
            .memo(zalsa, key.key_index())?
            .header()
            .is_verified_at(zalsa.current_revision())
        {
            crate::function::maybe_changed_after::running_nothing(|| {
                // SAFETY: Both the ingredient and erased database come from this
                // borrow. The registered slot and its identity were validated above.
                unsafe {
                    ingredient.maybe_changed_after(
                        zalsa,
                        db.into(),
                        key.key_index(),
                        zalsa.current_revision(),
                    );
                }
            });
        }
        let header = function.memo(zalsa, key.key_index())?.header();
        header
            .is_verified_at(zalsa.current_revision())
            .then_some(header)
    }

    /// Snapshot ordered inputs through the save's protected memo reader.
    pub(crate) fn snapshot_inputs(
        &mut self,
        reader: &crate::zalsa::MemoReader<'_>,
        header: &MemoHeader,
    ) -> Option<Arc<[QueryEdge]>> {
        self.inputs(
            reader.storage(),
            header.revisions.accumulator_origin(),
            &mut |key| Some(reader.get(key)?.header()),
        )
    }

    /// Capture a variant's contributor links while its dependencies are current.
    /// The cache belongs only to this traversal: fingerprinting or later query
    /// execution may replace the live forwarding memos.
    pub(crate) fn capture_current(
        db: &dyn Database,
        header: &MemoHeader,
    ) -> Option<CapturedContributors> {
        let zalsa = db.zalsa();
        let origin = header.origin();
        // A watermark has discarded the exact dependencies needed for value
        // comparisons. Restored sets retain them; `inputs` separately checks
        // that their function links also have an explicit execution order.
        if !header.is_verified_at(zalsa.current_revision())
            || header.was_cycle_participant()
            || !matches!(origin, QueryOriginRef::Derived(_))
            || origin.outputs().next().is_some()
            || origin.edges().iter().any(QueryEdge::is_watermark)
        {
            return None;
        }
        let mut graph = Self {
            retain_native: true,
            has_native: header
                .revisions
                .accumulated()
                .is_some_and(|map| !map.is_persistable()),
            ..Self::default()
        };
        let edges = graph.inputs(zalsa, header.revisions.accumulator_origin(), &mut |key| {
            Self::current_header(db, key)
        })?;
        let bypassed_keys = graph
            .links
            .keys()
            .filter_map(|key| {
                let index = zalsa.ingredient_index(key.key_index());
                let ingredient = zalsa.lookup_ingredient(index);
                (!ingredient.is_persistable() && ingredient.answers_without_a_revision())
                    .then_some(DatabaseKeyIndex::new(index, key.key_index()))
            })
            .collect();
        Some(CapturedContributors {
            links: if graph.has_native {
                ContributorLinks::Native(edges)
            } else {
                ContributorLinks::Persisted(edges)
            },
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

        self.inputs_cover_sets(zalsa, origin, &inputs)?;
        Some(inputs.into_iter().collect())
    }

    /// Check restored sets before publishing a memo as current. Value sets can
    /// validate scalar results, but cannot reconstruct the contributor order.
    pub(crate) fn restored_order_is_complete(
        &mut self,
        zalsa: &Zalsa,
        origin: QueryOriginRef<'_>,
    ) -> bool {
        if !origin.edges().iter().any(QueryEdge::is_set) {
            return true;
        }
        let inputs = origin.inputs().map(QueryEdge::input).collect();
        self.inputs_cover_sets(zalsa, origin, &inputs).is_some()
    }

    fn inputs_cover_sets(
        &mut self,
        zalsa: &Zalsa,
        origin: QueryOriginRef<'_>,
        inputs: &FxIndexSet<QueryEdge>,
    ) -> Option<()> {
        // Older flattened origins may hide function links inside unordered sets.
        // A set alone cannot recover execution order. New saves also retain the
        // ordered links explicitly; require those before allowing reuse.
        for edge in origin.edges() {
            if let Some(set) = edge.restored_set() {
                let members = self.ordered_sets.entry(set.number()).or_insert_with(|| {
                    crate::flatten::shared_set(set)
                        .edges()
                        .filter(|member| {
                            member.kind() == QueryEdgeKind::Input
                                && !member.is_summary()
                                && zalsa
                                    .lookup_ingredient(member.key().ingredient_index())
                                    .as_function()
                                    .is_some()
                        })
                        .collect()
                });
                for member in members.iter() {
                    if !inputs.contains(member) {
                        return None;
                    }
                }
            }
        }
        Some(())
    }

    /// Resolve transparent forwarding queries through the traversal's protected reader.
    pub(crate) fn transparent_inputs(
        &mut self,
        reader: &crate::zalsa::MemoReader<'_>,
        key: DatabaseKeyIndex,
    ) -> Option<Arc<[QueryEdge]>> {
        let zalsa = reader.storage();
        let inputs =
            self.transparent_inputs_with(zalsa, key, &mut |key| Some(reader.get(key)?.header()))?;
        // Native headers belong only to the side output lane.
        inputs
            .iter()
            .all(|edge| {
                zalsa
                    .lookup_ingredient(edge.key().ingredient_index())
                    .is_persistable()
            })
            .then_some(inputs)
    }

    fn transparent_inputs_with<'db>(
        &mut self,
        zalsa: &Zalsa,
        key: DatabaseKeyIndex,
        lookup: &mut impl FnMut(DatabaseKeyIndex) -> Option<&'db MemoHeader>,
    ) -> Option<Arc<[QueryEdge]>> {
        if let Some(inputs) = self.links.get(&key) {
            return inputs.clone();
        }
        // An unfinished node is conservatively unsupported if a cycle reaches it.
        self.links.insert(key, None);
        // A saved cutoff fingerprint can hide changes that start or stop
        // accumulation. Live variants compare the exact native value reads and
        // can retain the producer, even when it currently has no own payloads.
        // Snapshots retain it only when the argument identity and payloads
        // survive independently of the return value.
        let has_cutoff = zalsa.cutoff_of(key.ingredient_index()).is_some();
        let header = lookup(key)?;
        let has_outputs = header.tracked_output_ids().next().is_some()
            || header.origin().outputs().next().is_some();
        if header.was_cycle_participant()
            || header
                .revisions
                .out_of_date(std::sync::atomic::Ordering::Acquire)
            || !matches!(header.origin(), QueryOriginRef::Derived(_))
        {
            return None;
        }
        let has_own_values = header.revisions.accumulated().is_some();
        if (has_own_values || has_cutoff)
            && !self.retain_native
            && !Self::can_save_producer(zalsa, key, header)
        {
            return None;
        }
        let inputs = self.inputs(zalsa, header.revisions.accumulator_origin(), lookup)?;
        let inputs = if has_own_values || has_cutoff || (has_outputs && self.retain_native) {
            // Preserve this producer's identity, payloads and native subtree.
            // In particular, do not merge its payloads into a caller: the same
            // producer may also be reached through another branch of the DAG.
            // Its tracked and specified outputs remain validated and owned by
            // the producer's original memo, never by the reused caller.
            // A creator variant still needs exact output guards of its own.
            // Callers can save its link when its current contribution header
            // and output structs survive the snapshot.
            self.has_native |= !Self::can_save_producer(zalsa, key, header);
            let mut links = Vec::with_capacity(2);
            let key_ingredient = zalsa.ingredient_index(key.key_index());
            if zalsa
                .lookup_ingredient(key_ingredient)
                .answers_without_a_revision()
            {
                // Validation during matching only protects this revision.
                // Future verification must validate reusable argument tuples
                // before looking up the producer's memo, even without a codec.
                links.push(QueryEdge::input(DatabaseKeyIndex::new(
                    key_ingredient,
                    key.key_index(),
                )));
            }
            links.push(QueryEdge::input(key));
            Arc::from(links)
        } else {
            // A snapshot's scalar lane already flattens this unsaved query.
            // If it has no contributions of its own, its tracked/specifying
            // outputs need not be recreated just to visit persisted descendants.
            // Live variants still retain the owner above: they may revive a
            // different execution while those outputs remain in the database.
            inputs
        };
        self.links.insert(key, Some(Arc::clone(&inputs)));
        Some(inputs)
    }
}
