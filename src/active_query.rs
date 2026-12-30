use std::{fmt, ops};

use hashbrown::{HashTable, hash_table::Entry};

use crate::Database;
use crate::Revision;
#[cfg(feature = "accumulator")]
use crate::accumulator::accumulated_map::{
    AccumulatedMap, AtomicInputAccumulatedValues, InputAccumulatedValues,
};
use crate::hash::{FxIndexSet, hash};
use crate::key::DatabaseKeyIndex;
use crate::runtime::Stamp;
use crate::tracked_struct::IdentityMap;
use crate::zalsa_local::{OriginAndExtra, QueryEdge, QueryRevisions, QueryRevisionsExtra};
use crate::{
    Id,
    cycle::{CycleHeads, FunctionKey, IterationStamp},
};
use crate::{durability::Durability, tracked_struct::Identity};

#[derive(Debug)]
pub(crate) struct ActiveQuery {
    #[cfg(feature = "persistence")]
    pub(crate) ownership: Option<Box<crate::ownership::MemoOwnership>>,

    /// What query is executing
    pub(crate) database_key_index: DatabaseKeyIndex<crate::zalsa::Function>,

    /// Minimum durability of inputs observed so far.
    durability: Durability,

    /// Maximum revision of all inputs observed. If we observe an
    /// untracked read, this will be set to the most recent revision.
    changed_at: Revision,

    /// Inputs: Set of subqueries that were accessed thus far.
    /// Outputs: Tracks values written by this query. Could be...
    ///
    /// * invocations of `specify`
    /// * accumulators pushed to
    input_outputs: QueryEdgeSet,

    /// True if there was an untracked read.
    untracked_read: bool,

    /// Map from tracked struct keys (which include the hash + disambiguator) to their
    /// final id.
    tracked_struct_ids: IdentityMap,

    /// [`InputAccumulatedValues::Empty`] if any input read during the query's execution
    /// has any accumulated values.
    #[cfg(feature = "accumulator")]
    accumulated_inputs: InputAccumulatedValues,

    /// The cycle heads that this query depends on, as a backtrace shows them: what the frame says, with no database to say it with. What
    /// the query depends on is the typed heads that the database handle keeps for the frame (`DbLocal::deposit_heads`), which this is
    /// written from and nothing reads for any other purpose.
    shown_heads: Vec<(FunctionKey, IterationStamp)>,

    /// Why a read of this query gave no value, if one did: what it computes is then not published.
    pub(crate) stopped: bool,
}

impl ActiveQuery {
    pub(super) fn seed_iteration(
        &mut self,
        durability: Durability,
        changed_at: Revision,
        edges: crate::zalsa_local::QueryEdges<'_>,
        untracked_read: bool,
        active_tracked_ids: &[(Identity, Id)],
    ) {
        assert!(self.input_outputs.is_empty());

        // Copy over outputs for `diff_outputs`. Inputs are recorded when the previous
        // result is read, either through dependency flattening or cycle recovery.
        self.input_outputs.extend(edges.iter_outputs());
        self.durability = self.durability.min(durability);
        self.changed_at = self.changed_at.max(changed_at);
        self.untracked_read |= untracked_read;

        // Mark all tracked structs from the previous iteration as active and reserve
        // their identities so that newly created structs receive later disambiguators.
        self.tracked_struct_ids.mark_all_active(active_tracked_ids);
    }

    /// The query no longer depends on the heads that were shown: it handed them on.
    pub(crate) fn clear_shown_heads(&mut self) {
        self.shown_heads.clear();
    }

    /// Notes heads that the query depends on, for a backtrace to show.
    pub(crate) fn show_heads<Db: Database>(&mut self, heads: &CycleHeads<Db>) {
        for head in heads {
            let key = head.key();
            let stamp = head.iteration.load();
            match self.shown_heads.iter_mut().find(|(shown, _)| *shown == key) {
                Some(shown) => shown.1 = stamp,
                None => self.shown_heads.push((key, stamp)),
            }
        }
    }

    pub(crate) fn detach_input_outputs(&mut self) -> DetachedInputOutputs {
        DetachedInputOutputs(std::mem::take(&mut self.input_outputs))
    }

    pub(super) fn add_read<Db: Database>(
        &mut self,
        input: DatabaseKeyIndex,
        revisions: &QueryRevisions<Db>,
        in_cycle: bool,
        reading: crate::reading::Reading<'_, Db>,
    ) {
        self.durability = self.durability.min(revisions.durability);
        self.changed_at = self.changed_at.max(revisions.changed_at);

        #[cfg(feature = "accumulator")]
        let accumulated_inputs = revisions.accumulated_including_inputs(reading);
        #[cfg(not(feature = "accumulator"))]
        let _ = reading;

        #[cfg(feature = "persistence")]
        let record_input = {
            let _ = in_cycle;
            true
        };
        #[cfg(not(feature = "persistence"))]
        let record_input = revisions.durability != Durability::NEVER_CHANGE || in_cycle;
        #[cfg(feature = "accumulator")]
        let record_input = record_input || accumulated_inputs.is_any();

        if record_input {
            let new = self.input_outputs.insert(QueryEdge::input(input));
            crate::statistics::note_read_edge(input.ingredient_index(), new);
        }

        #[cfg(feature = "accumulator")]
        {
            self.accumulated_inputs |= accumulated_inputs;
        }
    }

    /// Record a read that proves only the accumulated contributions of `input`, as of `revision`: a dependency that is
    /// low in durability and carries accumulated values, whatever the memo it names holds.
    #[cfg(all(feature = "persistence", feature = "accumulator"))]
    pub(super) fn add_retained_contributions_read(
        &mut self,
        input: DatabaseKeyIndex,
        revision: Revision,
    ) {
        self.durability = self.durability.min(Durability::LOW);
        self.changed_at = self.changed_at.max(revision);
        self.input_outputs.insert(QueryEdge::input(input));
        self.accumulated_inputs |= InputAccumulatedValues::Any;
    }

    /// How many distinct dependencies and outputs the query has so far.
    pub(crate) fn edge_count(&self) -> usize {
        self.input_outputs.edges.len()
    }

    #[inline]
    pub(super) fn add_read_simple(
        &mut self,
        input: DatabaseKeyIndex,
        durability: Durability,
        revision: Revision,
    ) {
        self.add_changed_at(revision);

        if cfg!(feature = "persistence") || durability != Durability::NEVER_CHANGE {
            self.durability = self.durability.min(durability);
            let new = self.input_outputs.insert(QueryEdge::input(input));
            crate::statistics::note_read_edge(input.ingredient_index(), new);
        }
    }

    #[inline]
    pub(super) fn add_changed_at(&mut self, revision: Revision) {
        self.changed_at = self.changed_at.max(revision);
    }

    pub(super) fn add_untracked_read(&mut self, changed_at: Revision) {
        self.untracked_read = true;
        self.durability = Durability::MIN;
        self.changed_at = changed_at;
    }

    pub(super) fn add_previous_result_read<Db: Database>(&mut self, previous: &QueryRevisions<Db>) {
        // The memo table still holds the previous result. Cycle completion flattens
        // this self-dependency before the new memo replaces it.
        self.input_outputs
            .insert(QueryEdge::input(self.database_key_index.erase()));
        self.durability = self.durability.min(previous.durability);
        self.changed_at = self.changed_at.max(previous.changed_at);
        self.untracked_read |= previous.is_derived_untracked();
    }

    /// Adds a key to our list of outputs, returning whether it was newly inserted.
    pub(super) fn add_output(&mut self, key: DatabaseKeyIndex) -> bool {
        self.input_outputs.insert(QueryEdge::output(key))
    }

    pub(super) fn stamp(&self) -> Stamp {
        Stamp {
            durability: self.durability,
            changed_at: self.changed_at,
        }
    }

    pub(crate) fn tracked_struct_ids_mut(&mut self) -> &mut IdentityMap {
        &mut self.tracked_struct_ids
    }
}

/// What waited outside a frame while its query ran, and goes into its revisions when the query completes: what it has accumulated, and the
/// cycle heads that it depends on. Neither is in the frame, which is the same for every database; the handle of the database keeps them
/// by the depth of the frame (`DbLocal::take_waiting`).
pub(crate) struct Waiting<Db: Database> {
    #[cfg(feature = "accumulator")]
    pub(crate) accumulated: AccumulatedMap<Db>,
    pub(crate) cycle_heads: CycleHeads<Db>,
}

impl ActiveQuery {
    fn new(database_key_index: DatabaseKeyIndex<crate::zalsa::Function>) -> Self {
        ActiveQuery {
            #[cfg(feature = "persistence")]
            ownership: None,
            database_key_index,
            durability: Durability::MAX,
            changed_at: Revision::start(),
            input_outputs: QueryEdgeSet::default(),
            untracked_read: false,
            tracked_struct_ids: Default::default(),
            shown_heads: Vec::new(),
            stopped: false,
            #[cfg(feature = "accumulator")]
            accumulated_inputs: Default::default(),
        }
    }

    fn prepare_completion<Db: Database>(
        &mut self,
        iteration: IterationStamp,
        force_extra: bool,
        waiting: Waiting<Db>,
    ) -> QueryCompletion<Db> {
        let Waiting {
            #[cfg(feature = "accumulator")]
            mut accumulated,
            mut cycle_heads,
        } = waiting;
        let &mut Self {
            #[cfg(feature = "persistence")]
            ref mut ownership,
            database_key_index: _,
            durability,
            changed_at,
            input_outputs: _,
            untracked_read,
            ref mut tracked_struct_ids,
            ref mut shown_heads,
            // A frame that was stopped is dropped, not completed.
            stopped: _,
            #[cfg(feature = "accumulator")]
            accumulated_inputs,
        } = self;

        #[cfg(feature = "accumulator")]
        let accumulated_inputs = AtomicInputAccumulatedValues::new(accumulated_inputs);
        shown_heads.clear();
        let (active_tracked_structs, stale_tracked_structs) = tracked_struct_ids.drain();

        let extra = QueryRevisionsExtra::<Db>::new(
            #[cfg(feature = "accumulator")]
            &mut accumulated,
            active_tracked_structs,
            &mut cycle_heads,
            iteration,
            force_extra,
        );
        #[cfg(feature = "persistence")]
        let extra = {
            let mut extra = extra;
            extra.set_ownership(ownership.take());
            extra
        };
        QueryCompletion {
            changed_at,
            durability,
            untracked_read,
            extra,
            #[cfg(feature = "accumulator")]
            accumulated_inputs,
            stale_tracked_structs,
        }
    }

    pub(crate) fn clear(&mut self) {
        let Self {
            #[cfg(feature = "persistence")]
            ownership,
            database_key_index: _,
            durability: _,
            changed_at: _,
            input_outputs,
            untracked_read: _,
            tracked_struct_ids,
            shown_heads,
            #[cfg(feature = "accumulator")]
                accumulated_inputs: _,
            stopped,
        } = self;
        #[cfg(feature = "persistence")]
        {
            *ownership = None;
        }
        input_outputs.clear();
        tracked_struct_ids.clear();
        shown_heads.clear();
        *stopped = false;
    }

    fn reset_for(&mut self, new_database_key_index: DatabaseKeyIndex<crate::zalsa::Function>) {
        let Self {
            #[cfg(feature = "persistence")]
            ownership,
            database_key_index,
            durability,
            changed_at,
            input_outputs,
            untracked_read,
            tracked_struct_ids,
            shown_heads,
            #[cfg(feature = "accumulator")]
            accumulated_inputs,
            stopped,
        } = self;
        #[cfg(feature = "persistence")]
        {
            *ownership = None;
        }
        *database_key_index = new_database_key_index;
        *durability = Durability::MAX;
        *changed_at = Revision::start();
        *untracked_read = false;
        *stopped = false;
        debug_assert!(
            input_outputs.is_empty(),
            "`ActiveQuery::clear` or `ActiveQuery::into_revisions` should've been called"
        );
        debug_assert!(
            tracked_struct_ids.is_empty(),
            "`ActiveQuery::clear` or `ActiveQuery::into_revisions` should've been called"
        );
        debug_assert!(
            shown_heads.is_empty(),
            "`ActiveQuery::clear` or `ActiveQuery::into_revisions` should've been called"
        );
        #[cfg(feature = "accumulator")]
        {
            *accumulated_inputs = Default::default();
        }
    }
}

/// Ordered, deduplicated edges for one reusable query frame.
///
/// Many queries record only a few distinct edges. Scan those directly to
/// avoid hashing on every read. For larger queries, index the same vector
/// without caching a hash alongside each edge. This keeps the edges compact
/// when copying them into the memo in first-occurrence order.
#[derive(Debug, Default)]
struct QueryEdgeSet {
    edges: Vec<QueryEdge>,
    /// Empty up to `LINEAR_LIMIT`. Above it, contains every position in `edges`.
    index: HashTable<usize>,
}

impl QueryEdgeSet {
    const LINEAR_LIMIT: usize = 8;

    fn is_empty(&self) -> bool {
        self.edges.is_empty()
    }

    fn insert(&mut self, edge: QueryEdge) -> bool {
        if self.edges.len() <= Self::LINEAR_LIMIT {
            if self.edges.contains(&edge) {
                return false;
            }
            self.edges.push(edge);
            if self.edges.len() > Self::LINEAR_LIMIT {
                self.build_index();
            }
            return true;
        }

        let Self { edges, index } = self;
        match index.entry(hash(&edge), |&i| edges[i] == edge, |&i| hash(&edges[i])) {
            Entry::Occupied(_) => false,
            Entry::Vacant(entry) => {
                let i = edges.len();
                edges.push(edge);
                entry.insert(i);
                true
            }
        }
    }

    fn build_index(&mut self) {
        debug_assert!(self.index.is_empty());
        let hash_at = |&i: &usize| hash(&self.edges[i]);
        self.index.reserve(self.edges.len(), hash_at);
        for (i, edge) in self.edges.iter().enumerate() {
            self.index.insert_unique(hash(edge), i, hash_at);
        }
    }

    fn drain(&mut self) -> std::vec::Drain<'_, QueryEdge> {
        // Only the hash table costs O(capacity) to clear. Keep the vector for reuse.
        if should_discard_table(self.edges.len(), self.index.capacity()) {
            self.index = HashTable::new();
        } else {
            self.index.clear();
        }
        self.edges.drain(..)
    }

    fn clear(&mut self) {
        drop(self.drain());
    }
}

impl Extend<QueryEdge> for QueryEdgeSet {
    fn extend<T: IntoIterator<Item = QueryEdge>>(&mut self, edges: T) {
        let edges = edges.into_iter();
        let (lower, _) = edges.size_hint();
        if lower != 0 {
            // Like IndexSet, allow for overlap with edges already in the set.
            let additional = if self.is_empty() {
                lower
            } else {
                lower.div_ceil(2)
            };
            self.edges.reserve(additional);
            // The hint counts duplicates too, so only reserve an existing index.
            if !self.index.is_empty() {
                self.index.reserve(additional, |&i| hash(&self.edges[i]));
            }
        }

        for edge in edges {
            self.insert(edge);
        }
    }
}

pub(crate) struct DetachedInputOutputs(QueryEdgeSet);

impl DetachedInputOutputs {
    pub(crate) fn input_outputs(&self) -> &[QueryEdge] {
        &self.0.edges
    }
}

#[derive(Default)]
pub(crate) struct QueryStack {
    stack: Vec<ActiveQuery>,
    len: usize,
}

impl std::fmt::Debug for QueryStack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if f.alternate() {
            f.debug_list()
                .entries(self.stack.iter().map(|q| q.database_key_index))
                .finish()
        } else {
            f.debug_struct("QueryStack")
                .field("stack", &self.stack)
                .field("len", &self.len)
                .finish()
        }
    }
}

impl ops::Deref for QueryStack {
    type Target = [ActiveQuery];

    #[inline(always)]
    fn deref(&self) -> &Self::Target {
        &self.stack[..self.len]
    }
}

impl QueryStack {
    #[inline]
    fn last_index(&self) -> usize {
        debug_assert!(self.len <= self.stack.len());
        // When len is zero, the index wraps to usize::MAX and the lookup
        // returns None even if the stack retains frames from earlier queries.
        self.len.wrapping_sub(1)
    }

    #[inline]
    pub(crate) fn last(&self) -> Option<&ActiveQuery> {
        self.stack.get(self.last_index())
    }

    #[inline]
    pub(crate) fn last_mut(&mut self) -> Option<&mut ActiveQuery> {
        let index = self.last_index();
        self.stack.get_mut(index)
    }

    pub(crate) fn push_new_query(
        &mut self,
        database_key_index: DatabaseKeyIndex<crate::zalsa::Function>,
    ) {
        if self.len < self.stack.len() {
            self.stack[self.len].reset_for(database_key_index);
        } else {
            self.stack.push(ActiveQuery::new(database_key_index));
        }
        self.len += 1;
    }

    #[cfg(debug_assertions)]
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    pub(crate) fn pop_into_revisions<'p, Db: Database>(
        &mut self,
        key: crate::cycle::FunctionKey,
        iteration: IterationStamp,
        dealing: (&'p crate::reading::Pools<Db>, &mut crate::reading::Lanes),
        #[cfg(debug_assertions)] push_len: usize,
        waiting: Waiting<Db>,
    ) -> CompletedQuery<'p, Db> {
        let active_query = self.pop_active_query(
            key,
            #[cfg(debug_assertions)]
            push_len,
        );
        let completion = active_query.prepare_completion::<Db>(iteration, false, waiting);
        completion.finish_edges(active_query.input_outputs.drain(), dealing)
    }

    pub(crate) fn pop_detached_completion<Db: Database>(
        &mut self,
        key: crate::cycle::FunctionKey,
        iteration: IterationStamp,
        detached_input_outputs: DetachedInputOutputs,
        force_extra: bool,
        #[cfg(debug_assertions)] push_len: usize,
        waiting: Waiting<Db>,
    ) -> QueryCompletion<Db> {
        let active_query = self.pop_active_query(
            key,
            #[cfg(debug_assertions)]
            push_len,
        );
        let completion = active_query.prepare_completion::<Db>(iteration, force_extra, waiting);
        let DetachedInputOutputs(mut reusable_frame_input_outputs) = detached_input_outputs;
        reusable_frame_input_outputs.clear();
        active_query.input_outputs = reusable_frame_input_outputs;
        completion
    }

    pub(crate) fn pop_active_query(
        &mut self,
        key: crate::cycle::FunctionKey,
        #[cfg(debug_assertions)] push_len: usize,
    ) -> &mut ActiveQuery {
        #[cfg(debug_assertions)]
        assert_eq!(push_len, self.len(), "unbalanced push/pop");
        debug_assert_ne!(self.len, 0, "too many pops");
        self.len -= 1;
        let active_query = &mut self.stack[self.len];
        debug_assert_eq!(active_query.database_key_index, key, "unbalanced push/pop");
        active_query
    }
}

pub(crate) struct QueryCompletion<Db: crate::Database> {
    changed_at: Revision,
    durability: Durability,
    untracked_read: bool,
    extra: QueryRevisionsExtra<Db>,
    #[cfg(feature = "accumulator")]
    accumulated_inputs: AtomicInputAccumulatedValues,
    stale_tracked_structs: Vec<(Identity, Id)>,
}

impl<Db: Database> QueryCompletion<Db> {
    /// Builds the [`CompletedQuery`] from the given edges, leaving `input_outputs` empty
    /// for reuse.
    pub(crate) fn finish<'p>(
        self,
        input_outputs: &mut FxIndexSet<QueryEdge>,
        dealing: (&'p crate::reading::Pools<Db>, &mut crate::reading::Lanes),
    ) -> CompletedQuery<'p, Db> {
        // `QueryEdge` is `Copy`, so copy the edges in their existing order, then clear the set.
        // This preserves the dependency order of `drain(..)` while using a plain slice iterator
        // and bypassing `drain`'s generic index-removal bookkeeping. For a full drain, that
        // bookkeeping clears the hash table; there are no remaining indices to rebuild.
        let completed = self.finish_edges(input_outputs.iter().copied(), dealing);
        clear_input_outputs(input_outputs);
        completed
    }

    fn finish_edges<'p>(
        self,
        edges: impl ExactSizeIterator<Item = QueryEdge>,
        (pools, lanes): (&'p crate::reading::Pools<Db>, &mut crate::reading::Lanes),
    ) -> CompletedQuery<'p, Db> {
        let extra = self.extra;
        let origin_and_extra = OriginAndExtra::derived_in(edges, self.untracked_read, pools, lanes);
        CompletedQuery {
            revisions: Pending::new(
                pools,
                crate::zalsa_local::Building::begin(
                    QueryRevisions {
                        changed_at: self.changed_at,
                        durability: self.durability,
                        origin_and_extra,
                        #[cfg(feature = "accumulator")]
                        accumulated_inputs: self.accumulated_inputs,
                        #[cfg(feature = "persistence")]
                        flags: crate::sync::atomic::AtomicU8::new(0),
                    },
                    extra,
                ),
            ),
            stale_tracked_structs: self.stale_tracked_structs,
        }
    }
}

fn should_discard_table(len: usize, capacity: usize) -> bool {
    // Clearing a nonempty hash table resets its control bytes in O(capacity). One large
    // query can leave thousands of small queries paying for the same oversized table.
    // The 16K floor avoids reallocating ordinary sets as query sizes fluctuate.
    const MIN_DISCARD_CAPACITY: usize = 16_384;

    // Consecutive cycle participants often have similarly large dependency sets.
    // Keep the allocation until a query uses less than half of it, allowing for
    // the spare capacity left when the table doubles in size.
    capacity >= MIN_DISCARD_CAPACITY && len < capacity.div_ceil(2)
}

/// Clears the thread-local set of flattened cycle dependencies.
fn clear_input_outputs(edges: &mut FxIndexSet<QueryEdge>) {
    if should_discard_table(edges.len(), edges.capacity()) {
        *edges = FxIndexSet::default();
    } else {
        edges.clear();
    }
}

/// The state of a completed query.
pub struct CompletedQuery<'p, Db: crate::Database> {
    /// Inputs and outputs accumulated during query execution.
    pub(crate) revisions: Pending<'p, Db>,

    /// The keys of any tracked structs that were created in a previous execution of the
    /// query but not the current one, and should be marked as stale.
    pub(crate) stale_tracked_structs: Vec<(Identity, Id)>,
}

/// The revisions of a query that is complete, which hold slots of the pools of the storage: until they are made into a memo, the pools
/// borrow is what gives the slots back if they are dropped, as a panic unwinding through the query does.
pub(crate) struct Pending<'p, Db: crate::Database> {
    /// The pools, until the revisions are made into a memo: then there are none to give back to.
    pools: Option<&'p crate::reading::Pools<Db>>,
    revisions: crate::zalsa_local::Building<Db>,
}

impl<'p, Db: crate::Database> CompletedQuery<'p, Db> {
    /// A query that is complete, for revisions that hold slots of `pools`.
    pub(crate) fn new(
        pools: &'p crate::reading::Pools<Db>,
        revisions: crate::zalsa_local::Building<Db>,
    ) -> Self {
        Self {
            revisions: Pending::new(pools, revisions),
            stale_tracked_structs: Vec::new(),
        }
    }

    /// The revisions, whose slots are held from here on by the memo that is made of them: the exchange that ends the handle.
    #[inline(always)]
    pub(crate) fn into_revisions(self) -> crate::zalsa_local::Building<Db> {
        self.revisions.into_revisions()
    }
}

impl<'p, Db: crate::Database> Pending<'p, Db> {
    #[inline(always)]
    pub(crate) fn new(
        pools: &'p crate::reading::Pools<Db>,
        revisions: crate::zalsa_local::Building<Db>,
    ) -> Self {
        Self {
            pools: Some(pools),
            revisions,
        }
    }

    #[inline(always)]
    pub(crate) fn into_revisions(mut self) -> crate::zalsa_local::Building<Db> {
        self.pools = None;
        std::mem::replace(&mut self.revisions, crate::zalsa_local::Building::empty())
    }

    /// The query is dropped before its memo is made: a panic unwinds through where it is held.
    #[cold]
    #[inline(never)]
    fn give_back_unwound(&mut self, pools: &crate::reading::Pools<Db>) {
        self.revisions.give_back(pools);
    }
}

impl<Db: crate::Database> std::ops::Deref for Pending<'_, Db> {
    type Target = crate::zalsa_local::Building<Db>;

    #[inline(always)]
    fn deref(&self) -> &Self::Target {
        &self.revisions
    }
}

impl<Db: crate::Database> std::ops::DerefMut for Pending<'_, Db> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.revisions
    }
}

impl<Db: crate::Database> Drop for Pending<'_, Db> {
    #[inline(always)]
    fn drop(&mut self) {
        if let Some(pools) = self.pools {
            self.give_back_unwound(pools);
        }
    }
}

struct CapturedQuery {
    database_key_index: DatabaseKeyIndex,
    /// What the ingredient of the query is called, found when the stack was captured: a key does not know its name.
    name: &'static str,
    durability: Durability,
    changed_at: Revision,
    cycle_heads: Box<[CapturedHead]>,
}

/// A cycle head that a captured query is in a cycle with.
#[derive(Debug)]
struct CapturedHead {
    database_key_index: DatabaseKeyIndex<crate::zalsa::Function>,
    name: &'static str,
    iteration: u8,
}

impl fmt::Debug for CapturedQuery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut debug_struct = f.debug_struct("CapturedQuery");
        debug_struct
            .field("database_key_index", &self.database_key_index)
            .field("durability", &self.durability)
            .field("changed_at", &self.changed_at);
        if !self.cycle_heads.is_empty() {
            debug_struct.field("cycle_heads", &self.cycle_heads);
        }
        debug_struct.finish()
    }
}

impl ActiveQuery {
    /// The queries and inputs this query has read so far.
    fn read_keys(&self) -> impl Iterator<Item = DatabaseKeyIndex> + '_ {
        self.input_outputs
            .edges
            .iter()
            .filter(|edge| matches!(edge.kind(), crate::zalsa_local::QueryEdgeKind::Input))
            .map(|edge| edge.key())
    }
}

/// What the query that is running has read so far, by the name of what it read and how many times, most first: what
/// the memo it will make depends on. Empty when no query is running. For saying, in the log, why a memo is not out of
/// date when something it should have read has changed: the thing is not in this list.
pub fn current_query_inputs() -> Vec<(crate::IngredientIndex, u64)> {
    crate::with_attached_local(|local| {
        local
            .try_with_query_stack(|stack| {
                let mut counted: std::collections::HashMap<crate::IngredientIndex, u64> =
                    std::collections::HashMap::new();
                if let Some(active) = stack.last() {
                    for key in active.read_keys() {
                        *counted.entry(key.ingredient_index().erase()).or_default() += 1;
                    }
                }
                let mut sorted: Vec<(crate::IngredientIndex, u64)> = counted.into_iter().collect();
                sorted.sort_by_key(|(index, count)| (std::cmp::Reverse(*count), *index));
                sorted
            })
            .unwrap_or_default()
    })
    .unwrap_or_default()
}

/// What the query that is running has read so far, in the order it read it, by the name of what it read and its number:
/// the order a memo's dependencies are verified in, and verifying stops at the first that changed. Empty when no query is
/// running.
pub fn current_query_inputs_in_order() -> Vec<(crate::IngredientIndex, u64)> {
    crate::with_attached_local(|local| {
        local
            .try_with_query_stack(|stack| {
                stack
                    .last()
                    .map(|active| {
                        active
                            .read_keys()
                            .map(|key| {
                                (
                                    key.ingredient_index().erase(),
                                    crate::plumbing::AsId::as_id(&key.key_index()).as_bits(),
                                )
                            })
                            .collect()
                    })
                    .unwrap_or_default()
            })
            .unwrap_or_default()
    })
    .unwrap_or_default()
}

pub struct Backtrace(Box<[CapturedQuery]>);

impl Backtrace {
    pub fn capture<Db: crate::Database>(zalsa: &crate::zalsa::Zalsa<Db>) -> Option<Self> {
        crate::with_attached_local(|local| {
            local.try_with_query_stack(|stack| {
                Backtrace(
                    stack
                        .iter()
                        .rev()
                        .map(|query| CapturedQuery {
                            database_key_index: query.database_key_index.erase(),
                            name: zalsa
                                .ingredient_at(query.database_key_index.ingredient_index().erase())
                                .debug_name(),
                            durability: query.durability,
                            changed_at: query.changed_at,
                            cycle_heads: query
                                .shown_heads
                                .iter()
                                .map(|(key, stamp)| CapturedHead {
                                    database_key_index: *key,
                                    name: zalsa
                                        .ingredient_at(key.ingredient_index().erase())
                                        .debug_name(),
                                    iteration: stamp.iteration(),
                                })
                                .collect(),
                        })
                        .collect(),
                )
            })
        })?
    }
}

impl fmt::Debug for Backtrace {
    fn fmt(&self, fmt: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(fmt, "Backtrace ")?;

        let mut dbg = fmt.debug_list();

        for frame in &self.0 {
            dbg.entry(&frame);
        }

        dbg.finish()
    }
}

impl fmt::Display for Backtrace {
    fn fmt(&self, fmt: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(fmt, "query stacktrace:")?;
        let full = fmt.alternate();
        let indent = "             ";
        for (
            idx,
            &CapturedQuery {
                database_key_index,
                name,
                durability,
                changed_at,
                ref cycle_heads,
            },
        ) in self.0.iter().enumerate()
        {
            write!(
                fmt,
                "{idx:>4}: {name}({:?})",
                database_key_index.key_index()
            )?;
            if full {
                write!(fmt, " -> ({changed_at:?}, {durability:#?}")?;
                write!(fmt, ")")?;
            }
            writeln!(fmt)?;
            if !cycle_heads.is_empty() {
                write!(fmt, "{indent}cycle heads: ")?;
                for (idx, head) in cycle_heads.iter().enumerate() {
                    if idx != 0 {
                        write!(fmt, ", ")?;
                    }
                    write!(
                        fmt,
                        "{}({:?}) -> iteration = {}",
                        head.name,
                        head.database_key_index.key_index(),
                        head.iteration
                    )?;
                }
                writeln!(fmt)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::QueryEdgeSet;
    use crate::zalsa_local::QueryEdge;
    use crate::{DatabaseKeyIndex, Id, IngredientIndex};

    #[test]
    fn edge_order_and_uniqueness_survive_indexing_and_reuse() {
        let key = |id| DatabaseKeyIndex::new(IngredientIndex::new(0), id);
        let first = Id::from_bits(1);
        let mut edges: Vec<_> = (1..=64)
            .map(|i| QueryEdge::input(key(Id::from_bits(i))))
            .collect();
        edges.insert(QueryEdgeSet::LINEAR_LIMIT, QueryEdge::output(key(first)));
        // Generations compare differently but have the same hash.
        edges.push(QueryEdge::input(key(first.with_generation(1))));

        let mut set = QueryEdgeSet::default();
        for (i, &edge) in edges.iter().enumerate() {
            assert!(set.insert(edge));
            assert!(!set.insert(edge));
            assert!(!set.insert(edges[0]));
            assert_eq!(set.index.is_empty(), i < QueryEdgeSet::LINEAR_LIMIT);
        }
        assert_eq!(set.edges, edges);

        let mut drain = set.drain();
        assert_eq!(drain.next(), Some(edges[0]));
        assert_eq!(drain.len(), edges.len() - 1);
        drop(drain);
        assert!(set.is_empty());

        edges.reverse();
        set.extend(edges.iter().copied());
        set.extend(edges.iter().copied());
        assert!(set.drain().eq(edges));
    }

    #[test]
    fn a_small_query_after_a_large_one_discards_only_the_index() {
        let mut set = QueryEdgeSet::default();
        let ingredient = IngredientIndex::new(0);
        set.extend(
            (1..=16_384)
                .map(|i| QueryEdge::input(DatabaseKeyIndex::new(ingredient, Id::from_bits(i)))),
        );
        let capacity = set.edges.capacity();
        let first = set.drain().next().unwrap();
        assert_ne!(set.index.capacity(), 0);

        set.insert(first);
        set.clear();
        assert_eq!(set.index.capacity(), 0);
        assert_eq!(set.edges.capacity(), capacity);
    }
}
