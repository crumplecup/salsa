use std::fmt;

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
    cycle::{CycleHeads, IterationStamp},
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

    /// Why a read of this query gave no value, if one did: what it computes is then not published.
    pub(crate) stopped: bool,

    /// The scopes that this query has open in which what it reads is not recorded (see `keyed::unrecorded`). It is the query's own: what a
    /// query that it runs reads is recorded as it always is, whoever asked for it.
    #[cfg(feature = "persistence")]
    pub(crate) unrecorded: Scope,
}

/// How many scopes read without recording what they read, in what is running, and the lowest durability of what they have read.
#[cfg(feature = "persistence")]
#[derive(Debug, Clone, Copy)]
pub(crate) struct Scope {
    open: u32,
    durability: Durability,
}

#[cfg(feature = "persistence")]
impl Scope {
    pub(crate) const fn new() -> Self {
        Scope {
            open: 0,
            durability: Durability::NEVER_CHANGE,
        }
    }

    /// Opens a scope: the outermost starts counting the durability anew.
    pub(crate) fn open(&mut self) {
        if self.open == 0 {
            self.durability = Durability::NEVER_CHANGE;
        }
        self.open += 1;
    }

    pub(crate) fn close(&mut self) {
        self.open -= 1;
    }

    /// Whether what is read now is not recorded.
    #[inline(always)]
    pub(crate) const fn is_open(&self) -> bool {
        self.open > 0
    }

    /// A read that was not recorded, whose durability is what a reader that depends on it says.
    pub(crate) fn note(&mut self, durability: Durability) {
        self.durability = self.durability.min(durability);
    }

    pub(crate) const fn durability(&self) -> Durability {
        self.durability
    }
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
        // The frame is fresh, which the guard that calls this says in its type: there are no edges to lose.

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

/// What a running query has that is of the database: what it has accumulated, and the cycle heads that it depends on. It goes into the
/// revisions when the query completes. It is the frame's own, next to the record of the query that is the same for every database.
pub(crate) struct Waiting<Db: crate::storage_layout::HasJars> {
    #[cfg(feature = "accumulator")]
    pub(crate) accumulated: AccumulatedMap<Db>,
    /// What the query has read of what rounds hold, and the heads that it depends on for it.
    pub(crate) reached: Reached<Db>,
    /// The heads that the query was told completed, and not that it depends on them: what runs under it reads this to know how a head that
    /// it depends on completed, and the query reads it to say how the heads that it depends on did. It is not part of what the query
    /// made, and goes when it completes.
    pub(crate) known: CycleHeads<Db>,
}

/// How a read found the memo that a round holds, which is what the frame is told of the read: the door is what says what the read makes
/// of the reader.
pub(crate) enum Door<'a, Db: crate::storage_layout::HasJars> {
    /// A memo that a round holds, put with `driver`, which names the heads that it depends on: the reader depends on those.
    Unsettled {
        heads: &'a CycleHeads<Db>,
        driver: Option<crate::round::Driven>,
    },
    /// The memo of a head that is running, which drives the reader: it depends on that head alone, whatever the memo depended on.
    Head {
        head: crate::cycle::HeadKey<Db>,
        driven: crate::round::Driven,
    },
}

/// What a running query has read of what rounds hold, so far, and the heads that it depends on for it: nothing is told of one without
/// the other, because the only way in is [`Reached::through`], which a [`Door`] is the key of. What it read says whether what the query
/// makes is final, and what drives it if it is not; the heads say which cycle it is in.
pub(crate) struct Reached<Db: crate::storage_layout::HasJars> {
    heads: CycleHeads<Db>,
    depends: crate::round::Depends,
}

impl<Db: crate::storage_layout::HasJars> Default for Reached<Db> {
    fn default() -> Self {
        Self {
            heads: CycleHeads::default(),
            depends: crate::round::Depends::Nothing,
        }
    }
}

impl<Db: crate::storage_layout::HasJars> Reached<Db> {
    /// Told of a read through `door`, by the query `me`. Reading more can only add to what it has.
    #[inline(always)]
    pub(crate) fn through(&mut self, door: Door<'_, Db>, me: crate::cycle::FunctionKey) {
        match door {
            Door::Unsettled { heads, driver } => {
                self.depends = self.depends.after(driver, me);
                if !heads.is_empty() {
                    self.heads.extend(heads);
                }
            }
            Door::Head { head, driven } => {
                self.depends = self.depends.after(Some(driven), me);
                self.heads.insert(head);
            }
        }
    }

    /// The heads that the query depends on.
    pub(crate) fn heads(&self) -> &CycleHeads<Db> {
        &self.heads
    }

    /// The heads, when the query completes: what it read of what rounds hold goes with it.
    pub(crate) fn into_heads(self) -> CycleHeads<Db> {
        self.heads
    }

    /// What it has read of what rounds hold.
    pub(crate) fn depends(&self) -> crate::round::Depends {
        self.depends
    }

    /// The heads that the query depends on, which it no longer does: they are the cycle's to hand on.
    pub(crate) fn take_heads(&mut self) -> CycleHeads<Db> {
        std::mem::take(&mut self.heads)
    }

    /// What it read of what rounds hold, which says whether what it made is final and what drives it if it is not.
    pub(crate) fn take_depends(&mut self) -> crate::round::Depends {
        std::mem::take(&mut self.depends)
    }
}

impl<Db: crate::storage_layout::HasJars> Default for Waiting<Db> {
    fn default() -> Self {
        Waiting {
            #[cfg(feature = "accumulator")]
            accumulated: AccumulatedMap::default(),
            reached: Reached::default(),
            known: CycleHeads::default(),
        }
    }
}

/// A running query: its record, and what it has of the database. A guard owns it from the query's start to its end, and lends it,
/// exclusively, to what the query runs; the frames below it are lent to it as [`Link`]s, which can be looked at and not written.
pub(crate) struct Frame<Db: crate::storage_layout::HasJars> {
    pub(crate) query: ActiveQuery,
    pub(crate) waiting: Waiting<Db>,
}

/// A frame that nothing runs in, and is clean: the only way to start a frame that was used before. The only way to have one is to complete
/// the query that ran in a frame, which leaves it clean (what the query had is in its revisions), so a query never starts on what an earlier
/// one left.
pub(crate) struct Spare<Db: crate::storage_layout::HasJars>(Box<Frame<Db>>);

impl<Db: Database> Spare<Db> {
    /// Starts a query in this frame.
    pub(crate) fn begin(
        self,
        database_key_index: DatabaseKeyIndex<crate::zalsa::Function>,
    ) -> Box<Frame<Db>> {
        let Spare(mut frame) = self;
        frame.query.reset_for(database_key_index);
        frame
    }
}

impl<Db: Database> Frame<Db> {
    /// A frame for a query, when there is none that was used before.
    pub(crate) fn new(database_key_index: DatabaseKeyIndex<crate::zalsa::Function>) -> Self {
        Frame {
            query: ActiveQuery::new(database_key_index),
            waiting: Waiting::default(),
        }
    }
}

impl<Db: Database> Frame<Db> {
    /// Completes the query that ran in this frame, whose edges are given to the pools: the exchange of the frame for the revisions
    /// of the query, and for the frame again, with nothing left in it.
    pub(crate) fn complete<'p>(
        mut self: Box<Self>,
        iteration: IterationStamp,
        dealing: (&'p crate::reading::Pools<Db>, &mut crate::reading::Lanes),
    ) -> (CompletedQuery<'p, Db>, Spare<Db>) {
        let waiting = std::mem::take(&mut self.waiting);
        let completion = self
            .query
            .prepare_completion::<Db>(iteration, false, waiting);
        let completed = completion.finish_edges(self.query.input_outputs.drain(), dealing);
        (completed, Spare(self))
    }

    /// Completes the query as [`Self::complete`] does, with the edges left to be built from `detached_input_outputs`, which are given back
    /// to the frame, empty, to be used again.
    pub(crate) fn complete_detached(
        mut self: Box<Self>,
        iteration: IterationStamp,
        detached_input_outputs: DetachedInputOutputs,
        force_extra: bool,
    ) -> (QueryCompletion<Db>, Spare<Db>) {
        let waiting = std::mem::take(&mut self.waiting);
        let completion = self
            .query
            .prepare_completion::<Db>(iteration, force_extra, waiting);
        let DetachedInputOutputs(mut reusable_frame_input_outputs) = detached_input_outputs;
        reusable_frame_input_outputs.clear();
        self.query.input_outputs = reusable_frame_input_outputs;
        (completion, Spare(self))
    }
}

/// The frames below the one that runs, as it is lent them: the query that asked for it, and the ones that asked that one. Shared, so that
/// they are looked at (a backtrace, the keys of the path of a cycle) and not written; and covariant, so that it is lent on for less like any
/// shared reference. It holds the whole frame, so what a query depends on is read from the frame that has it, and is kept nowhere else.
pub(crate) struct Link<'a, Db: crate::storage_layout::HasJars> {
    pub(crate) frame: &'a Frame<Db>,
    pub(crate) up: Option<&'a Link<'a, Db>>,
}

impl<Db: crate::storage_layout::HasJars> Clone for Link<'_, Db> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<Db: crate::storage_layout::HasJars> Copy for Link<'_, Db> {}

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
            stopped: false,
            #[cfg(feature = "persistence")]
            unrecorded: Scope::new(),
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
            reached,
            known: _,
        } = waiting;
        let mut cycle_heads = reached.into_heads();
        let &mut Self {
            #[cfg(feature = "persistence")]
            ref mut ownership,
            database_key_index: _,
            durability,
            changed_at,
            input_outputs: _,
            untracked_read,
            ref mut tracked_struct_ids,
            // A frame that was stopped is dropped, not completed.
            stopped: _,
            #[cfg(feature = "persistence")]
                unrecorded: _,
            #[cfg(feature = "accumulator")]
            accumulated_inputs,
        } = self;

        #[cfg(feature = "accumulator")]
        let accumulated_inputs = AtomicInputAccumulatedValues::new(accumulated_inputs);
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
            #[cfg(feature = "accumulator")]
            accumulated_inputs,
            stopped,
            #[cfg(feature = "persistence")]
            unrecorded,
        } = self;
        #[cfg(feature = "persistence")]
        {
            *ownership = None;
            *unrecorded = Scope::new();
        }
        *database_key_index = new_database_key_index;
        *durability = Durability::MAX;
        *changed_at = Revision::start();
        *untracked_read = false;
        *stopped = false;
        debug_assert!(
            input_outputs.is_empty(),
            "the completion of the query that ran in the frame should have left it empty"
        );
        debug_assert!(
            tracked_struct_ids.is_empty(),
            "the completion of the query that ran in the frame should have left it empty"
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
    /// The iteration that the head is at, if it is iterating below the query; a head that has completed is at none.
    iteration: Option<u8>,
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
pub(crate) fn current_query_inputs<'r, Db: crate::Database, S: crate::round::Standing<'r, Db>>(
    local: &crate::zalsa_local::Local<'_, 'r, Db, S>,
) -> Vec<(crate::IngredientIndex, u64)> {
    let mut counted: std::collections::HashMap<crate::IngredientIndex, u64> =
        std::collections::HashMap::new();
    local.with_active_query(|active| {
        for key in active.read_keys() {
            *counted.entry(key.ingredient_index().erase()).or_default() += 1;
        }
    });
    let mut sorted: Vec<(crate::IngredientIndex, u64)> = counted.into_iter().collect();
    sorted.sort_by_key(|(index, count)| (std::cmp::Reverse(*count), *index));
    sorted
}

/// What the query that is running has read so far, in the order it read it, by the name of what it read and its number:
/// the order a memo's dependencies are verified in, and verifying stops at the first that changed. Empty when no query is
/// running.
pub(crate) fn current_query_inputs_in_order<
    'r,
    Db: crate::Database,
    S: crate::round::Standing<'r, Db>,
>(
    local: &crate::zalsa_local::Local<'_, 'r, Db, S>,
) -> Vec<(crate::IngredientIndex, u64)> {
    local
        .with_active_query(|active| {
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
}

pub struct Backtrace(Box<[CapturedQuery]>);

impl Backtrace {
    /// The queries that are running, innermost first, as the running query sees them.
    pub(crate) fn capture<'r, Db: crate::Database, S: crate::round::Standing<'r, Db>>(
        zalsa: &crate::zalsa::Zalsa<Db>,
        local: &crate::zalsa_local::Local<'_, 'r, Db, S>,
    ) -> Self {
        Backtrace(
            local
                .running()
                .map(|frame| CapturedQuery {
                    database_key_index: frame.query.database_key_index.erase(),
                    name: zalsa
                        .ingredient_at(frame.query.database_key_index.ingredient_index().erase())
                        .debug_name(),
                    durability: frame.query.durability,
                    changed_at: frame.query.changed_at,
                    cycle_heads: frame
                        .waiting
                        .reached
                        .heads()
                        .iter()
                        .map(|head| CapturedHead {
                            database_key_index: head.key(),
                            name: zalsa
                                .ingredient_at(head.key().ingredient_index().erase())
                                .debug_name(),
                            iteration: local
                                .round_of(head.key())
                                .map(|round| round.iteration().iteration()),
                        })
                        .collect(),
                })
                .collect(),
        )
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
                        "{}({:?}) -> ",
                        head.name,
                        head.database_key_index.key_index(),
                    )?;
                    match head.iteration {
                        Some(iteration) => write!(fmt, "iteration = {iteration}")?,
                        None => write!(fmt, "completed")?,
                    }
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
