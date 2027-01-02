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

/// What resolving a forwarding query came to: the links that stand for it, and what is true of it and of everything it forwards to.
#[derive(Clone)]
struct Node {
    links: Arc<[QueryEdge]>,
    /// Whether it, or anything below it, keeps a producer whose identity or payloads cannot be saved.
    has_native: bool,
    /// The queries at or below it whose argument has no codec: they are validated through their native memo links, and not fingerprinted.
    bypassed: Arc<[DatabaseKeyIndex]>,
}

/// The nodes of a graph, by the query they resolve. `None` is a query that cannot be resolved, or that is being resolved: reaching it
/// again is a cycle, and is as unsupported.
type Nodes = FxHashMap<DatabaseKeyIndex, Option<Node>>;

/// The nodes that the results kept in one pass share: what a query forwards to is the same for every result that reads it, so it is
/// resolved once in the pass. Only a graph that retains native producers uses it (the nodes of the other mode are not these), and it is
/// dropped with the pass, which is as long as what it was resolved from is in force.
#[derive(Default)]
pub(crate) struct SharedNodes {
    nodes: std::sync::Mutex<Nodes>,
    resolved: std::sync::atomic::AtomicU64,
}

impl SharedNodes {
    /// How many nodes were resolved: one for each forwarding query that results read, however many of them did.
    pub(crate) fn resolved(&self) -> u64 {
        self.resolved.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// What the nodes below a place came to, as they are read: whether any is native, and which bypassed keys they have.
#[derive(Default)]
struct Below {
    has_native: bool,
    bypassed: Vec<Arc<[DatabaseKeyIndex]>>,
}

impl Below {
    fn add(&mut self, node: &Node) {
        self.has_native |= node.has_native;
        if !node.bypassed.is_empty() {
            self.bypassed.push(Arc::clone(&node.bypassed));
        }
    }

    /// The bypassed keys of all that was added, sharing the list of the one that has any when only one does.
    fn bypassed(self, own: Option<DatabaseKeyIndex>) -> Arc<[DatabaseKeyIndex]> {
        match (self.bypassed.len(), own) {
            (0, None) => Arc::from([]),
            (0, Some(own)) => Arc::from([own]),
            (1, None) => self
                .bypassed
                .into_iter()
                .next()
                .unwrap_or_else(|| Arc::from([])),
            _ => {
                let mut all: FxIndexSet<DatabaseKeyIndex> = own.into_iter().collect();
                all.extend(self.bypassed.iter().flat_map(|keys| keys.iter().copied()));
                all.into_iter().collect()
            }
        }
    }
}

#[derive(Default)]
pub(crate) struct AccumulatorGraph {
    // Shared with the save's flattener so shared forwarding queries are walked
    // once, rather than once for every persisted caller.
    links: Nodes,
    // The nodes of the pass that this graph is captured in, if it is: looked at in place of `links`.
    shared: Option<Arc<SharedNodes>>,
    // A shared value set may contain thousands of scalar edges and serve many
    // memos. Classify its function links once per save, restore or capture.
    ordered_sets: FxHashMap<u32, Box<[QueryEdge]>>,
    retain_native: bool,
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

/// Whether a query the memo with this origin reads is one that is not saved, which is a query
/// [`AccumulatorGraph::snapshot_inputs`] reads through: what it makes of any other input is the input itself.
pub(crate) fn reads_unsaved_query<Db: Database>(
    zalsa: &Zalsa<Db>,
    origin: QueryOriginRef<'_>,
) -> bool {
    origin.inputs().any(|key| {
        let ingredient = zalsa.ingredient_at(key.ingredient_index());
        ingredient.is_function() && !ingredient.is_persistable()
    })
}

impl AccumulatorGraph {
    /// A native producer's identity must survive independently of its return
    /// value. Its side outputs can then be saved in the original memo slot.
    pub(crate) fn can_save_producer<Db: Database>(
        zalsa: &Zalsa<Db>,
        key: DatabaseKeyIndex,
        header: &MemoHeader<Db>,
    ) -> bool {
        let key_ingredient = zalsa.owner_of_key(key);
        key_ingredient.is_persistable()
            && !header.was_cycle_participant(zalsa.reading())
            && !header
                .revisions
                .out_of_date(std::sync::atomic::Ordering::Acquire)
            && matches!(header.origin(zalsa.reading()), QueryOriginRef::Derived(_))
            && header
                .revisions
                .tracked_struct_ids(zalsa.reading())
                .iter()
                .all(|(identity, _)| {
                    zalsa
                        .ingredient_at(identity.ingredient_index())
                        .is_persistable()
                })
            && header.origin(zalsa.reading()).outputs().all(|output| {
                let ingredient = zalsa.ingredient_at(output.ingredient_index());
                ingredient.is_persistable() && ingredient.is_tracked_struct()
            })
            && header
                .revisions
                .accumulated(zalsa.reading())
                .is_none_or(|map| map.is_persistable())
    }

    /// Validate a native query key without requiring an argument codec.
    pub(crate) fn validate_key<Db: Database>(db: &Db, key: DatabaseKeyIndex) -> bool {
        let zalsa = db.zalsa();
        let Some(input) = zalsa.table().initialized_ingredient_index(key.key_index()) else {
            return false;
        };
        zalsa.ingredient_at(input).key_is_there(key.key_index())
    }

    /// Borrow a current contribution header after validating its argument identity.
    /// The database supplies the ingredient, registry and revision-protected reader.
    pub(crate) fn current_header<'db, Db: Database>(
        db: &'db Db,
        mut zalsa_local: crate::zalsa_local::Survey<'_, '_, Db>,
        key: DatabaseKeyIndex,
    ) -> Option<&'db MemoHeader<Db>> {
        let zalsa = db.zalsa();
        zalsa.memo_key_input(key)?;
        if !Self::validate_key(db, key) {
            return None;
        }
        let ingredient = zalsa.ingredient_at(key.ingredient_index());
        let function = ingredient;
        if !function.is_function() {
            return None;
        }
        if !function
            .memo(key.key_index())?
            .header()
            .is_verified_at(zalsa.current_revision())
        {
            key.maybe_changed_after(db, zalsa_local.reborrow_reading(), zalsa.current_revision());
        }
        let header = function.memo(key.key_index())?.header();
        header
            .is_verified_at(zalsa.current_revision())
            .then_some(header)
    }

    /// Snapshot ordered inputs through the save's protected memo reader.
    pub(crate) fn snapshot_inputs<Db: Database>(
        &mut self,
        reader: &crate::zalsa::MemoReader<'_, Db>,
        header: &MemoHeader<Db>,
        reading: crate::reading::Reading<'_, Db>,
    ) -> Option<Arc<[QueryEdge]>> {
        self.inputs(
            reader.storage(),
            header.revisions.accumulator_origin(reading),
            &mut |key| Some(reader.get(key)?.header()),
            &mut Below::default(),
        )
    }

    /// Capture a variant's contributor links while its dependencies are current.
    /// The cache belongs only to this traversal: fingerprinting or later query
    /// execution may replace the live forwarding memos.
    pub(crate) fn capture_current<Db: Database>(
        db: &Db,
        mut zalsa_local: crate::zalsa_local::Survey<'_, '_, Db>,
        header: &MemoHeader<Db>,
        pass: &crate::variants::KeepPass<Db>,
    ) -> Option<CapturedContributors> {
        let zalsa = db.zalsa();
        let origin = header.origin(zalsa.reading());
        // A watermark has discarded the exact dependencies needed for value
        // comparisons. Restored sets retain them; `inputs` separately checks
        // that their function links also have an explicit execution order.
        if !header.is_verified_at(zalsa.current_revision())
            || header.was_cycle_participant(zalsa.reading())
            || !matches!(origin, QueryOriginRef::Derived(_))
            || origin.outputs().next().is_some()
            || origin.edges().iter().any(QueryEdge::is_watermark)
        {
            return None;
        }
        let mut graph = Self {
            retain_native: true,
            shared: Some(pass.nodes()),
            ..Self::default()
        };
        let mut below = Below::default();
        let edges = graph.inputs(
            zalsa,
            header.revisions.accumulator_origin(zalsa.reading()),
            &mut |key| Self::current_header(db, zalsa_local.reborrow(), key),
            &mut below,
        )?;
        let has_native = below.has_native
            || header
                .revisions
                .accumulated(zalsa.reading())
                .is_some_and(|map| !map.is_persistable());
        let bypassed_keys = below
            .bypassed
            .iter()
            .flat_map(|keys| keys.iter().copied())
            .collect();
        Some(CapturedContributors {
            links: if has_native {
                ContributorLinks::Native(edges)
            } else {
                ContributorLinks::Persisted(edges)
            },
            bypassed_keys,
        })
    }

    fn inputs<'db, Db: Database>(
        &mut self,
        zalsa: &Zalsa<Db>,
        origin: QueryOriginRef<'_>,
        lookup: &mut impl FnMut(DatabaseKeyIndex) -> Option<&'db MemoHeader<Db>>,
        below: &mut Below,
    ) -> Option<Arc<[QueryEdge]>> {
        let mut inputs = FxIndexSet::default();
        for key in origin.inputs() {
            let ingredient = zalsa.ingredient_at(key.ingredient_index());
            if !ingredient.is_function() {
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
                let node = self.transparent_inputs_with(zalsa, key, lookup)?;
                below.add(&node);
                inputs.extend(node.links.iter().copied());
            }
        }

        self.inputs_cover_sets(zalsa, origin, &inputs)?;
        Some(inputs.into_iter().collect())
    }

    /// Check restored sets before publishing a memo as current. Value sets can
    /// validate scalar results, but cannot reconstruct the contributor order.
    pub(crate) fn restored_order_is_complete<Db: Database>(
        &mut self,
        zalsa: &Zalsa<Db>,
        origin: QueryOriginRef<'_>,
    ) -> bool {
        if !origin.edges().iter().any(QueryEdge::is_set) {
            return true;
        }
        let inputs = origin.inputs().map(QueryEdge::input).collect();
        self.inputs_cover_sets(zalsa, origin, &inputs).is_some()
    }

    fn inputs_cover_sets<Db: Database>(
        &mut self,
        zalsa: &Zalsa<Db>,
        origin: QueryOriginRef<'_>,
        inputs: &FxIndexSet<QueryEdge>,
    ) -> Option<()> {
        // Older flattened origins may hide function links inside unordered sets.
        // A set alone cannot recover execution order. New saves also retain the
        // ordered links explicitly; require those before allowing reuse.
        for edge in origin.edges() {
            if let Some(set) = edge.restored_set() {
                // A set that this storage does not have is not known to be covered.
                let shared = zalsa.restored_set(set)?;
                let members = self.ordered_sets.entry(set.number()).or_insert_with(|| {
                    shared
                        .edges()
                        .filter(|member| {
                            member.kind() == QueryEdgeKind::Input
                                && !member.is_summary()
                                && zalsa
                                    .ingredient_at(member.key().ingredient_index())
                                    .is_function()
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
    pub(crate) fn transparent_inputs<Db: Database>(
        &mut self,
        reader: &crate::zalsa::MemoReader<'_, Db>,
        key: DatabaseKeyIndex,
    ) -> Option<Arc<[QueryEdge]>> {
        let zalsa = reader.storage();
        let inputs = self
            .transparent_inputs_with(zalsa, key, &mut |key| Some(reader.get(key)?.header()))?
            .links;
        // Native headers belong only to the side output lane.
        inputs
            .iter()
            .all(|edge| {
                zalsa
                    .ingredient_at(edge.key().ingredient_index())
                    .is_persistable()
            })
            .then_some(inputs)
    }

    fn transparent_inputs_with<'db, Db: Database>(
        &mut self,
        zalsa: &Zalsa<Db>,
        key: DatabaseKeyIndex,
        lookup: &mut impl FnMut(DatabaseKeyIndex) -> Option<&'db MemoHeader<Db>>,
    ) -> Option<Node> {
        if let Some(node) = self.node(key) {
            return node;
        }
        // An unfinished node is conservatively unsupported if a cycle reaches it.
        self.set_node(key, None);
        // A saved cutoff fingerprint can hide changes that start or stop
        // accumulation. Live variants compare the exact native value reads and
        // can retain the producer, even when it currently has no own payloads.
        // Snapshots retain it only when the argument identity and payloads
        // survive independently of the return value.
        let has_cutoff = zalsa.cutoff_of(key.ingredient_index()).is_some();
        let header = lookup(key)?;
        let has_outputs = header.tracked_output_ids(zalsa.reading()).next().is_some()
            || header.origin(zalsa.reading()).outputs().next().is_some();
        if header.was_cycle_participant(zalsa.reading())
            || header
                .revisions
                .out_of_date(std::sync::atomic::Ordering::Acquire)
            || !matches!(header.origin(zalsa.reading()), QueryOriginRef::Derived(_))
        {
            return None;
        }
        let has_own_values = header.revisions.accumulated(zalsa.reading()).is_some();
        if (has_own_values || has_cutoff)
            && !self.retain_native
            && !Self::can_save_producer(zalsa, key, header)
        {
            return None;
        }
        let mut below = Below::default();
        let inputs = self.inputs(
            zalsa,
            header.revisions.accumulator_origin(zalsa.reading()),
            lookup,
            &mut below,
        )?;
        let mut has_native = below.has_native;
        let inputs = if has_own_values || has_cutoff || (has_outputs && self.retain_native) {
            // Preserve this producer's identity, payloads and native subtree.
            // In particular, do not merge its payloads into a caller: the same
            // producer may also be reached through another branch of the DAG.
            // Its tracked and specified outputs remain validated and owned by
            // the producer's original memo, never by the reused caller.
            // A creator variant still needs exact output guards of its own.
            // Callers can save its link when its current contribution header
            // and output structs survive the snapshot.
            has_native |= !Self::can_save_producer(zalsa, key, header);
            let mut links = Vec::with_capacity(2);
            let key_ingredient = zalsa.owner_index_of_key(key);
            if zalsa
                .ingredient_at(key_ingredient)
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
        let key_ingredient = zalsa.owner_index_of_key(key);
        let argument = zalsa.ingredient_at(key_ingredient);
        // A query whose argument has no codec is validated through its native memo links, not fingerprinted.
        let own_bypass = (!argument.is_persistable() && argument.answers_without_a_revision())
            .then_some(DatabaseKeyIndex::new(key_ingredient, key.key_index()));
        let node = Node {
            links: inputs,
            has_native,
            bypassed: below.bypassed(own_bypass),
        };
        self.set_node(key, Some(node.clone()));
        if let Some(shared) = &self.shared {
            shared
                .resolved
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        Some(node)
    }

    /// The node of `key` if it has been resolved (or is being): `Some(None)` is one that cannot be.
    fn node(&self, key: DatabaseKeyIndex) -> Option<Option<Node>> {
        match &self.shared {
            Some(shared) => shared
                .nodes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(&key)
                .cloned(),
            None => self.links.get(&key).cloned(),
        }
    }

    fn set_node(&mut self, key: DatabaseKeyIndex, node: Option<Node>) {
        match &self.shared {
            Some(shared) => {
                shared
                    .nodes
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .insert(key, node);
            }
            None => {
                self.links.insert(key, node);
            }
        }
    }
}
