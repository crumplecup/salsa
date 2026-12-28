use crate::Database;
use crate::slice_with_header::SliceWithHeader;
use crate::wishing_tree::Cell;
use std::cell::RefCell;
use std::fmt;
use std::fmt::Formatter;
use std::marker::PhantomData;
use std::num::NonZeroU32;
use std::panic::UnwindSafe;
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use rustc_hash::FxHashMap;
use thin_vec::ThinVec;

#[cfg(feature = "accumulator")]
use crate::accumulator::{
    Accumulator,
    accumulated_map::{AccumulatedMap, AtomicInputAccumulatedValues, InputAccumulatedValues},
};
use crate::active_query::{
    ActiveQuery, CompletedQuery, DetachedInputOutputs, QueryCompletion, QueryStack,
};
use crate::cycle::{AtomicIterationStamp, CycleHeads, IterationStamp, empty_cycle_heads};
use crate::durability::Durability;
use crate::key::DatabaseKeyIndex;
use crate::runtime::Stamp;
use crate::table::column::StructColumns;
use crate::table::{PageWriter, Slot, Table};
use crate::tracked_struct::{Identity, IdentityMap};
use crate::zalsa::{IngredientIndex, Zalsa};
use crate::{Cancelled, Id, Revision};

/// State that is specific to a single execution thread.
///
/// Internally, this type uses ref-cells.
///
/// **Note also that all mutations to the database handle (and hence
/// to the local-state) must be undone during unwinding.**
pub struct ZalsaLocal {
    /// Vector of active queries.
    ///
    /// Unwinding note: pushes onto this vector must be popped -- even
    /// during unwinding.
    query_stack: RefCell<QueryStack>,

    /// Stores the most recent page for a given ingredient.
    /// This is thread-local to avoid contention.
    ///
    /// What it holds is the right to write a page, which no other thread has.
    most_recent_pages: RefCell<FxHashMap<IngredientIndex, PageWriter>>,

    cancelled: CancellationToken,

    /// The slots of the pools of edges that this thread has been dealt.
    lanes: RefCell<crate::reading::Lanes>,

    /// How many scopes are reading without recording what they read (see `keyed::unrecorded`).
    #[cfg(feature = "persistence")]
    unrecorded: std::cell::Cell<u32>,

    /// How deep the query stack was when the outermost of them began: what is read in a deeper frame, a query
    /// that ran inside the scope, is recorded as it always is.
    #[cfg(feature = "persistence")]
    unrecorded_frame: std::cell::Cell<usize>,

    /// The lowest durability of what the scopes that do not record have read.
    #[cfg(feature = "persistence")]
    unrecorded_durability: std::cell::Cell<Durability>,
}

#[cfg(feature = "persistence")]
/// While alive, what the thread reads is not recorded as a dependency of the running query.
pub(crate) struct UnrecordedScope<'a>(&'a std::cell::Cell<u32>);

#[cfg(feature = "persistence")]
impl Drop for UnrecordedScope<'_> {
    fn drop(&mut self) {
        self.0.set(self.0.get() - 1);
    }
}

/// A cancellation token that can be used to cancel a query computation for a specific local `Database`.
#[derive(Default, Clone, Debug)]
pub struct CancellationToken(Arc<AtomicU8>);

impl CancellationToken {
    const CANCELLED_MASK: u8 = 0b01;
    const DISABLED_MASK: u8 = 0b10;

    /// Inform the database to cancel the current query computation.
    pub fn cancel(&self) {
        self.0.fetch_or(Self::CANCELLED_MASK, Ordering::Relaxed);
    }

    /// Check if the query computation has been requested to be cancelled.
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed) & Self::CANCELLED_MASK != 0
    }

    #[inline]
    fn set_cancellation_disabled(&self, disabled: bool) -> bool {
        // Only the owning database handle changes the disabled bit. Toggling
        // just that bit preserves concurrent cancellation requests.
        let was_disabled = self.0.load(Ordering::Relaxed) & Self::DISABLED_MASK != 0;
        if was_disabled != disabled {
            self.0.fetch_xor(Self::DISABLED_MASK, Ordering::Relaxed);
        }
        was_disabled
    }

    #[inline]
    fn should_trigger_local_cancellation(&self) -> bool {
        self.0.load(Ordering::Relaxed) == Self::CANCELLED_MASK
    }

    fn reset(&self) {
        self.0.store(0, Ordering::Relaxed);
    }
}

impl ZalsaLocal {
    pub(crate) fn new() -> Self {
        ZalsaLocal {
            query_stack: RefCell::new(QueryStack::default()),
            most_recent_pages: RefCell::new(FxHashMap::default()),
            cancelled: CancellationToken::default(),
            lanes: RefCell::new(crate::reading::Lanes::default()),
            #[cfg(feature = "persistence")]
            unrecorded: std::cell::Cell::new(0),
            #[cfg(feature = "persistence")]
            unrecorded_frame: std::cell::Cell::new(0),
            #[cfg(feature = "persistence")]
            unrecorded_durability: std::cell::Cell::new(Durability::NEVER_CHANGE),
        }
    }

    /// Gives back the slots of the pools this thread has been dealt, for the handle that is done.
    fn release_lanes(&self, pools: &crate::reading::Lists) {
        self.lanes.borrow_mut().release(pools);
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn unrecorded_scope(&self) -> UnrecordedScope<'_> {
        if self.unrecorded.get() == 0 {
            self.unrecorded_durability.set(Durability::NEVER_CHANGE);
            self.unrecorded_frame.set(self.stack_len());
        }
        self.unrecorded.set(self.unrecorded.get() + 1);
        UnrecordedScope(&self.unrecorded)
    }

    /// How many queries are running on this thread, the one that is starting not counted: how deep a chain of
    /// queries is, for the event that says a query began.
    pub(crate) fn query_depth(&self) -> usize {
        self.stack_len()
    }

    fn stack_len(&self) -> usize {
        self.with_query_stack(|stack| stack.len())
    }

    /// Whether what the running query reads is not to be recorded: a scope is open and it is the frame that
    /// opened it that reads.
    #[cfg(feature = "persistence")]
    #[inline]
    fn not_recording(&self) -> bool {
        self.unrecorded.get() > 0 && self.reads_in_unrecorded_frame()
    }

    /// Whether the frame that opened the innermost unrecorded scope is the one that reads: out of
    /// line, as it borrows the query stack, and is asked only while a keyed reader is at work.
    #[cfg(feature = "persistence")]
    #[cold]
    #[inline(never)]
    fn reads_in_unrecorded_frame(&self) -> bool {
        self.stack_len() == self.unrecorded_frame.get()
    }

    /// Only a keyed reader opens a scope that does not record.
    #[cfg(not(feature = "persistence"))]
    #[inline(always)]
    fn not_recording(&self) -> bool {
        false
    }

    #[cfg(feature = "persistence")]
    /// The lowest durability of what was read in the scopes that did not record it, since the outermost began.
    pub(crate) fn unrecorded_durability(&self) -> Durability {
        self.unrecorded_durability.get()
    }

    pub(crate) fn record_unfilled_pages(&mut self, table: &Table) {
        let most_recent_pages = self.most_recent_pages.get_mut();
        most_recent_pages
            .drain()
            .for_each(|(ingredient, page)| table.record_unfilled_page(ingredient, page));
    }

    /// Allocate a new id in `table` for the given ingredient
    /// storing `value`. Remembers the most recent page from this
    /// thread and attempts to reuse it.
    pub(crate) fn allocate<'db, T: Slot, Db: Database>(
        &self,
        zalsa: &'db Zalsa<Db>,
        ingredient: IngredientIndex,
        columns: &StructColumns,
        pages: &'db crate::table::owned::OwnedPages<T>,
        mut value: impl FnOnce(Id<crate::table::column::One<T>>) -> T,
    ) -> (Id<crate::table::column::One<T>>, &'db T) {
        // Fast-path, we already have an unfilled page available.
        if let Some(writer) = self.most_recent_pages.borrow_mut().get_mut(&ingredient) {
            match zalsa.table().allocate_owned(pages, writer, value) {
                Ok((id, value)) => return (id, value),
                Err(v) => value = v,
            }
        }

        self.allocate_cold(zalsa, ingredient, columns, pages, value)
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn allocate_cold<'db, T: Slot, Db: Database>(
        &self,
        zalsa: &'db Zalsa<Db>,
        ingredient: IngredientIndex,
        columns: &StructColumns,
        pages: &'db crate::table::owned::OwnedPages<T>,
        mut value: impl FnOnce(Id<crate::table::column::One<T>>) -> T,
    ) -> (Id<crate::table::column::One<T>>, &'db T) {
        let mut most_recent_pages = self.most_recent_pages.borrow_mut();

        // Find the most recent page, pushing a page if needed
        let writer = most_recent_pages.entry(ingredient).or_insert_with(|| {
            zalsa
                .table()
                .fetch_or_push_owned_writer::<T>(ingredient, || columns.shared())
        });

        loop {
            // Try to allocate an entry on that page
            match zalsa.table().allocate_owned(pages, writer, value) {
                // If successful, return
                Ok((id, value)) => return (id, value),

                // Otherwise, create a new page and try again.
                //
                // Note that we could try fetching a page again, but as we just filled one up
                // it is unlikely that there is a non-full one available.
                Err(v) => {
                    value = v;
                    *writer = zalsa.table().push_owned_writer(
                        ingredient,
                        columns.shared(),
                        crate::table::owned::OwnedMeta::of::<T>(),
                    );
                }
            }
        }
    }

    /// Runs `f` while holding a mutable borrow of the query stack.
    ///
    /// # Panics
    ///
    /// Panics if the stack is already borrowed. Calling either `with_query_stack`
    /// or `with_query_stack_mut` on the same stack from within `f` also panics.
    #[inline(always)]
    fn with_query_stack_mut<R>(&self, f: impl UnwindSafe + FnOnce(&mut QueryStack) -> R) -> R {
        f(&mut self.query_stack.borrow_mut())
    }

    /// Runs `f` while holding a shared borrow of the query stack.
    ///
    /// # Panics
    ///
    /// Panics if the stack is already mutably borrowed. Nested shared borrows
    /// are allowed, but calling `with_query_stack_mut` on the same stack from
    /// within `f` panics.
    #[inline(always)]
    pub(crate) fn with_query_stack<R>(&self, f: impl UnwindSafe + FnOnce(&QueryStack) -> R) -> R {
        f(&self.query_stack.borrow())
    }

    #[inline(always)]
    pub(crate) fn try_with_query_stack<R>(
        &self,
        f: impl UnwindSafe + FnOnce(&QueryStack) -> R,
    ) -> Option<R> {
        self.query_stack
            .try_borrow()
            .ok()
            .as_ref()
            .map(|stack| f(stack))
    }

    /// Copy the active keys so diagnostics can format the stack and panic after releasing its borrow.
    pub(crate) fn query_stack_keys(&self) -> Vec<DatabaseKeyIndex> {
        self.query_stack
            .borrow()
            .iter()
            .map(|query| query.database_key_index.erase())
            .collect()
    }

    /// Returns the index of the active query along with its *current* durability/changed-at
    /// information. As the query continues to execute, naturally, that information may change.
    #[inline]
    pub(crate) fn active_query(&self) -> Option<(DatabaseKeyIndex, Stamp)> {
        self.query_stack
            .borrow()
            .last()
            .map(|query| (query.database_key_index.erase(), query.stamp()))
    }

    /// What the running query has seen so far, for a `specify` that has the proof of it: the proof says a query is running, so
    /// there is nothing to check but what it has read, which is the one thing that is not known before. `running` is that query,
    /// as the proof has it.
    ///
    /// The proof is made only while a query runs and a query leaves the stack after its body, so an empty stack is a defect of salsa
    /// and a `debug_assert`; what is then given is the stamp of a read that nothing can vouch for (the lowest durability, changed now),
    /// which a query that reads it runs again for and never trusts.
    #[inline]
    pub(crate) fn running_context(
        &self,
        running: DatabaseKeyIndex,
        revision: Revision,
    ) -> (DatabaseKeyIndex, Stamp, CycleHeads) {
        let stack = self.query_stack.borrow();
        match stack.last() {
            Some(query) => (running, query.stamp(), query.cycle_heads().clone()),
            None => {
                debug_assert!(
                    false,
                    "the proof of a running query is held, but {running:?} is not on the stack"
                );
                (
                    running,
                    Stamp {
                        durability: Durability::MIN,
                        changed_at: revision,
                    },
                    CycleHeads::default(),
                )
            }
        }
    }

    /// Add an output to the current query's list of dependencies, returning whether it was new.
    pub(crate) fn add_output(&self, entity: DatabaseKeyIndex) -> bool {
        self.with_active_query_mut(|query| query.add_output(entity))
            .unwrap_or(false)
    }

    /// Runs `f` on the active query, if there is one.
    ///
    /// # Panics
    ///
    /// Panics if the query stack is already borrowed, even if it is empty.
    /// While `f` runs, the stack is mutably borrowed, so reading an input
    /// field through the same database handle also panics.
    #[inline(always)]
    fn with_active_query_mut<R>(
        &self,
        f: impl UnwindSafe + FnOnce(&mut ActiveQuery) -> R,
    ) -> Option<R> {
        let mut stack = self.query_stack.borrow_mut();
        // On an empty stack, release the borrow before dropping any user values in f.
        let Some(query) = stack.last_mut() else {
            std::hint::cold_path();
            return None;
        };
        Some(f(query))
    }

    /// Record a dependency on a fetched memo.
    #[inline(always)]
    pub(crate) fn report_tracked_read<Db: Database>(
        &self,
        input: DatabaseKeyIndex,
        revisions: &QueryRevisions<Db>,
        reading: crate::reading::Reading<'_, Db>,
    ) {
        if self.not_recording() {
            // A query is read inside a scope that says it reads fields only. It is recorded: a read that is not
            // would leave the running query without the cycles and the changes of what it read.
            crate::tracing::info!(
                "a query was read inside an unrecorded scope; the read is recorded: {input:?}"
            );
        }
        crate::tracing::debug!(
            "report_tracked_read(input={:?}, durability={:?}, changed_at={:?})",
            input,
            revisions.durability,
            revisions.changed_at
        );

        self.with_active_query_mut(|query| {
            let cycle_heads = if revisions.may_be_provisional() {
                revisions.cycle_heads(reading)
            } else if cfg!(feature = "accumulator") {
                empty_cycle_heads()
            } else {
                return query.add_read_simple(input, revisions.durability, revisions.changed_at);
            };
            query.add_read(input, revisions, cycle_heads, reading);
        });
    }

    /// Register that the active query reads the given input.
    /// Record a read that proves only the accumulated contributions of a query (see
    /// [`ActiveQuery::add_retained_contributions_read`]).
    #[cfg(all(feature = "persistence", feature = "accumulator"))]
    pub(crate) fn report_retained_contributions_read(
        &self,
        input: DatabaseKeyIndex,
        revision: Revision,
    ) {
        self.with_active_query_mut(|query| query.add_retained_contributions_read(input, revision));
    }

    #[inline(always)]
    pub(crate) fn report_tracked_read_simple(
        &self,
        input: DatabaseKeyIndex,
        durability: Durability,
        changed_at: Revision,
    ) {
        #[cfg(feature = "persistence")]
        if self.not_recording() {
            self.unrecorded_durability
                .set(self.unrecorded_durability.get().min(durability));
            return;
        }
        crate::tracing::debug!(
            "report_tracked_read(input={:?}, durability={:?}, changed_at={:?})",
            input,
            durability,
            changed_at
        );

        self.with_active_query_mut(|query| {
            query.add_read_simple(input, durability, changed_at);
        });
    }

    /// Update the active query's changed revision and return its durability.
    pub(crate) fn report_tracked_read_revision(&self, changed_at: Revision) -> Option<Durability> {
        if self.not_recording() {
            return None;
        }
        self.with_active_query_mut(|query| {
            query.add_changed_at(changed_at);
            query.stamp().durability
        })
    }

    /// Register that the current query read an untracked value
    ///
    /// # Parameters
    ///
    /// * `current_revision`, the current revision
    #[inline(always)]
    pub(crate) fn report_untracked_read(&self, current_revision: Revision) {
        self.with_active_query_mut(|query| query.add_untracked_read(current_revision));
    }

    /// Temporarily borrow the tracked identities of the active query.
    #[inline]
    pub(crate) fn with_tracked_struct_ids<R>(
        &self,
        f: impl UnwindSafe + FnOnce(&mut IdentityMap, DatabaseKeyIndex) -> R,
    ) -> Option<(Stamp, R)> {
        self.with_active_query_mut(|query| {
            let key = query.database_key_index.erase();
            let value = f(query.tracked_struct_ids_mut(), key);
            (query.stamp(), value)
        })
    }

    #[inline]
    pub(crate) fn cancellation_token(&self) -> CancellationToken {
        self.cancelled.clone()
    }

    #[inline]
    pub(crate) fn uncancel(&self) {
        self.cancelled.reset();
    }

    #[inline]
    pub fn should_trigger_local_cancellation(&self) -> bool {
        self.cancelled.should_trigger_local_cancellation()
    }

    #[cold]
    pub(crate) fn unwind_pending_write(&self) {
        Cancelled::PendingWrite.throw();
    }

    #[cold]
    pub(crate) fn unwind_cancelled(&self) {
        Cancelled::Local.throw();
    }

    #[inline]
    pub(crate) fn set_cancellation_disabled(&self, was_disabled: bool) -> bool {
        self.cancelled.set_cancellation_disabled(was_disabled)
    }
}

// Okay to implement as `ZalsaLocal`` is !Sync
// - `most_recent_pages` can't observe broken states as we cannot panic such that we enter an
//   inconsistent state
// - neither can `query_stack` as we require the closures accessing it to be `UnwindSafe`
impl std::panic::RefUnwindSafe for ZalsaLocal {}

/// The thread's state for one database: what does not depend on the database ([`ZalsaLocal`], which it derefs to), and what the
/// queries that are running have accumulated so far, which is in the shape of the database's accumulators.
///
/// What a running query has accumulated waits here, outside its frame, keyed by the frame's depth in the stack, so that the stack
/// (which a diagnostic reads with no database in hand) stays the same for every database. A frame that accumulates nothing has no entry,
/// and pushing or popping one touches nothing here.
pub struct DbLocal<Db: Database> {
    core: ZalsaLocal,
    #[cfg(feature = "accumulator")]
    staged: RefCell<Vec<(usize, AccumulatedMap<Db>)>>,
    /// The slots of the pool of extras that this thread has been dealt (the pool of extras is of the database, so the lane is).
    extra_lane: RefCell<crate::reading::ExtraLane<Db>>,
    _db: PhantomData<fn() -> Db>,
}

impl<Db: Database> std::ops::Deref for DbLocal<Db> {
    type Target = ZalsaLocal;

    #[inline(always)]
    fn deref(&self) -> &ZalsaLocal {
        &self.core
    }
}

impl<Db: Database> std::ops::DerefMut for DbLocal<Db> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut ZalsaLocal {
        &mut self.core
    }
}

impl<Db: Database> std::panic::RefUnwindSafe for DbLocal<Db> {}

impl<Db: Database> DbLocal<Db> {
    pub(crate) fn new() -> Self {
        Self {
            core: ZalsaLocal::new(),
            #[cfg(feature = "accumulator")]
            staged: RefCell::new(Vec::new()),
            extra_lane: RefCell::new(crate::reading::ExtraLane::default()),
            _db: PhantomData,
        }
    }

    /// What publishes revisions into the pools of `zalsa`, with the slots that this thread has been dealt.
    #[inline(always)]
    pub(crate) fn publishing<'a>(
        &'a self,
        zalsa: &'a crate::zalsa::Zalsa<Db>,
    ) -> crate::reading::Publishing<'a, Db> {
        crate::reading::Publishing {
            pools: &zalsa.store.pools,
            lane: &self.extra_lane,
        }
    }

    /// Gives back the slots of the pools this thread has been dealt, for the handle that is done.
    pub(crate) fn release_all_lanes(&self, pools: &crate::reading::Pools<Db>) {
        self.core.release_lanes(pools);
        self.extra_lane.borrow_mut().release(&pools.extras);
    }
}

impl<Db: Database> DbLocal<Db> {
    #[inline]
    pub(crate) fn push_query(
        &self,
        database_key_index: DatabaseKeyIndex<crate::zalsa::Function>,
    ) -> ActiveQueryGuard<'_, Db> {
        self.core.with_query_stack_mut(|stack| {
            stack.push_new_query(database_key_index);

            ActiveQueryGuard {
                local_state: self,
                database_key_index,
                #[cfg(debug_assertions)]
                push_len: stack.len(),
            }
        })
    }

    /// What the frame at `depth` has accumulated, which is nothing if it accumulated nothing.
    #[cfg(feature = "accumulator")]
    #[inline]
    fn take_staged(&self, depth: usize) -> AccumulatedMap<Db> {
        let mut staged = self.staged.borrow_mut();
        match staged.last() {
            Some((at, _)) if *at == depth => staged.pop().map(|(_, map)| map).unwrap_or_default(),
            _ => AccumulatedMap::default(),
        }
    }

    /// Add a value to what the running query has accumulated.
    ///
    /// Returns `Err` if not in a query.
    #[cfg(feature = "accumulator")]
    pub(crate) fn accumulate<A: Accumulator>(&self, value: A) -> Result<(), ()>
    where
        Db: crate::zalsa::StoresJar<crate::accumulator::JarImpl<A>>,
    {
        let depth = self.core.with_query_stack(|stack| stack.len());
        if depth == 0 {
            return Err(());
        }
        let mut staged = self.staged.borrow_mut();
        if staged.last().is_none_or(|(at, _)| *at != depth) {
            staged.push((depth, AccumulatedMap::default()));
        }
        if let Some((_, map)) = staged.last_mut() {
            map.accumulate(value);
        }
        Ok(())
    }

    /// [`Self::accumulate`] for the query `running`, whose [`Query`](crate::Query) was made when it was the one running: there is
    /// nothing to report if it is not, which is a defect and not an error of the caller.
    #[cfg(feature = "accumulator")]
    pub(crate) fn accumulate_by<A: Accumulator>(&self, running: DatabaseKeyIndex, value: A)
    where
        Db: crate::zalsa::StoresJar<crate::accumulator::JarImpl<A>>,
    {
        let accumulated = self.accumulate(value).is_ok();
        debug_assert!(
            accumulated,
            "{running:?} accumulated with no query on the stack"
        );
    }
}

/// Summarizes "all the inputs that a query used" and "all the outputs it has written to".
// #[derive(Clone)] cloning this is expensive, so we don't derive
pub struct QueryRevisions<Db: Database> {
    /// The most revision in which some input changed.
    pub(crate) changed_at: Revision,

    /// Minimum durability of the inputs to this query.
    pub(crate) durability: Durability,

    /// The query origin and optional data for tracked structs, cycles, and accumulators.
    pub(crate) origin_and_extra: OriginAndExtra<Db>,

    /// [`InputAccumulatedValues::Empty`] if any input read during the query's execution
    /// has any direct or indirect accumulated values.
    ///
    /// Note that this field could be in `QueryRevisionsExtra` as it is only relevant
    /// for accumulators, but we get it for free anyways due to padding.
    #[cfg(feature = "accumulator")]
    pub(super) accumulated_inputs: AtomicInputAccumulatedValues,

    /// Bit 0: cycle heads are verified final. Bit 1: a layer swap made this
    /// memo out of date regardless of its inputs. Bit 2: its accumulator input
    /// summary changed since restoration. Bit 3: its historical contributions
    /// no longer match. Bit 4: it has contributors or a snapshot, or had (see
    /// `has_accumulator_state`). Sharing one byte preserves
    /// the compact layout of every memo's revisions.
    pub(super) flags: crate::sync::atomic::AtomicU8,
}

impl<Db: Database> QueryRevisions<Db> {
    pub(crate) fn set_iteration_count(
        &self,
        database_key_index: crate::cycle::FunctionKey,
        iteration: IterationStamp,
        reading: crate::reading::Reading<'_, Db>,
    ) {
        let Some(extra) = self.extra(reading) else {
            return;
        };
        debug_assert!(extra.iteration.load() <= iteration);

        extra.iteration.store_iteration(iteration);

        extra
            .cycle_heads
            .update_iteration_count(database_key_index, iteration);
    }

    /// Verification can change side-output summaries without replacing a memo
    /// or changing its return value. Such a change invalidates both ingredient
    /// reuse and reuse of this memo's original encoded bytes.
    #[cfg(feature = "accumulator")]
    #[inline]
    pub(crate) fn update_accumulated_inputs(
        &self,
        zalsa: &Zalsa<Db>,
        key: DatabaseKeyIndex,
        inputs: crate::accumulator::accumulated_map::InputAccumulatedValues,
    ) {
        // Only a memo with contributors or a snapshot has a say in them: for the rest this is a load of the flags.
        #[cfg(feature = "persistence")]
        let inputs = if self.has_accumulator_state() {
            self.inputs_with_accumulator_state(inputs, zalsa.reading())
        } else {
            inputs
        };
        #[cfg(feature = "persistence")]
        if self.accumulated_inputs.load() != inputs {
            self.accumulator_summary_now_differs(zalsa, key);
        }
        #[cfg(not(feature = "persistence"))]
        let _ = (zalsa, key);
        self.accumulated_inputs.store(inputs);
    }

    /// Say that what the memo's inputs accumulate is not what it was, to what asks.
    #[cfg(all(feature = "accumulator", feature = "persistence"))]
    #[cold]
    #[inline(never)]
    fn accumulator_summary_now_differs(&self, zalsa: &Zalsa<Db>, key: DatabaseKeyIndex) {
        self.flags.fetch_or(4, Ordering::Release);
        zalsa
            .ingredient_at(key.ingredient_index())
            .accumulator_summary_changed();
    }

    /// Whether the memo has contributors or a snapshot, or did when the flag was last set: it is not false when it has either, and
    /// a memo that has neither is verified as upstream verifies it.
    #[cfg(all(feature = "accumulator", feature = "persistence"))]
    #[inline]
    pub(crate) fn has_accumulator_state(&self) -> bool {
        self.flags.load(Ordering::Relaxed) & 16 != 0
    }

    /// What the memo's contributors and snapshot make of what its inputs accumulate.
    #[cfg(all(feature = "accumulator", feature = "persistence"))]
    #[cold]
    #[inline(never)]
    fn inputs_with_accumulator_state(
        &self,
        inputs: crate::accumulator::accumulated_map::InputAccumulatedValues,
        reading: crate::reading::Reading<'_, Db>,
    ) -> crate::accumulator::accumulated_map::InputAccumulatedValues {
        if self.contribution_snapshot(reading).is_some() {
            crate::accumulator::accumulated_map::InputAccumulatedValues::Any
        } else {
            self.contributors(reading).map_or(inputs, |edges| {
                if edges.is_empty() {
                    crate::accumulator::accumulated_map::InputAccumulatedValues::Empty
                } else {
                    crate::accumulator::accumulated_map::InputAccumulatedValues::Any
                }
            })
        }
    }

    #[cfg(all(feature = "accumulator", feature = "persistence"))]
    pub(crate) fn accumulator_summary_changed(&self) -> bool {
        self.flags.load(Ordering::Acquire) & 4 != 0
    }

    /// Snapshot contributor links are independent of scalar validation edges.
    #[cfg(all(feature = "persistence", feature = "accumulator"))]
    pub(crate) fn contributors<'a>(
        &'a self,
        reading: crate::reading::Reading<'a, Db>,
    ) -> Option<&'a [QueryEdge]> {
        QueryRevisionsExtraInner::contributors_of(self.extra(reading))
    }

    #[cfg(all(feature = "persistence", feature = "accumulator"))]
    pub(crate) fn contribution_snapshot<'a>(
        &'a self,
        reading: crate::reading::Reading<'a, Db>,
    ) -> Option<&'a std::sync::Arc<crate::function::contribution_snapshot::ContributionSnapshot<Db>>>
    {
        (self.flags.load(Ordering::Acquire) & 8 == 0)
            .then(|| QueryRevisionsExtraInner::contribution_snapshot_of(self.extra(reading)))
            .flatten()
    }

    #[cfg(all(feature = "persistence", feature = "accumulator"))]
    pub(crate) fn invalidate_contribution_snapshot(
        &self,
        zalsa: &Zalsa<Db>,
        key: DatabaseKeyIndex,
    ) {
        self.flags.fetch_or(8 | 4, Ordering::Release);
        zalsa
            .ingredient_at(key.ingredient_index())
            .accumulator_summary_changed();
    }

    #[cfg(all(feature = "persistence", feature = "accumulator"))]
    pub(crate) fn shared_accumulated(
        &self,
        reading: crate::reading::Reading<'_, Db>,
    ) -> Option<std::sync::Arc<AccumulatedMap<Db>>> {
        let map = &self.extra(reading)?.accumulated;
        (!map.is_empty()).then(|| map.clone())
    }

    #[cfg(feature = "accumulator")]
    #[inline]
    pub(crate) fn accumulator_origin<'a>(
        &'a self,
        reading: crate::reading::Reading<'a, Db>,
    ) -> QueryOriginRef<'a> {
        #[cfg(feature = "persistence")]
        if let Some(edges) = self.contributors(reading) {
            return QueryOriginRef::Derived(QueryEdges::plain(edges));
        }
        self.origin(reading)
    }

    /// Gives the slot of the list of edges back to the pools, for revisions that are retired.
    pub(crate) fn give_back(&mut self, pools: &crate::reading::Pools<Db>) {
        self.origin_and_extra.give_back(pools);
    }

    #[inline]
    pub(crate) fn verified_final(&self, order: Ordering) -> bool {
        self.flags.load(order) & 1 != 0
    }

    #[inline]
    pub(crate) fn set_verified_final(&self, value: bool, order: Ordering) {
        #[cfg(feature = "persistence")]
        if value {
            self.flags.fetch_or(1, order);
        } else {
            self.flags.fetch_and(!1, order);
        }
        // Without persistence no other flag is ever set: a store, as of a plain boolean.
        #[cfg(not(feature = "persistence"))]
        self.flags.store(u8::from(value), order);
    }

    #[cfg(feature = "persistence")]
    #[inline]
    pub(crate) fn out_of_date(&self, order: Ordering) -> bool {
        self.flags.load(order) & 2 != 0
    }

    /// Only a memo layer or a restore makes a memo out of date.
    #[cfg(not(feature = "persistence"))]
    #[inline(always)]
    pub(crate) fn out_of_date(&self, _order: Ordering) -> bool {
        false
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn set_out_of_date(&self, value: bool, order: Ordering) {
        if value {
            self.flags.fetch_or(2, order);
        } else {
            self.flags.fetch_and(!2, order);
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn ownership<'a>(
        &'a self,
        reading: crate::reading::Reading<'a, Db>,
    ) -> Option<&'a crate::ownership::MemoOwnership> {
        self.extra(reading)?.ownership.as_deref()
    }

    /// Returns the semantic origin of this query.
    #[inline]
    pub(crate) fn origin<'a>(
        &'a self,
        reading: crate::reading::Reading<'a, Db>,
    ) -> QueryOriginRef<'a> {
        self.origin_and_extra.origin(reading)
    }

    #[inline]
    pub(crate) const fn is_derived_untracked(&self) -> bool {
        self.origin_and_extra.is_derived_untracked()
    }

    #[cfg(feature = "salsa_unstable")]
    pub(crate) fn allocation_size(&self, reading: crate::reading::Reading<'_, Db>) -> usize {
        let QueryRevisions {
            changed_at: _,
            durability: _,
            flags: _,
            origin_and_extra,
            #[cfg(feature = "accumulator")]
                accumulated_inputs: _,
        } = self;

        origin_and_extra.allocation_size(reading)
    }
}

/// Builder and serialization form for optional [`QueryRevisions`] data.
///
/// In particular, not all queries create tracked structs, participate
/// in cycles, or create accumulators. Stored revisions move this state
/// into the allocation owned by [`OriginAndExtra`].
#[cfg_attr(feature = "persistence", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "persistence", serde(transparent, bound = ""))]
pub(crate) struct QueryRevisionsExtra<Db: Database>(Option<QueryRevisionsExtraInner<Db>>);

impl<Db: Database> fmt::Debug for QueryRevisionsExtra<Db> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_tuple("QueryRevisionsExtra").field(&self.0).finish()
    }
}

impl<Db: Database> Default for QueryRevisionsExtra<Db> {
    fn default() -> Self {
        Self(None)
    }
}

impl<Db: Database> QueryRevisionsExtra<Db> {
    #[cfg(feature = "persistence")]
    pub(crate) fn set_ownership(
        &mut self,
        ownership: Option<Box<crate::ownership::MemoOwnership>>,
    ) {
        if ownership.is_some() {
            self.0
                .get_or_insert_with(QueryRevisionsExtraInner::empty)
                .ownership = ownership;
        }
    }

    /// Builds the extra data for a completing query.
    ///
    /// `accumulated` and `cycle_heads` are taken by reference because most queries neither
    /// accumulate nor participate in a cycle. Moving them out unconditionally would drop (and
    /// free) the empty containers owned by the reusable query stack frame on every query
    /// completion, even though the result is discarded right away.
    pub fn new(
        #[cfg(feature = "accumulator")] accumulated: &mut AccumulatedMap<Db>,
        mut tracked_struct_ids: ThinVec<(Identity, Id)>,
        cycle_heads: &mut CycleHeads,
        iteration: IterationStamp,
        force_extra: bool,
    ) -> Self {
        #[cfg(feature = "accumulator")]
        let accumulated_is_empty = accumulated.is_empty();
        #[cfg(not(feature = "accumulator"))]
        let accumulated_is_empty = true;
        // `cycle_heads` may be empty because cycle completion moved its entries out before
        // constructing the revisions. Preserve extra storage so those heads can be restored
        // without rebuilding the origin allocation.
        let inner = if !force_extra
            && accumulated_is_empty
            && tracked_struct_ids.is_empty()
            && cycle_heads.is_empty()
            && iteration.is_default()
        {
            None
        } else {
            tracked_struct_ids.shrink_to_fit();

            Some(QueryRevisionsExtraInner {
                _db: PhantomData,
                #[cfg(feature = "persistence")]
                ownership: None,
                #[cfg(feature = "accumulator")]
                accumulated: memo_accumulated(std::mem::take(accumulated)),
                #[cfg(all(feature = "persistence", feature = "accumulator"))]
                contributors: None,
                #[cfg(all(feature = "persistence", feature = "accumulator"))]
                contribution_snapshot: None,
                cycle_heads: std::mem::take(cycle_heads),
                tracked_struct_ids,
                iteration: iteration.into(),
                cycle_converged: false,
            })
        };

        Self(inner)
    }
}

// Ordinary accumulators keep their inline map. Persistence shares payloads
// with immutable historical graphs without requiring user values to be Clone.
#[cfg(all(feature = "accumulator", feature = "persistence"))]
type MemoAccumulatedMap<Db> = std::sync::Arc<AccumulatedMap<Db>>;
#[cfg(all(feature = "accumulator", not(feature = "persistence")))]
type MemoAccumulatedMap<Db> = AccumulatedMap<Db>;

/// A query's accumulated values, held as its memo holds them.
#[cfg(feature = "accumulator")]
fn memo_accumulated<Db: Database>(map: AccumulatedMap<Db>) -> MemoAccumulatedMap<Db> {
    #[cfg(feature = "persistence")]
    return std::sync::Arc::new(map);
    #[cfg(not(feature = "persistence"))]
    map
}

#[cfg_attr(feature = "persistence", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "persistence", serde(bound = ""))]
pub(crate) struct QueryRevisionsExtraInner<Db: crate::storage_layout::HasJars> {
    /// What this belongs to: a memo's extra revisions are the database's, and in a build with accumulators hold its cells.
    #[cfg_attr(feature = "persistence", serde(skip))]
    _db: PhantomData<fn() -> Db>,
    #[cfg(feature = "persistence")]
    ownership: Option<Box<crate::ownership::MemoOwnership>>,
    /// The ids of tracked structs created by this query.
    ///
    /// This table plays an important role when queries are
    /// re-executed:
    /// * A clone of this field is used as the initial set of
    ///   `TrackedStructId`s for the query on the next execution.
    /// * The query will thus re-use the same ids if it creates
    ///   tracked structs with the same `KeyStruct` as before.
    ///   It may also create new tracked structs.
    /// * One tricky case involves deleted structs. If
    ///   the old revision created a struct S but the new
    ///   revision did not, there will still be a map entry
    ///   for S. This is because queries only ever grow the map
    ///   and they start with the same entries as from the
    ///   previous revision. To handle this, `diff_outputs` compares
    ///   the structs from the old/new revision and retains
    ///   only entries that appeared in the new revision.
    //
    // TODO: We only need to serialize the IDs of tracked structs that
    // are actually going to be serialized. Those that are not will
    // be created with new IDs anyways.
    tracked_struct_ids: ThinVec<(Identity, Id)>,

    /// This result was computed based on provisional values from
    /// these cycle heads. The "cycle head" is the query responsible
    /// for managing a fixpoint iteration. In a cycle like
    /// `--> A --> B --> C --> A`, the cycle head is query `A`: it is
    /// the query whose value is requested while it is executing,
    /// which must provide the initial provisional value and decide,
    /// after each iteration, whether the cycle has converged or must
    /// iterate again.
    cycle_heads: CycleHeads,

    #[cfg_attr(feature = "persistence", serde(skip))]
    iteration: AtomicIterationStamp,

    /// Stores for nested cycle heads whether they've converged in the last iteration.
    /// This value is always `false` for other queries.
    #[cfg_attr(feature = "persistence", serde(skip))]
    cycle_converged: bool,

    // Append optional persistence fields so older sequence encodings still deserialize.
    #[cfg(feature = "accumulator")]
    #[cfg_attr(
        feature = "persistence",
        serde(default, skip_serializing_if = "AccumulatedMap::<Db>::is_empty")
    )]
    accumulated: MemoAccumulatedMap<Db>,
    // Serialized at the end of QueryRevisions, leaving the legacy extra format intact.
    #[cfg(all(feature = "persistence", feature = "accumulator"))]
    #[serde(skip)]
    contributors: Option<std::sync::Arc<[QueryEdge]>>,
    #[cfg(all(feature = "persistence", feature = "accumulator"))]
    #[serde(skip)]
    contribution_snapshot:
        Option<std::sync::Arc<crate::function::contribution_snapshot::ContributionSnapshot<Db>>>,
}

impl<Db: Database> QueryRevisionsExtraInner<Db> {
    fn empty() -> Self {
        #[cfg(all(not(shuttle), target_pointer_width = "64"))]
        let () = Self::SIZE_IS_FIXED;
        QueryRevisionsExtraInner {
            _db: PhantomData,
            #[cfg(feature = "persistence")]
            ownership: None,
            #[cfg(feature = "accumulator")]
            accumulated: MemoAccumulatedMap::<Db>::default(),
            #[cfg(all(feature = "persistence", feature = "accumulator"))]
            contributors: None,
            #[cfg(all(feature = "persistence", feature = "accumulator"))]
            contribution_snapshot: None,
            tracked_struct_ids: ThinVec::default(),
            cycle_heads: empty_cycle_heads().clone(),
            iteration: IterationStamp::default().into(),
            cycle_converged: false,
        }
    }

    /// Another extra with what this one holds, for revisions that are read through a shared reference and are to be made again: what is
    /// shared (an `Arc`) is shared, and the ownership declaration is copied without the link that attached it to the index of owners,
    /// which the publication of the new revisions makes again.
    #[cfg(feature = "persistence")]
    fn duplicate(&self) -> Self {
        Self {
            _db: PhantomData,
            ownership: self
                .ownership
                .as_ref()
                .map(|ownership| ownership.copy_declaration()),
            #[cfg(feature = "accumulator")]
            accumulated: self.accumulated.clone(),
            tracked_struct_ids: self.tracked_struct_ids.clone(),
            cycle_heads: self.cycle_heads.clone(),
            iteration: self.iteration.load().into(),
            cycle_converged: self.cycle_converged,
            #[cfg(all(feature = "persistence", feature = "accumulator"))]
            contributors: self.contributors.clone(),
            #[cfg(all(feature = "persistence", feature = "accumulator"))]
            contribution_snapshot: self.contribution_snapshot.clone(),
        }
    }

    #[cfg(feature = "salsa_unstable")]
    fn allocation_size(&self) -> usize {
        let QueryRevisionsExtraInner {
            _db: _,
            #[cfg(feature = "persistence")]
            ownership,
            #[cfg(feature = "accumulator")]
            accumulated,
            tracked_struct_ids,
            cycle_heads,
            iteration: _,
            cycle_converged: _,
            #[cfg(all(feature = "persistence", feature = "accumulator"))]
            contributors,
            #[cfg(all(feature = "persistence", feature = "accumulator"))]
            contribution_snapshot,
        } = self;

        #[cfg(feature = "accumulator")]
        let b = accumulated.allocation_size();
        #[cfg(not(feature = "accumulator"))]
        let b = 0;
        #[cfg(all(feature = "persistence", feature = "accumulator"))]
        let b = b
            + contributors.as_deref().map_or(0, std::mem::size_of_val)
            + contribution_snapshot
                .as_ref()
                .map_or(0, |snapshot| snapshot.allocation_size());
        #[cfg(feature = "persistence")]
        let b = b + ownership
            .as_ref()
            .map_or(0, |ownership| ownership.allocation_size());
        b + cycle_heads.allocation_size() + std::mem::size_of_val(tracked_struct_ids.as_slice())
    }
}

impl<Db: Database> fmt::Debug for QueryRevisionsExtraInner<Db> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        struct FmtTrackedStructIds<'a>(&'a ThinVec<(Identity, Id)>);

        impl fmt::Debug for FmtTrackedStructIds<'_> {
            fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
                let mut f = f.debug_list();

                if self.0.len() > 5 {
                    f.entries(&self.0[..5]);
                    f.finish_non_exhaustive()
                } else {
                    f.entries(self.0);
                    f.finish()
                }
            }
        }

        let mut f = f.debug_struct("QueryRevisionsExtraInner<Db>");

        f.field("cycle_heads", &self.cycle_heads)
            .field("iteration", &self.iteration)
            .field("cycle_converged", &self.cycle_converged);

        #[cfg(feature = "accumulator")]
        {
            f.field("accumulated", &self.accumulated);
        }

        f.field(
            "tracked_struct_ids",
            &FmtTrackedStructIds(&self.tracked_struct_ids),
        );

        f.finish()
    }
}

/// What is read of extra data wherever it was found: in the pool by a memo that is published, in the hand of the query that is making it.
impl<Db: Database> QueryRevisionsExtraInner<Db> {
    #[cfg(feature = "accumulator")]
    fn accumulated_of(extra: Option<&Self>) -> Option<&AccumulatedMap<Db>> {
        extra
            .map(|extra| -> &AccumulatedMap<Db> { &extra.accumulated })
            .filter(|map| !map.is_empty())
    }

    fn cycle_heads_of(extra: Option<&Self>) -> &CycleHeads {
        match extra {
            Some(extra) => &extra.cycle_heads,
            None => empty_cycle_heads(),
        }
    }

    const fn cycle_converged_of(extra: Option<&Self>) -> bool {
        match extra {
            Some(extra) => extra.cycle_converged,
            None => false,
        }
    }

    fn iteration_of(extra: Option<&Self>) -> IterationStamp {
        match extra {
            Some(extra) => extra.iteration.load(),
            None => IterationStamp::default(),
        }
    }

    fn tracked_struct_ids_of(extra: Option<&Self>) -> &[(Identity, Id)] {
        extra
            .map(|extra| &*extra.tracked_struct_ids)
            .unwrap_or_default()
    }

    #[cfg(all(feature = "persistence", feature = "accumulator"))]
    fn contributors_of(extra: Option<&Self>) -> Option<&[QueryEdge]> {
        extra?.contributors.as_deref()
    }

    #[cfg(all(feature = "persistence", feature = "accumulator"))]
    fn contribution_snapshot_of(
        extra: Option<&Self>,
    ) -> Option<&std::sync::Arc<crate::function::contribution_snapshot::ContributionSnapshot<Db>>>
    {
        extra?.contribution_snapshot.as_ref()
    }

    /// The size of a memo's extra revisions does not depend on the database, except by the cells that hold what a query accumulated when
    /// those are held inline (without persistence): a word for each accumulator the database has, where the map they replace was four.
    #[cfg(not(shuttle))]
    #[cfg(target_pointer_width = "64")]
    const SIZE_IS_FIXED: () = {
        let words = if cfg!(feature = "persistence") {
            if cfg!(feature = "accumulator") { 8 } else { 4 }
        } else {
            3
        };
        #[cfg(all(feature = "accumulator", not(feature = "persistence")))]
        let inline_cells = std::mem::size_of::<AccumulatedMap<Db>>();
        #[cfg(not(all(feature = "accumulator", not(feature = "persistence"))))]
        let inline_cells = 0;
        assert!(std::mem::size_of::<Self>() == words * 8 + inline_cells);
    };
}

impl<Db: Database> fmt::Debug for QueryRevisions<Db> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let mut f = f.debug_struct("QueryRevisions");
        f.field("changed_at", &self.changed_at)
            .field("durability", &self.durability)
            .field("origin_and_extra", &self.origin_and_extra);
        #[cfg(feature = "accumulator")]
        f.field("accumulated_inputs", &self.accumulated_inputs);
        f.field("flags", &self.flags).finish()
    }
}

impl<Db: Database> QueryRevisions<Db> {
    /// A memo's revisions are three words, whatever the database.
    #[cfg(all(not(shuttle), target_pointer_width = "64"))]
    const SIZE_IS_FIXED: () = assert!(
        std::mem::size_of::<Self>() == std::mem::size_of::<[usize; 3]>()
            && std::mem::size_of::<OriginAndExtra<Db>>() == 13
    );

    /// Returns a reference to the `AccumulatedMap` for this query, or `None` if the map is empty.
    #[cfg(feature = "accumulator")]
    pub(crate) fn accumulated<'a>(
        &'a self,
        reading: crate::reading::Reading<'a, Db>,
    ) -> Option<&'a AccumulatedMap<Db>> {
        QueryRevisionsExtraInner::accumulated_of(self.extra(reading))
    }

    /// Whether this query or any of its inputs has accumulated values.
    #[cfg(feature = "accumulator")]
    #[inline]
    pub(crate) fn accumulated_including_inputs(
        &self,
        reading: crate::reading::Reading<'_, Db>,
    ) -> InputAccumulatedValues {
        match self.accumulated(reading) {
            Some(_) => InputAccumulatedValues::Any,
            None => self.accumulated_inputs.load(),
        }
    }

    /// True if this may be a provisional cycle-iteration result.
    #[inline]
    pub(crate) fn may_be_provisional(&self) -> bool {
        // Relaxed is OK here, because `verified_final` is only ever mutated in one direction (from
        // `false` to `true`), and changing it to `true` on memos with cycle heads where it was
        // ever `false` is purely an optimization; if we read an out-of-date `false`, it just means
        // we might go validate it again unnecessarily.
        !self.verified_final(Ordering::Relaxed)
    }

    /// Returns a reference to the `CycleHeads` for this query.
    pub(crate) fn cycle_heads<'a>(
        &'a self,
        reading: crate::reading::Reading<'a, Db>,
    ) -> &'a CycleHeads {
        QueryRevisionsExtraInner::cycle_heads_of(self.extra(reading))
    }

    pub(crate) fn cycle_converged(&self, reading: crate::reading::Reading<'_, Db>) -> bool {
        QueryRevisionsExtraInner::cycle_converged_of(self.extra(reading))
    }

    pub(crate) fn iteration(&self, reading: crate::reading::Reading<'_, Db>) -> IterationStamp {
        QueryRevisionsExtraInner::iteration_of(self.extra(reading))
    }

    /// The extra data of the revisions, which is in the pool that `reading` reads if it is not in an allocation of the origin.
    fn extra<'a>(
        &'a self,
        reading: crate::reading::Reading<'a, Db>,
    ) -> Option<&'a QueryRevisionsExtraInner<Db>> {
        self.origin_and_extra.extra(reading)
    }

    /// Returns the ids of the tracked structs created when running this query.
    pub fn tracked_struct_ids<'a>(
        &'a self,
        reading: crate::reading::Reading<'a, Db>,
    ) -> &'a [(Identity, Id)] {
        QueryRevisionsExtraInner::tracked_struct_ids_of(self.extra(reading))
    }
}

/// What makes revisions that are being made have no extra data in the origin: the extra data is [`Building`]'s, a value that it holds,
/// until it is published into the pool of extras.
impl<Db: Database> QueryRevisions<Db> {
    /// Revisions for a computation that has read no inputs or created any outputs.
    pub(crate) fn empty() -> Self {
        #[cfg(all(not(shuttle), target_pointer_width = "64"))]
        let () = Self::SIZE_IS_FIXED;
        Self {
            changed_at: Revision::start(),
            durability: Durability::MAX,
            origin_and_extra: OriginAndExtra::derived(
                std::iter::empty(),
                QueryRevisionsExtra::default(),
            ),
            #[cfg(feature = "accumulator")]
            accumulated_inputs: Default::default(),
            flags: crate::sync::atomic::AtomicU8::new(u8::from(true)),
        }
    }
}

/// Revisions that are being made: the query that made them is still building them, so they can be changed, through this and nothing
/// else. The extra data that they will have (the ids of the tracked structs, the cycle heads, what was accumulated, ...) is held here as a
/// value, with no allocation of the memo and no slot of the pool: it is the one thing that the revisions that are published have in the
/// pool of extras, and [`publish`](Self::publish) is the one exchange that puts it there. What is read is read through this and not
/// through the revisions: they are not a [`Deref`](std::ops::Deref) of it, because the origin of the revisions that it holds has no extra
/// data in it, and a read through them would find none.
///
/// A memo holds the [`QueryRevisions`] that [`publish`](Self::publish) gives, and the only way back is [`reopen`](Self::reopen),
/// which takes them by value: nobody that reads them through a reference can exist while it does.
pub struct Building<Db: Database> {
    revisions: QueryRevisions<Db>,
    extra: QueryRevisionsExtra<Db>,
}

impl<Db: Database> fmt::Debug for Building<Db> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("Building")
            .field("revisions", &self.revisions)
            .field("extra", &self.extra)
            .finish()
    }
}

impl<Db: Database> Building<Db> {
    /// Revisions that are to be made, with the extra data that they will have. Making them is the only thing that is done to revisions
    /// that nothing reads.
    #[inline(always)]
    pub(crate) const fn begin(
        revisions: QueryRevisions<Db>,
        extra: QueryRevisionsExtra<Db>,
    ) -> Self {
        Self { revisions, extra }
    }

    /// Revisions for a computation that has read no inputs or created any outputs.
    #[inline(always)]
    pub(crate) fn empty() -> Self {
        Self {
            revisions: QueryRevisions::empty(),
            extra: QueryRevisionsExtra::default(),
        }
    }

    /// Done being made: from now on they are read, and what is read through a shared reference does not change but by its atomics. The
    /// extra data, if there is any, is put in a slot of the pool of extras that is dealt to this thread; if there is none to deal, or the
    /// origin does not have room for the word of one, it is where it always was, in an allocation of the origin.
    #[inline(always)]
    pub(crate) fn publish(
        self,
        publishing: crate::reading::Publishing<'_, Db>,
    ) -> QueryRevisions<Db> {
        let Self {
            mut revisions,
            extra,
        } = self;
        if let Some(extra) = extra.0 {
            revisions.origin_and_extra.put_extra(extra, publishing);
        }
        revisions
    }

    #[inline(always)]
    fn extra_ref(&self) -> Option<&QueryRevisionsExtraInner<Db>> {
        self.extra.0.as_ref()
    }

    /// The extra data, which is made first if there is none.
    fn extra_mut(&mut self) -> &mut QueryRevisionsExtraInner<Db> {
        self.extra
            .0
            .get_or_insert_with(QueryRevisionsExtraInner::empty)
    }

    /// The cycle heads of revisions that are being made.
    #[inline(always)]
    pub(crate) fn cycle_heads(&self) -> &CycleHeads {
        QueryRevisionsExtraInner::cycle_heads_of(self.extra_ref())
    }

    /// The revision in which an input last changed, as it is to be recorded (as a backdated result's is).
    #[inline(always)]
    pub(crate) const fn set_changed_at(&mut self, changed_at: Revision) {
        self.revisions.changed_at = changed_at;
    }

    /// The ids of the tracked structs that the query made, to be changed.
    #[inline(always)]
    pub(crate) fn tracked_struct_ids_mut(&mut self) -> Option<&mut ThinVec<(Identity, Id)>> {
        self.extra
            .0
            .as_mut()
            .map(|extra| &mut extra.tracked_struct_ids)
            .filter(|tracked_struct_ids| !tracked_struct_ids.is_empty())
    }

    /// Gives back what the tracked struct ids hold unused, once the query is done: out of line, for every query.
    #[cfg(feature = "persistence")]
    #[inline(never)]
    pub(crate) fn shrink_tracked_struct_ids(&mut self) {
        if let Some(tracked_struct_ids) = self.tracked_struct_ids_mut() {
            tracked_struct_ids.shrink_to_fit();
        }
    }

    #[inline(always)]
    pub(crate) const fn set_cycle_converged(&mut self, cycle_converged: bool) {
        if let Some(extra) = self.extra.0.as_mut() {
            extra.cycle_converged = cycle_converged;
        }
    }

    /// Sets the `CycleHeads` for this query.
    #[inline(always)]
    pub(crate) fn set_cycle_heads(&mut self, cycle_heads: CycleHeads, iteration: IterationStamp) {
        let extra = self.extra_mut();
        extra.cycle_heads = cycle_heads;
        extra.iteration = iteration.into();
    }

    /// Make these revisions provisional while preserving the initializer's dependencies.
    #[inline(always)]
    pub(crate) fn into_fixpoint_initial(
        mut self,
        query: crate::cycle::FunctionKey,
        iteration: IterationStamp,
    ) -> Self {
        let extra = self.extra_mut();
        extra.cycle_heads.insert(query, iteration);
        extra.iteration = iteration.into();
        extra.cycle_converged = false;
        self.revisions
            .set_verified_final(false, std::sync::atomic::Ordering::Relaxed);
        self
    }

    /// Discard dependency and output edges that a never-changing query will never need again.
    ///
    /// This is called after output reconciliation so that a query that becomes never-changing during re-execution can still preserve
    /// outputs recreated by that execution.
    #[cfg(not(feature = "persistence"))]
    #[inline(always)]
    pub(crate) fn discard_edges_if_never_change(
        &mut self,
        reading: crate::reading::Reading<'_, Db>,
    ) {
        if self.revisions.durability != Durability::NEVER_CHANGE
            || !matches!(self.revisions.origin(reading), QueryOriginRef::Derived(_))
            || !self.cycle_heads().is_empty()
        {
            return;
        }

        #[cfg(feature = "accumulator")]
        if self.revisions.accumulated_inputs.load().is_any() {
            return;
        }

        self.revisions.origin_and_extra.clear_edges(reading.pools());
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn set_ownership(
        &mut self,
        ownership: Option<Box<crate::ownership::MemoOwnership>>,
    ) {
        if ownership.is_some() {
            self.extra_mut().ownership = ownership;
        }
    }

    /// Replace a kept variant's read graph without losing its own accumulated values or the ownership declaration refreshed by its
    /// publication.
    #[cfg(all(feature = "persistence", feature = "accumulator"))]
    pub(crate) fn set_reads_preserving_extra(
        &mut self,
        keys: impl ExactSizeIterator<Item = DatabaseKeyIndex>,
        reading: crate::reading::Reading<'_, Db>,
    ) {
        self.revisions.origin_and_extra.replace(
            OriginAndExtra::derived(keys.map(QueryEdge::input), QueryRevisionsExtra(None)),
            reading.pools(),
        );
    }

    /// Say the memo read `keys` and nothing else: what a kept result is installed reading (see `crate::variants`).
    #[cfg(feature = "persistence")]
    pub(crate) fn set_reads(
        &mut self,
        keys: impl ExactSizeIterator<Item = DatabaseKeyIndex>,
        reading: crate::reading::Reading<'_, Db>,
    ) {
        self.extra = QueryRevisionsExtra(None);
        self.revisions.origin_and_extra.replace(
            OriginAndExtra::derived(keys.map(QueryEdge::input), QueryRevisionsExtra(None)),
            reading.pools(),
        );
    }

    /// Say whether the memo has contributors or a snapshot: after either is set.
    #[cfg(all(feature = "accumulator", feature = "persistence"))]
    fn note_accumulator_state(&mut self) {
        let has = self.extra_ref().is_some_and(|extra| {
            extra.contributors.is_some() || extra.contribution_snapshot.is_some()
        });
        if has {
            self.revisions.flags.fetch_or(16, Ordering::Release);
        } else {
            self.revisions.flags.fetch_and(!16, Ordering::Release);
        }
    }

    #[cfg(all(feature = "persistence", feature = "accumulator"))]
    pub(crate) fn set_contribution_snapshot(
        &mut self,
        snapshot: Option<
            std::sync::Arc<crate::function::contribution_snapshot::ContributionSnapshot<Db>>,
        >,
    ) {
        self.revisions.flags.fetch_and(!8, Ordering::Release);
        if snapshot.is_some() || self.extra.0.is_some() {
            self.extra_mut().contribution_snapshot = snapshot;
        }
        self.note_accumulator_state();
    }

    #[cfg(all(feature = "persistence", feature = "accumulator"))]
    pub(crate) fn set_contributors(&mut self, contributors: Option<Arc<[QueryEdge]>>) {
        if contributors.is_some() || self.extra.0.is_some() {
            self.extra_mut().contributors = contributors;
        }
        self.note_accumulator_state();
    }
}

/// Reads of revisions that are being made, which hold their own extra data: there is nothing to prove.
impl<Db: Database> Building<Db> {
    #[cfg(all(feature = "persistence", feature = "accumulator"))]
    #[inline(always)]
    pub(crate) fn contributors(&self) -> Option<&[QueryEdge]> {
        QueryRevisionsExtraInner::contributors_of(self.extra_ref())
    }

    #[cfg(all(feature = "persistence", feature = "accumulator"))]
    #[inline(always)]
    pub(crate) fn contribution_snapshot(
        &self,
    ) -> Option<&std::sync::Arc<crate::function::contribution_snapshot::ContributionSnapshot<Db>>>
    {
        (self.revisions.flags.load(Ordering::Acquire) & 8 == 0)
            .then(|| QueryRevisionsExtraInner::contribution_snapshot_of(self.extra_ref()))
            .flatten()
    }

    #[cfg(feature = "persistence")]
    #[inline(always)]
    pub(crate) fn ownership(&self) -> Option<&crate::ownership::MemoOwnership> {
        self.extra_ref()?.ownership.as_deref()
    }

    #[inline(always)]
    pub(crate) fn origin<'a>(
        &'a self,
        reading: crate::reading::Reading<'a, Db>,
    ) -> QueryOriginRef<'a> {
        self.revisions.origin(reading)
    }

    #[inline(always)]
    pub(crate) fn tracked_struct_ids(&self) -> &[(Identity, Id)] {
        QueryRevisionsExtraInner::tracked_struct_ids_of(self.extra_ref())
    }

    /// Whether the revisions are of a result that is final (see [`QueryRevisions::verified_final`]).
    #[inline(always)]
    pub(crate) fn verified_final(&self, order: Ordering) -> bool {
        self.revisions.verified_final(order)
    }

    #[inline(always)]
    pub(crate) fn changed_at(&self) -> Revision {
        self.revisions.changed_at
    }

    #[inline(always)]
    pub(crate) fn set_verified_final(&self, value: bool, order: Ordering) {
        self.revisions.set_verified_final(value, order);
    }

    #[cfg(feature = "accumulator")]
    #[inline(always)]
    pub(crate) const fn accumulated_inputs(&self) -> &AtomicInputAccumulatedValues {
        &self.revisions.accumulated_inputs
    }

    #[inline(always)]
    pub(crate) fn is_derived_untracked(&self) -> bool {
        self.revisions.is_derived_untracked()
    }

    #[inline(always)]
    pub(crate) fn durability(&self) -> Durability {
        self.revisions.durability
    }
}

impl<Db: Database> QueryRevisions<Db> {
    /// Takes revisions that were published back to be changed. It is given the revisions themselves, by value (see [`Building`]), and
    /// the extra data of them comes out of wherever it is into the [`Building`] that holds it.
    #[cfg(feature = "persistence")]
    pub(crate) fn reopen(mut self, reading: crate::reading::Reading<'_, Db>) -> Building<Db> {
        let extra = self.origin_and_extra.take_extra(reading);
        Building {
            revisions: self,
            extra,
        }
    }
}

/// Revisions that own everything they hold: no slot of the pools, no allocation that a tag describes. This is what a memo is where the pools
/// are not (a layer outlives the storage that made it), and it is plain safe types: the edges are a slice, the extra data is a value.
/// [`QueryRevisions::into_detached`] and [`DetachedRevisions::attach`] are the two exchanges.
#[cfg(feature = "persistence")]
pub(crate) struct DetachedRevisions<Db: Database> {
    changed_at: Revision,
    durability: Durability,
    flags: u8,
    #[cfg(feature = "accumulator")]
    accumulated_inputs: InputAccumulatedValues,
    origin: DetachedOrigin,
    extra: QueryRevisionsExtra<Db>,
}

/// The origin of [`DetachedRevisions`].
#[cfg(feature = "persistence")]
enum DetachedOrigin {
    Assigned(DatabaseKeyIndex),
    Derived {
        untracked: bool,
        edges: Box<[QueryEdge]>,
    },
}

#[cfg(feature = "persistence")]
impl<Db: Database> QueryRevisions<Db> {
    /// Takes everything these revisions hold out of the pools: the edges are copied, the extra data is copied out of its slot and the slot
    /// is buried (a reader of it cannot be ruled out under a shared borrow, which is all a layer has), and the slots of the edges are given
    /// back.
    pub(crate) fn into_detached(
        mut self,
        pools: &crate::reading::Pools<Db>,
    ) -> DetachedRevisions<Db> {
        let origin = match self.origin_and_extra.origin(pools.reading()) {
            QueryOriginRef::Assigned(key) => DetachedOrigin::Assigned(key),
            QueryOriginRef::Derived(edges) => DetachedOrigin::Derived {
                untracked: false,
                edges: edges.iter().collect(),
            },
            QueryOriginRef::DerivedUntracked(edges) => DetachedOrigin::Derived {
                untracked: true,
                edges: edges.iter().collect(),
            },
        };
        let extra = self.origin_and_extra.take_extra(pools.reading());
        self.origin_and_extra.give_back(pools);
        DetachedRevisions {
            changed_at: self.changed_at,
            durability: self.durability,
            flags: self.flags.load(Ordering::Acquire),
            #[cfg(feature = "accumulator")]
            accumulated_inputs: self.accumulated_inputs.load(),
            origin,
            extra,
        }
    }
}

#[cfg(feature = "persistence")]
impl<Db: Database> DetachedRevisions<Db> {
    /// Says whether a layer swap made the memo out of date regardless of its inputs (see `QueryRevisions::flags`).
    pub(crate) const fn set_out_of_date(&mut self, value: bool) {
        if value {
            self.flags |= 2;
        } else {
            self.flags &= !2;
        }
    }

    /// Puts everything back in the pools: the edges are dealt slots and the extra data is published into a slot of its own. Only shared
    /// borrows are needed, which is what a storage that is running queries has.
    pub(crate) fn attach(self, pools: &crate::reading::Pools<Db>) -> QueryRevisions<Db> {
        let mut origin = match self.origin {
            DetachedOrigin::Assigned(key) => OriginAndExtra::assigned(key),
            DetachedOrigin::Derived { untracked, edges } => {
                let mut lanes = crate::reading::Lanes::default();
                let origin =
                    OriginAndExtra::derived_in(edges.iter().copied(), untracked, pools, &mut lanes);
                lanes.release(pools);
                origin
            }
        };
        if let Some(extra) = self.extra.0 {
            pools.publishing_once(|publishing| origin.put_extra(extra, publishing));
        }
        QueryRevisions {
            changed_at: self.changed_at,
            durability: self.durability,
            origin_and_extra: origin,
            #[cfg(feature = "accumulator")]
            accumulated_inputs: AtomicInputAccumulatedValues::new(self.accumulated_inputs),
            flags: crate::sync::atomic::AtomicU8::new(self.flags),
        }
    }
}

/// Tracks the way that a memoized value for a query was created.
///
/// This is a borrowed view of a query origin stored in [`OriginAndExtra`].
#[derive(Debug, Clone, Copy)]
pub enum QueryOriginRef<'a> {
    /// The value was assigned as the output of another query (e.g., using `specify`).
    /// The `DatabaseKeyIndex` is the identity of the assigning query.
    Assigned(DatabaseKeyIndex),

    /// The value was derived by executing a function
    /// and we were able to track ALL of that function's inputs.
    /// Those inputs are described in [`QueryEdges`].
    Derived(QueryEdges<'a>),

    /// The value was derived by executing a function
    /// but that function also reported that it read untracked inputs.
    /// The [`QueryEdges`] argument contains a listing of all the inputs we saw
    /// (but we know there were more).
    DerivedUntracked(QueryEdges<'a>),
}

impl<'a> QueryOriginRef<'a> {
    /// Indices for queries *read* by this query
    #[inline]
    pub(crate) fn inputs(self) -> impl DoubleEndedIterator<Item = DatabaseKeyIndex> + use<'a> {
        self.edges().iter().filter_map(|edge| match edge.kind() {
            // The watermark and a set stand for inputs, not for a query. Only restoring a saved
            // state writes them.
            QueryEdgeKind::Input if cfg!(feature = "persistence") && edge.is_summary() => None,
            QueryEdgeKind::Input => Some(edge.key()),
            QueryEdgeKind::Output => None,
        })
    }

    /// Indices for queries *written* by this query (if any)
    pub(crate) fn outputs(self) -> impl DoubleEndedIterator<Item = DatabaseKeyIndex> + use<'a> {
        let opt_edges = match self {
            QueryOriginRef::Derived(edges) | QueryOriginRef::DerivedUntracked(edges) => Some(edges),
            QueryOriginRef::Assigned(_) => None,
        };
        opt_edges.into_iter().flat_map(output_edges)
    }

    #[inline]
    pub(crate) const fn edges(self) -> QueryEdges<'a> {
        match self {
            QueryOriginRef::Derived(edges) | QueryOriginRef::DerivedUntracked(edges) => edges,
            QueryOriginRef::Assigned(_) => QueryEdges::plain(&[]),
        }
    }
}

// The discriminants reserve bit 1 for derived origins, allowing `Derived` and
// `DerivedUntracked` to be recognized together.
#[derive(Clone, Copy)]
#[repr(u8)]
enum QueryOriginKind {
    /// The value was assigned as the output of another query.
    ///
    /// This can, for example, can occur when `specify` is used.
    Assigned = 0b01,

    /// The value was derived by executing a function
    /// _and_ Salsa was able to track all of said function's inputs.
    Derived = 0b11,

    /// The value was derived by executing a function
    /// but that function also reported that it read untracked inputs.
    DerivedUntracked = 0b10,
}

#[derive(Clone, Copy)]
#[repr(u8)]
enum DerivedOriginKind {
    Derived = QueryOriginKind::Derived as u8,
    DerivedUntracked = QueryOriginKind::DerivedUntracked as u8,
}

pub(crate) mod edge_cells;

#[derive(Clone, Copy)]
#[repr(u8)]
enum QueryEdgeLayout {
    /// Every edge in the origin fits in [`PackedQueryEdge`].
    ///
    /// The origin stores one inline slice of `PackedQueryEdge`, reducing each retained edge from
    /// 12 bytes to 8 bytes.
    Packed = 0b000,

    /// At least one edge in the origin does not fit in [`PackedQueryEdge`].
    ///
    /// The origin stores one inline slice of `QueryEdge`. Spilling the entire origin avoids
    /// allocating a separate overflow object for each wide edge.
    Wide = 0b100,
}

/// The semantic origin kind and retained edge layout, as the one combination of them that an origin can have: there is no other
/// value, so there is nothing to decode that can be invalid. The discriminants are the bits that the kind (`0b011`) and the layout
/// (`0b100`) were once packed in, so that the byte is the same.
#[derive(Clone, Copy)]
#[repr(u8)]
enum QueryOriginTag {
    Assigned = QueryOriginKind::Assigned as u8,
    Derived = QueryOriginKind::Derived as u8,
    DerivedWide = QueryOriginKind::Derived as u8 | QueryEdgeLayout::Wide as u8,
    DerivedUntracked = QueryOriginKind::DerivedUntracked as u8,
    DerivedUntrackedWide = QueryOriginKind::DerivedUntracked as u8 | QueryEdgeLayout::Wide as u8,
}

impl QueryOriginTag {
    const fn assigned() -> Self {
        Self::Assigned
    }

    const fn derived(kind: DerivedOriginKind, layout: QueryEdgeLayout) -> Self {
        match (kind, layout) {
            (DerivedOriginKind::Derived, QueryEdgeLayout::Packed) => Self::Derived,
            (DerivedOriginKind::Derived, QueryEdgeLayout::Wide) => Self::DerivedWide,
            (DerivedOriginKind::DerivedUntracked, QueryEdgeLayout::Packed) => {
                Self::DerivedUntracked
            }
            (DerivedOriginKind::DerivedUntracked, QueryEdgeLayout::Wide) => {
                Self::DerivedUntrackedWide
            }
        }
    }

    const fn kind(self) -> QueryOriginKind {
        match self {
            Self::Assigned => QueryOriginKind::Assigned,
            Self::Derived | Self::DerivedWide => QueryOriginKind::Derived,
            Self::DerivedUntracked | Self::DerivedUntrackedWide => {
                QueryOriginKind::DerivedUntracked
            }
        }
    }

    const fn layout(self) -> QueryEdgeLayout {
        match self {
            Self::Assigned | Self::Derived | Self::DerivedUntracked => QueryEdgeLayout::Packed,
            Self::DerivedWide | Self::DerivedUntrackedWide => QueryEdgeLayout::Wide,
        }
    }
}

crate::layout::size_is!(QueryOriginTag, 1);
crate::layout::size_is!(OriginAndExtraTag, 1);

/// Stores a query origin and optional revision data in one packed value.
///
/// The tag determines how `payload` and `metadata` must be interpreted:
///
/// | Origin   | Extra | `payload`                                       | `metadata`          |
/// |----------|-------|-------------------------------------------------|---------------------|
/// | Assigned | No    | Assigning query's [`Id`]                        | [`IngredientIndex`] |
/// | Assigned | Yes   | `Box<AssignedOriginAndExtra>`                   | [`IngredientIndex`] |
/// | Derived  | No    | `SliceWithHeader<(), E>`                       | Edge count          |
/// | Derived  | Yes   | `SliceWithHeader<QueryRevisionsExtraInner, E>` | Edge count          |
///
/// `E` is [`PackedQueryEdge`] or [`QueryEdge`], as recorded by [`QueryOriginTag`]. Assigned origins
/// without extra data require no allocation. Assigned origins with extra data use a regular box.
/// Derived origins always allocate their edge slice, placing the extra data in the same allocation
/// as the edges when it exists.
///
/// These combinations are invariants of the type: all accesses to the payload, allocation header,
/// and edge slice rely on the tag accurately describing the initialized representation.
#[repr(Rust, packed)]
pub(crate) struct OriginAndExtra<Db: Database> {
    tag: OriginAndExtraTag,
    payload: OriginAndExtraPayload,
    metadata: u32,
    _db: PhantomData<fn() -> Db>,
}

/// SAFETY: [`OriginAndExtra`] uses its tag and metadata to maintain the active payload field and its
/// allocation layout. Assigned origins contain an `Id`, directly or after an extra header. Derived
/// origins own an allocation containing packed or wide edges, optionally after an extra header.
unsafe impl<Db: Database> Send for OriginAndExtra<Db>
where
    Id: Send,
    QueryRevisionsExtraInner<Db>: Send,
    edge_cells::PackedCell: Send,
    edge_cells::WideCell: Send,
{
}

/// SAFETY: Same as above, and shared access to every active value or allocation is `Sync`.
unsafe impl<Db: Database> Sync for OriginAndExtra<Db>
where
    Id: Sync,
    QueryRevisionsExtraInner<Db>: Sync,
    edge_cells::PackedCell: Sync,
    edge_cells::WideCell: Sync,
{
}

/// The origin keeps the word of its extra data, if that is a slot of the pool of extras: one place, which every reader of it is borrowed
/// from.
impl<Db: Database>
    crate::wishing_tree::Keeps<
        crate::wishing_tree::Once<QueryRevisionsExtraInner<Db>>,
        crate::reading::Extras,
        { crate::reading::EXTRAS },
        1,
    > for OriginAndExtra<Db>
{
    fn kept(&self) -> Option<crate::reading::ExtraWord<Db>> {
        match self.decode() {
            Decoded::Pooled { extra, .. } => extra,
            Decoded::EmptyEx { extra, .. } => Some(extra),
            _ => None,
        }
    }

    fn forget(&mut self) {
        self.forget_extra();
    }
}

/// The origin keeps the word of a list of the packed pool if its list is packed, and of the wide pool if it is wide: one place, which
/// every reader of the list is borrowed from.
impl<Db: Database>
    crate::wishing_tree::Keeps<
        edge_cells::PackedCell,
        crate::reading::Edges,
        { crate::reading::LISTS },
        { crate::reading::LIST },
    > for OriginAndExtra<Db>
{
    fn kept(&self) -> Option<PackedWord> {
        match self.decode() {
            Decoded::Pooled {
                edges: PooledEdges::Packed(word),
                ..
            } => Some(word),
            _ => None,
        }
    }

    fn forget(&mut self) {
        self.forget_list();
    }
}

impl<Db: Database>
    crate::wishing_tree::Keeps<
        edge_cells::WideCell,
        crate::reading::Edges,
        { crate::reading::LISTS },
        { crate::reading::LIST },
    > for OriginAndExtra<Db>
{
    fn kept(&self) -> Option<WideWord> {
        match self.decode() {
            Decoded::Pooled {
                edges: PooledEdges::Wide(word),
                ..
            } => Some(word),
            _ => None,
        }
    }

    fn forget(&mut self) {
        self.forget_list();
    }
}

impl<Db: Database>
    crate::wishing_tree::Keeps<
        crate::wishing_tree::Once<Box<[edge_cells::PackedCell]>>,
        crate::reading::Edges,
        { crate::reading::LONGS },
        1,
    > for OriginAndExtra<Db>
{
    fn kept(&self) -> Option<LongPackedWord> {
        match self.decode() {
            Decoded::Pooled {
                edges: PooledEdges::LongPacked(word),
                ..
            } => Some(word),
            _ => None,
        }
    }

    fn forget(&mut self) {
        self.forget_list();
    }
}

impl<Db: Database>
    crate::wishing_tree::Keeps<
        crate::wishing_tree::Once<Box<[edge_cells::WideCell]>>,
        crate::reading::Edges,
        { crate::reading::LONGS },
        1,
    > for OriginAndExtra<Db>
{
    fn kept(&self) -> Option<LongWideWord> {
        match self.decode() {
            Decoded::Pooled {
                edges: PooledEdges::LongWide(word),
                ..
            } => Some(word),
            _ => None,
        }
    }

    fn forget(&mut self) {
        self.forget_list();
    }
}

/// The word of a list in the pools, of the pool its layout names.
#[derive(Clone, Copy)]
enum PooledEdges {
    Packed(PackedWord),
    Wide(WideWord),
    LongPacked(LongPackedWord),
    LongWide(LongWideWord),
}

impl PooledEdges {
    /// The layout of the list, whether it is a long one, and the bits of its word.
    const fn parts(self) -> (QueryEdgeLayout, bool, u32) {
        match self {
            Self::Packed(word) => (QueryEdgeLayout::Packed, false, word.bits()),
            Self::Wide(word) => (QueryEdgeLayout::Wide, false, word.bits()),
            Self::LongPacked(word) => (QueryEdgeLayout::Packed, true, word.bits()),
            Self::LongWide(word) => (QueryEdgeLayout::Wide, true, word.bits()),
        }
    }

    /// The edges of a long list, which is rare: this is kept out of the way of the reads of the lists of a slot.
    #[cold]
    #[inline(never)]
    fn read_long(self, pools: &crate::reading::Lists) -> QueryEdges<'_> {
        match self {
            Self::LongPacked(word) => QueryEdges::packed(
                pools
                    .long_packed
                    .get_at(word)
                    .map_or(&[][..], |list| &list[..]),
            ),
            Self::LongWide(word) => QueryEdges::wide(
                pools
                    .long_wide
                    .get_at(word)
                    .map_or(&[][..], |list| &list[..]),
            ),
            Self::Packed(_) | Self::Wide(_) => QueryEdges::packed(&[]),
        }
    }

    /// The edges the word names, read from the pools: a slice of cells, as the edges of an origin that is not in a pool are. A word that
    /// names no list reads as none.
    #[inline(always)]
    fn read(self, pools: &crate::reading::Lists) -> QueryEdges<'_> {
        match self {
            Self::Packed(word) => QueryEdges::packed(pools.packed.list_at(word)),
            Self::Wide(word) => QueryEdges::wide(pools.wide.list_at(word)),
            Self::LongPacked(_) | Self::LongWide(_) => self.read_long(pools),
        }
    }
}

/// What the payload of an [`OriginAndExtra`] is, read as its tag says.
enum Decoded<'a, Db: Database> {
    /// An assigned origin with no extra data: the index is held in the payload.
    Direct(Id),
    /// An assigned origin with extra data.
    Assigned(&'a AssignedOriginAndExtra<Db>),
    /// A derived origin whose edges are in the pools: the word that names them, and the word of its extra data if that is in the pool of extras.
    Pooled {
        edges: PooledEdges,
        untracked: bool,
        extra: Option<crate::reading::ExtraWord<Db>>,
    },
    /// A derived origin of no edges whose extra data is in the pool of extras.
    EmptyEx {
        untracked: bool,
        extra: crate::reading::ExtraWord<Db>,
    },
    /// A derived origin: its edges, and the extra data in front of them if it has any.
    Edges {
        edges: QueryEdges<'a>,
        extra: Option<&'a QueryRevisionsExtraInner<Db>>,
        untracked: bool,
    },
}

impl<Db: Database> OriginAndExtra<Db> {
    #[inline]
    pub(crate) fn derived<I>(input_outputs: I, extra: QueryRevisionsExtra<Db>) -> Self
    where
        I: ExactSizeIterator<Item = QueryEdge>,
    {
        Self::new_derived_with_kind(input_outputs, DerivedOriginKind::Derived, extra)
    }

    #[inline]
    pub(crate) fn derived_untracked<I>(input_outputs: I, extra: QueryRevisionsExtra<Db>) -> Self
    where
        I: ExactSizeIterator<Item = QueryEdge>,
    {
        Self::new_derived_with_kind(input_outputs, DerivedOriginKind::DerivedUntracked, extra)
    }

    pub(crate) const fn assigned(key: DatabaseKeyIndex) -> Self {
        Self {
            tag: OriginAndExtraTag::without_extra(QueryOriginTag::assigned()),
            payload: OriginAndExtraPayload {
                index: key.key_index(),
            },
            metadata: key.ingredient_index().as_u32(),
            _db: PhantomData,
        }
    }

    fn assigned_with_extra(key: DatabaseKeyIndex, extra: QueryRevisionsExtraInner<Db>) -> Self {
        let allocation = NonNull::from(Box::leak(Box::new(AssignedOriginAndExtra::<Db> {
            extra,
            index: key.key_index(),
        })));
        Self {
            tag: OriginAndExtraTag::with_extra(QueryOriginTag::assigned()),
            payload: OriginAndExtraPayload {
                allocation: allocation.cast(),
            },
            metadata: key.ingredient_index().as_u32(),
            _db: PhantomData,
        }
    }

    /// A derived origin with its edges in the pools if they fit a list and the pool has a slot, and where they always were if not.
    ///
    /// Only a list with no extra data is kept so: the extra header is allocated with it. The edges are written to the slot of packed
    /// edges first, and if one of them is not packable the list is written again, from what was written and what is left, to the slot
    /// of wide ones (so the edges are walked once, and nothing is allocated on either path).
    #[inline]
    pub(crate) fn derived_in<I>(
        mut edges: I,
        untracked: bool,
        pools: &crate::reading::Lists,
        lanes: &mut crate::reading::Lanes,
    ) -> Self
    where
        I: ExactSizeIterator<Item = QueryEdge>,
    {
        let kind = if untracked {
            DerivedOriginKind::DerivedUntracked
        } else {
            DerivedOriginKind::Derived
        };
        let length = edges.len();
        if length == 0 {
            return Self::without_edges(kind);
        }
        if length > crate::reading::LIST {
            return Self::long_in(edges, kind, pools, lanes);
        }
        let Ok(grant) = lanes.packed.grant(&pools.packed) else {
            return Self::new_derived_without_extra(edges, kind);
        };
        let mut unpacked = None;
        let packed = grant.fill(edges.by_ref().map_while(|edge| {
            let packed = PackedQueryEdge::new(edge);
            if packed.is_none() {
                unpacked = Some(edge);
            }
            packed
        }));
        let Some(unpacked) = unpacked else {
            return Self::pooled(
                kind,
                QueryEdgeLayout::Packed,
                false,
                packed.into_word().bits(),
                None,
            );
        };
        let before = pools.packed.items(&packed).map(PackedQueryEdge::edge);
        let Ok(grant) = lanes.wide.grant(&pools.wide) else {
            let all: Vec<QueryEdge> = before.chain([unpacked]).chain(edges).collect();
            lanes.packed.retire(&pools.packed, packed);
            return Self::new_derived_without_extra(all.into_iter(), kind);
        };
        let wide = grant.fill(before.chain([unpacked]).chain(edges));
        lanes.packed.retire(&pools.packed, packed);
        Self::pooled(
            kind,
            QueryEdgeLayout::Wide,
            false,
            wide.into_word().bits(),
            None,
        )
    }

    /// A derived origin of no edges and no extra data, which is an allocation of no size: what a list of none is made as by
    /// [`Self::new_derived_without_extra`], without the iterator.
    fn without_edges(kind: DerivedOriginKind) -> Self {
        Self {
            tag: OriginAndExtraTag::without_extra(QueryOriginTag::derived(
                kind,
                QueryEdgeLayout::Packed,
            )),
            // The address that an allocation of no size has (`SliceWithHeader::allocate`): the header is `()`, whose alignment is less.
            payload: OriginAndExtraPayload {
                allocation: NonNull::<edge_cells::PackedCell>::dangling().cast(),
            },
            metadata: 0,
            _db: PhantomData,
        }
    }

    /// An origin of a list of more edges than a slot holds, which is made as one boxed slice of cells and is the value of a slot of the
    /// pools of long lists; or, if there is no slot to give, the allocation it always was.
    #[cold]
    #[inline(never)]
    fn long_in<I>(
        mut edges: I,
        kind: DerivedOriginKind,
        pools: &crate::reading::Lists,
        lanes: &mut crate::reading::Lanes,
    ) -> Self
    where
        I: ExactSizeIterator<Item = QueryEdge>,
    {
        let mut packed: Vec<edge_cells::PackedCell> = Vec::with_capacity(edges.len());
        let mut unpacked = None;
        for edge in edges.by_ref() {
            match PackedQueryEdge::new(edge) {
                Some(edge) => packed.push(edge_cells::PackedCell::new(edge)),
                None => {
                    unpacked = Some(edge);
                    break;
                }
            }
        }
        let Some(unpacked) = unpacked else {
            return match lanes.long_packed.grant(&pools.long_packed) {
                Ok(grant) => {
                    let word = grant.place(packed.into_boxed_slice()).into_word();
                    Self::pooled(kind, QueryEdgeLayout::Packed, true, word.bits(), None)
                }
                Err(_) => {
                    let all: Vec<QueryEdge> = packed
                        .iter()
                        .map(|cell| PackedQueryEdge::edge(cell.load()))
                        .collect();
                    Self::new_derived_without_extra(all.into_iter(), kind)
                }
            };
        };
        let wide: Vec<edge_cells::WideCell> = packed
            .iter()
            .map(|cell| edge_cells::WideCell::new(PackedQueryEdge::edge(cell.load())))
            .chain([edge_cells::WideCell::new(unpacked)])
            .chain(edges.map(edge_cells::WideCell::new))
            .collect();
        match lanes.long_wide.grant(&pools.long_wide) {
            Ok(grant) => {
                let word = grant.place(wide.into_boxed_slice()).into_word();
                Self::pooled(kind, QueryEdgeLayout::Wide, true, word.bits(), None)
            }
            Err(_) => {
                let all: Vec<QueryEdge> = wide.iter().map(Cell::load).collect();
                Self::new_derived_without_extra(all.into_iter(), kind)
            }
        }
    }

    /// An origin of a list in the pools, which `word` names.
    fn pooled(
        kind: DerivedOriginKind,
        layout: QueryEdgeLayout,
        long: bool,
        word: u32,
        extra: Option<crate::reading::ExtraWord<Db>>,
    ) -> Self {
        Self {
            tag: OriginAndExtraTag::pooled(kind, layout, long, extra.is_some()),
            // The payload of an origin in the pools is the word of its extra data if that is in the pool of extras, and the filler that is
            // a value of the field if it has none.
            payload: OriginAndExtraPayload {
                index: Id::clamped(extra.map_or(0, crate::reading::ExtraWord::bits)),
            },
            metadata: word,
            _db: PhantomData,
        }
    }

    /// A derived origin of no edges whose extra data is the slot that `extra` names.
    fn empty_with_extra(kind: DerivedOriginKind, extra: crate::reading::ExtraWord<Db>) -> Self {
        Self {
            tag: OriginAndExtraTag::empty_with_slot_extra(kind),
            payload: OriginAndExtraPayload {
                index: Id::clamped(extra.bits()),
            },
            metadata: 0,
            _db: PhantomData,
        }
    }

    #[inline]
    fn new_derived_with_kind<I>(
        input_outputs: I,
        kind: DerivedOriginKind,
        extra: QueryRevisionsExtra<Db>,
    ) -> Self
    where
        I: ExactSizeIterator<Item = QueryEdge>,
    {
        match extra.0 {
            Some(extra) => Self::new_derived_with_extra(input_outputs, kind, extra),
            None => Self::new_derived_without_extra(input_outputs, kind),
        }
    }

    #[inline]
    fn new_derived_without_extra(
        input_outputs: impl ExactSizeIterator<Item = QueryEdge>,
        kind: DerivedOriginKind,
    ) -> Self {
        // SAFETY: The returned allocation uses `()` as its header. The tag records that there is no
        // extra header and records the returned edge layout.
        let (edge_layout, allocation, metadata) =
            unsafe { Self::allocate_derived_with_header(input_outputs, ()) };
        Self {
            tag: OriginAndExtraTag::without_extra(QueryOriginTag::derived(kind, edge_layout)),
            payload: OriginAndExtraPayload { allocation },
            metadata,
            _db: PhantomData,
        }
    }

    #[inline]
    fn new_derived_with_extra(
        input_outputs: impl ExactSizeIterator<Item = QueryEdge>,
        kind: DerivedOriginKind,
        extra: QueryRevisionsExtraInner<Db>,
    ) -> Self {
        // SAFETY: The returned allocation uses `QueryRevisionsExtraInner` as its header. The tag
        // records that extra data is present and records the returned edge layout.
        let (edge_layout, allocation, metadata) =
            unsafe { Self::allocate_derived_with_header(input_outputs, extra) };
        Self {
            tag: OriginAndExtraTag::with_extra(QueryOriginTag::derived(kind, edge_layout)),
            payload: OriginAndExtraPayload { allocation },
            metadata,
            _db: PhantomData,
        }
    }

    /// Allocates and initializes a derived origin with a header and inline edge slice.
    ///
    /// # Safety
    ///
    /// The returned pointer owns a completed `SliceWithHeader<H, E>` allocation, where `E` is
    /// selected by the returned edge layout. The caller must immediately store it in an
    /// [`OriginAndExtra`] whose tag records both whether `H` is `()` or
    /// `QueryRevisionsExtraInner` and the returned edge layout, and whose metadata is the returned
    /// length.
    #[inline]
    unsafe fn allocate_derived_with_header<H, I>(
        mut input_outputs: I,
        header: H,
    ) -> (QueryEdgeLayout, NonNull<()>, u32)
    where
        I: ExactSizeIterator<Item = QueryEdge>,
    {
        let length = input_outputs.len();
        let metadata = u32::try_from(length)
            .expect("exceeded more than `u32::MAX` query edges; this should never happen");
        let mut packed = SliceWithHeader::allocate(length);
        for edge in input_outputs.by_ref() {
            let Some(edge) = PackedQueryEdge::new(edge) else {
                let mut wide = SliceWithHeader::allocate(length);
                wide.extend(
                    packed
                        .initialized_slice()
                        .iter()
                        .map(Cell::load)
                        .map(PackedQueryEdge::edge)
                        .map(edge_cells::WideCell::new),
                );
                drop(packed);
                wide.push(edge_cells::WideCell::new(edge));
                wide.extend(input_outputs.map(edge_cells::WideCell::new));
                let allocation = wide.finish(header).into_raw();
                return (QueryEdgeLayout::Wide, allocation, metadata);
            };

            packed.push(edge_cells::PackedCell::new(edge));
        }

        let allocation = packed.finish(header).into_raw();
        (QueryEdgeLayout::Packed, allocation, metadata)
    }

    /// Reads the payload as the tag says it is: the one place that borrows what the payload points to, so that [`Self::origin`] and
    /// [`Self::extra`] are matches on what is read and not each a copy of the tag's meaning.
    #[inline(always)]
    const fn decode(&self) -> Decoded<'_, Db> {
        let tag = self.tag.origin();
        let layout = self.tag.layout();
        let length = self.metadata as usize;
        // SAFETY: The tag says which field of the payload is initialized and what the allocation is, whichever way it was made: an
        // assigned origin without extra data has the index in the payload; with extra data it owns an `AssignedOriginAndExtra`; a derived
        // origin owns an allocation of the header the layout names (the extra data, first, or none) and `length` edges of the layout the
        // tag names. `self` owns the allocation and the result borrows from `self`. An origin whose extra data is a slot of the pool has the
        // word of the slot in the payload as an index, which the tag says (`slot_extra`) and `pooled` and `empty_with_slot_extra` write.
        unsafe {
            match tag.kind() {
                QueryOriginKind::Assigned => match layout {
                    OriginAndExtraLayout::WithoutExtra => Decoded::Direct(self.payload.index),
                    OriginAndExtraLayout::WithExtra => Decoded::Assigned(
                        self.payload
                            .allocation
                            .cast::<AssignedOriginAndExtra<Db>>()
                            .as_ref(),
                    ),
                },
                QueryOriginKind::Derived | QueryOriginKind::DerivedUntracked
                    if self.tag.in_pool() =>
                {
                    let untracked = matches!(tag.kind(), QueryOriginKind::DerivedUntracked);
                    let edges = match (tag.layout(), self.tag.long()) {
                        (QueryEdgeLayout::Packed, false) => {
                            PooledEdges::Packed(PackedWord::from_bits(self.metadata))
                        }
                        (QueryEdgeLayout::Wide, false) => {
                            PooledEdges::Wide(WideWord::from_bits(self.metadata))
                        }
                        (QueryEdgeLayout::Packed, true) => {
                            PooledEdges::LongPacked(LongPackedWord::from_bits(self.metadata))
                        }
                        (QueryEdgeLayout::Wide, true) => {
                            PooledEdges::LongWide(LongWideWord::from_bits(self.metadata))
                        }
                    };
                    let extra = if self.tag.slot_extra() {
                        Some(crate::reading::ExtraWord::<Db>::from_bits(
                            self.payload.index.index(),
                        ))
                    } else {
                        None
                    };
                    Decoded::Pooled {
                        edges,
                        untracked,
                        extra,
                    }
                }
                QueryOriginKind::Derived | QueryOriginKind::DerivedUntracked
                    if self.tag.slot_extra() =>
                {
                    Decoded::EmptyEx {
                        untracked: matches!(tag.kind(), QueryOriginKind::DerivedUntracked),
                        extra: crate::reading::ExtraWord::<Db>::from_bits(
                            self.payload.index.index(),
                        ),
                    }
                }
                QueryOriginKind::Derived | QueryOriginKind::DerivedUntracked => {
                    let allocation = self.payload.allocation;
                    let edges =
                        match (layout, tag.layout()) {
                            (OriginAndExtraLayout::WithoutExtra, QueryEdgeLayout::Packed) => {
                                QueryEdges::packed(
                                    SliceWithHeader::<(), edge_cells::PackedCell>::slice(
                                        allocation, length,
                                    )
                                    .as_ref(),
                                )
                            }
                            (OriginAndExtraLayout::WithoutExtra, QueryEdgeLayout::Wide) => {
                                QueryEdges::wide(
                                    SliceWithHeader::<(), edge_cells::WideCell>::slice(
                                        allocation, length,
                                    )
                                    .as_ref(),
                                )
                            }
                            (OriginAndExtraLayout::WithExtra, QueryEdgeLayout::Packed) => {
                                QueryEdges::packed(
                                    SliceWithHeader::<
                                        QueryRevisionsExtraInner<Db>,
                                        edge_cells::PackedCell,
                                    >::slice(allocation, length)
                                    .as_ref(),
                                )
                            }
                            (OriginAndExtraLayout::WithExtra, QueryEdgeLayout::Wide) => {
                                QueryEdges::wide(
                                    SliceWithHeader::<
                                        QueryRevisionsExtraInner<Db>,
                                        edge_cells::WideCell,
                                    >::slice(allocation, length)
                                    .as_ref(),
                                )
                            }
                        };
                    let extra = match layout {
                        OriginAndExtraLayout::WithExtra => {
                            Some(allocation.cast::<QueryRevisionsExtraInner<Db>>().as_ref())
                        }
                        OriginAndExtraLayout::WithoutExtra => None,
                    };
                    Decoded::Edges {
                        edges,
                        extra,
                        untracked: matches!(tag.kind(), QueryOriginKind::DerivedUntracked),
                    }
                }
            }
        }
    }

    /// The extra data of the origin, wherever it is: in the allocation it has, or a slot of the pool of extras that `reading` reads.
    #[inline(always)]
    fn extra<'a>(
        &'a self,
        reading: crate::reading::Reading<'a, Db>,
    ) -> Option<&'a QueryRevisionsExtraInner<Db>> {
        if self.tag.has_extra() {
            self.extra_decoded(reading)
        } else {
            None
        }
    }

    /// The extra data of an origin that has some, which is decoded from the tag.
    #[inline(never)]
    fn extra_decoded<'a>(
        &'a self,
        reading: crate::reading::Reading<'a, Db>,
    ) -> Option<&'a QueryRevisionsExtraInner<Db>> {
        match self.decode() {
            Decoded::Direct(_) => None,
            Decoded::Assigned(assigned) => Some(&assigned.extra),
            Decoded::Edges { extra, .. } => extra,
            Decoded::Pooled { extra, .. } => reading.pools().extras.get_at(extra?),
            Decoded::EmptyEx { extra, .. } => reading.pools().extras.get_at(extra),
        }
    }

    /// The extra data, if it is in an allocation of the origin: what can be read without the pools.
    fn heap_extra(&self) -> Option<&QueryRevisionsExtraInner<Db>> {
        match self.decode() {
            Decoded::Assigned(assigned) => Some(&assigned.extra),
            Decoded::Edges { extra, .. } => extra,
            _ => None,
        }
    }

    #[cfg(feature = "persistence")]
    const fn extra_mut(&mut self) -> Option<&mut QueryRevisionsExtraInner<Db>> {
        match self.tag.layout() {
            OriginAndExtraLayout::WithExtra => {
                // Every allocation with extra data puts that data first.
                // SAFETY: The allocation is uniquely borrowed through `self`.
                Some(unsafe {
                    self.payload
                        .allocation
                        .cast::<QueryRevisionsExtraInner<Db>>()
                        .as_mut()
                })
            }
            OriginAndExtraLayout::WithoutExtra => None,
        }
    }

    /// Puts `replacement` in the place of this origin, giving back the slot of the list this one held.
    fn replace(&mut self, replacement: Self, pools: &crate::reading::Pools<Db>) {
        self.give_back(pools);
        *self = replacement;
    }

    /// Puts the extra data of revisions that are published where the origin has room for it: a slot of the pool of extras that the word in
    /// the payload names, if the edges are in the pools (or there are none) and the thread is dealt a slot; and if not, in an allocation
    /// of the origin, where it always was (the payload of an origin whose edges are in an allocation is that allocation).
    fn put_extra(
        &mut self,
        extra: QueryRevisionsExtraInner<Db>,
        publishing: crate::reading::Publishing<'_, Db>,
    ) {
        let crate::reading::Publishing { pools, lane } = publishing;
        let listed = match self.decode() {
            Decoded::Pooled { extra: None, .. } => Some(true),
            Decoded::Edges { extra: None, .. } if self.metadata == 0 => Some(false),
            _ => None,
        };
        let granted = listed.and_then(|listed| {
            let grant = lane.borrow_mut().grant(&pools.extras).ok()?;
            Some((listed, grant))
        });
        let Some((listed, grant)) = granted else {
            self.with_heap_extra(extra, pools.reading());
            return;
        };
        let word = grant.place(extra).into_word();
        let held = if listed {
            self.with_slot_extra(word)
        } else {
            Self::empty_with_extra(Self::kind_of(self.is_derived_untracked()), word)
        };
        // What the origin held is held by the new one: the list is named by it, and an origin of no edges holds nothing.
        std::mem::forget(std::mem::replace(self, held));
    }

    /// This origin, which has its edges in the pools, with the slot of extra data that `word` names.
    fn with_slot_extra(&self, word: crate::reading::ExtraWord<Db>) -> Self {
        match self.decode() {
            Decoded::Pooled {
                edges, untracked, ..
            } => {
                let (layout, long, list) = edges.parts();
                Self::pooled(Self::kind_of(untracked), layout, long, list, Some(word))
            }
            _ => Self::empty_with_extra(Self::kind_of(self.is_derived_untracked()), word),
        }
    }

    /// Puts the extra data in an allocation of the origin, which is made again for it with the same edges.
    fn with_heap_extra(
        &mut self,
        extra: QueryRevisionsExtraInner<Db>,
        reading: crate::reading::Reading<'_, Db>,
    ) {
        let replacement = match self.origin(reading) {
            QueryOriginRef::Assigned(key) => Self::assigned_with_extra(key, extra),
            QueryOriginRef::Derived(edges) => {
                Self::derived(edges.iter(), QueryRevisionsExtra(Some(extra)))
            }
            QueryOriginRef::DerivedUntracked(edges) => {
                Self::derived_untracked(edges.iter(), QueryRevisionsExtra(Some(extra)))
            }
        };
        self.replace(replacement, reading.pools());
    }

    /// Takes the extra data out of an origin that is to be made again. If it is in the pool, it is copied (the memo is read through a
    /// shared reference to the pools, so the value cannot be moved out) and its slot is buried; if it is in an allocation of the origin,
    /// it is moved out, and what is left is an empty one.
    #[cfg(feature = "persistence")]
    fn take_extra(&mut self, reading: crate::reading::Reading<'_, Db>) -> QueryRevisionsExtra<Db> {
        let pooled = match self.decode() {
            Decoded::Pooled {
                extra: Some(word), ..
            }
            | Decoded::EmptyEx { extra: word, .. } => Some(word),
            _ => None,
        };
        if let Some(word) = pooled {
            let copy = reading
                .pools()
                .extras
                .get_at(word)
                .map(QueryRevisionsExtraInner::duplicate);
            reading.pools().extras.bury_from(self);
            return QueryRevisionsExtra(copy);
        }
        QueryRevisionsExtra(
            self.extra_mut()
                .map(|extra| std::mem::replace(extra, QueryRevisionsExtraInner::empty())),
        )
    }

    #[cfg(not(feature = "persistence"))]
    fn clear_edges(&mut self, pools: &crate::reading::Pools<Db>) {
        // Avoid rebuilding the allocation when there are no edges to remove.
        if self.metadata == 0 {
            return;
        }

        let kind = match self.tag.origin().kind() {
            // An assigned origin has no edges to clear.
            QueryOriginKind::Assigned => return,
            QueryOriginKind::Derived => DerivedOriginKind::Derived,
            QueryOriginKind::DerivedUntracked => DerivedOriginKind::DerivedUntracked,
        };

        // The revisions are being made, so there is no extra data in the origin to keep.
        self.replace(Self::without_edges(kind), pools);
    }

    const fn is_derived_untracked(&self) -> bool {
        matches!(self.tag.origin().kind(), QueryOriginKind::DerivedUntracked)
    }

    /// Gives the slots this origin holds in the pools back, if it holds any: the origin is shown to each pool exclusively
    /// ([`Pool::take_from`](crate::wishing_tree::Pool::take_from)), and the pool of the class of its list takes the slot and makes the
    /// origin forget it. The extra data, a value that is dropped, is buried, and dropped when the pools are swept.
    fn give_back(&mut self, pools: &crate::reading::Pools<Db>) {
        if self.tag.slot_extra() {
            pools.extras.bury_from(self);
        }
        if !self.tag.in_pool() {
            return;
        }
        match (self.tag.origin().layout(), self.tag.long()) {
            (QueryEdgeLayout::Packed, false) => pools.packed.take_from(self),
            (QueryEdgeLayout::Wide, false) => pools.wide.take_from(self),
            // A boxed slice is a value that is dropped, so the slot is buried and dropped when the pools are swept.
            (QueryEdgeLayout::Packed, true) => pools.long_packed.bury_from(self),
            (QueryEdgeLayout::Wide, true) => pools.long_wide.bury_from(self),
        }
    }

    /// An origin that holds a list in the pools holds no more: it is an origin of no edges, of the kind it was.
    fn forget_list(&mut self) {
        let Decoded::Pooled {
            untracked, extra, ..
        } = self.decode()
        else {
            return;
        };
        let kind = Self::kind_of(untracked);
        let held = match extra {
            Some(extra) => Self::empty_with_extra(kind, extra),
            None => Self::without_edges(kind),
        };
        // The word is the pools' to take, which the caller does: there is nothing for this origin's drop to count as lost.
        std::mem::forget(std::mem::replace(self, held));
    }

    /// An origin that holds extra data in the pool of extras holds it no more: it keeps its edges.
    fn forget_extra(&mut self) {
        let held = match self.decode() {
            Decoded::Pooled {
                edges,
                untracked,
                extra: Some(_),
            } => {
                let (layout, long, word) = edges.parts();
                Self::pooled(Self::kind_of(untracked), layout, long, word, None)
            }
            Decoded::EmptyEx { untracked, .. } => Self::without_edges(Self::kind_of(untracked)),
            _ => return,
        };
        // The word is the pool's to take, which the caller does.
        std::mem::forget(std::mem::replace(self, held));
    }

    const fn kind_of(untracked: bool) -> DerivedOriginKind {
        if untracked {
            DerivedOriginKind::DerivedUntracked
        } else {
            DerivedOriginKind::Derived
        }
    }

    /// The origin, or the list that holds its edges if it has them in the pools, which only a reader that has them can follow.
    fn origin_or_pooled(&self) -> Result<QueryOriginRef<'_>, (PooledEdges, bool)> {
        let ingredient = IngredientIndex::from_stored(self.metadata);
        match self.decode() {
            Decoded::Pooled {
                edges, untracked, ..
            } => Err((edges, untracked)),
            Decoded::EmptyEx {
                untracked: false, ..
            } => Ok(QueryOriginRef::Derived(QueryEdges::plain(&[]))),
            Decoded::EmptyEx {
                untracked: true, ..
            } => Ok(QueryOriginRef::DerivedUntracked(QueryEdges::plain(&[]))),
            Decoded::Direct(index) => Ok(QueryOriginRef::Assigned(DatabaseKeyIndex::new(
                ingredient, index,
            ))),
            Decoded::Assigned(assigned) => Ok(QueryOriginRef::Assigned(DatabaseKeyIndex::new(
                ingredient,
                assigned.index,
            ))),
            Decoded::Edges {
                edges,
                untracked: false,
                ..
            } => Ok(QueryOriginRef::Derived(edges)),
            Decoded::Edges {
                edges,
                untracked: true,
                ..
            } => Ok(QueryOriginRef::DerivedUntracked(edges)),
        }
    }

    #[inline(always)]
    fn origin<'a>(&'a self, reading: crate::reading::Reading<'a, Db>) -> QueryOriginRef<'a> {
        // The list of a slot is what is read most: it is chosen by the bits of the tag, with no value made of which pool it is in.
        if self.tag.pooled_short() {
            let pools = reading.pools();
            let edges = if self.tag.wide_bit() {
                QueryEdges::wide(pools.wide.list_at(WideWord::from_bits(self.metadata)))
            } else {
                QueryEdges::packed(pools.packed.list_at(PackedWord::from_bits(self.metadata)))
            };
            return if self.tag.untracked_bit() {
                QueryOriginRef::DerivedUntracked(edges)
            } else {
                QueryOriginRef::Derived(edges)
            };
        }
        let ingredient = IngredientIndex::from_stored(self.metadata);
        match self.decode() {
            Decoded::Pooled {
                edges, untracked, ..
            } => {
                let edges = edges.read(reading.pools());
                if untracked {
                    QueryOriginRef::DerivedUntracked(edges)
                } else {
                    QueryOriginRef::Derived(edges)
                }
            }
            Decoded::EmptyEx { untracked, .. } => {
                if untracked {
                    QueryOriginRef::DerivedUntracked(QueryEdges::plain(&[]))
                } else {
                    QueryOriginRef::Derived(QueryEdges::plain(&[]))
                }
            }
            Decoded::Direct(index) => {
                QueryOriginRef::Assigned(DatabaseKeyIndex::new(ingredient, index))
            }
            Decoded::Assigned(assigned) => {
                QueryOriginRef::Assigned(DatabaseKeyIndex::new(ingredient, assigned.index))
            }
            Decoded::Edges {
                edges,
                untracked: false,
                ..
            } => QueryOriginRef::Derived(edges),
            Decoded::Edges {
                edges,
                untracked: true,
                ..
            } => QueryOriginRef::DerivedUntracked(edges),
        }
    }

    #[cfg(any(test, feature = "salsa_unstable"))]
    fn allocation_size(&self, reading: crate::reading::Reading<'_, Db>) -> usize {
        let tag = self.tag.origin();
        let memory = if let Decoded::Pooled { edges, .. } = self.decode() {
            // The cells of the list are what the allocation of the list was: they are the memo's to count. The cells a slot has beyond them
            // and the tables of the pools are not any one memo's.
            match tag.layout() {
                QueryEdgeLayout::Packed => {
                    std::mem::size_of::<edge_cells::PackedCell>()
                        * edges.read(reading.pools()).len()
                }
                QueryEdgeLayout::Wide => {
                    std::mem::size_of::<edge_cells::WideCell>() * edges.read(reading.pools()).len()
                }
            }
        } else {
            match (self.tag.layout(), tag.kind(), tag.layout()) {
                (OriginAndExtraLayout::WithoutExtra, QueryOriginKind::Assigned, _) => 0,
                (OriginAndExtraLayout::WithExtra, QueryOriginKind::Assigned, _) => {
                    std::mem::size_of::<AssignedOriginAndExtra<Db>>()
                }
                (_, _, QueryEdgeLayout::Packed) => {
                    self.derived_allocation_size::<edge_cells::PackedCell>()
                }
                (_, _, QueryEdgeLayout::Wide) => {
                    self.derived_allocation_size::<edge_cells::WideCell>()
                }
            }
        };
        // The extra data of a slot is a value of its own, which the memo counts as it counted the header of the allocation it was in.
        let memory = if self.tag.slot_extra() {
            memory + std::mem::size_of::<QueryRevisionsExtraInner<Db>>()
        } else {
            memory
        };

        #[cfg(feature = "salsa_unstable")]
        if let Some(extra) = self.extra(reading) {
            return memory + extra.allocation_size();
        }

        memory
    }

    #[cfg(any(test, feature = "salsa_unstable"))]
    const fn derived_allocation_size<E>(&self) -> usize {
        let length = self.metadata as usize;
        match self.tag.layout() {
            OriginAndExtraLayout::WithoutExtra => SliceWithHeader::<(), E>::layout(length).0.size(),
            OriginAndExtraLayout::WithExtra => {
                SliceWithHeader::<QueryRevisionsExtraInner<Db>, E>::layout(length)
                    .0
                    .size()
            }
        }
    }
}

impl<Db: Database> Drop for OriginAndExtra<Db> {
    fn drop(&mut self) {
        // A list in the pools is the pools': its slot is given back where the origin is retired or replaced ([`Self::give_back`]), and an
        // origin that is dropped holding one has lost it: the slot is not dealt again for as long as the pools live.
        if self.tag.in_pool() || self.tag.slot_extra() {
            #[cfg(debug_assertions)]
            crate::reading::LOST_SLOTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return;
        }
        let tag = self.tag.origin();
        match (tag.kind(), self.tag.layout(), tag.layout()) {
            (QueryOriginKind::Assigned, OriginAndExtraLayout::WithoutExtra, _) => {}
            (QueryOriginKind::Assigned, OriginAndExtraLayout::WithExtra, _) => {
                // SAFETY: Indirect assigned origins use `Box<AssignedOriginAndExtra>`.
                let allocation = unsafe { self.payload.allocation };
                // SAFETY: The allocation was created by `Box::into_raw` for this type.
                drop(unsafe {
                    Box::from_raw(allocation.cast::<AssignedOriginAndExtra<Db>>().as_ptr())
                });
            }
            (QueryOriginKind::Derived | QueryOriginKind::DerivedUntracked, layout, edge_layout) => {
                let length = self.metadata as usize;
                // SAFETY: Derived origins initialize `payload.allocation`, and the tag records the
                // header and edge layout used to create that allocation.
                unsafe {
                    let allocation = self.payload.allocation;
                    match (layout, edge_layout) {
                        (OriginAndExtraLayout::WithoutExtra, QueryEdgeLayout::Packed) => drop(
                            SliceWithHeader::<(), edge_cells::PackedCell>::from_raw_parts(
                                allocation, length,
                            ),
                        ),
                        (OriginAndExtraLayout::WithoutExtra, QueryEdgeLayout::Wide) => {
                            drop(SliceWithHeader::<(), edge_cells::WideCell>::from_raw_parts(
                                allocation, length,
                            ))
                        }
                        (OriginAndExtraLayout::WithExtra, QueryEdgeLayout::Packed) => {
                            drop(SliceWithHeader::<
                                QueryRevisionsExtraInner<Db>,
                                edge_cells::PackedCell,
                            >::from_raw_parts(
                                allocation, length
                            ))
                        }
                        (OriginAndExtraLayout::WithExtra, QueryEdgeLayout::Wide) => {
                            drop(SliceWithHeader::<
                                QueryRevisionsExtraInner<Db>,
                                edge_cells::WideCell,
                            >::from_raw_parts(
                                allocation, length
                            ))
                        }
                    }
                }
            }
        }
    }
}

impl<Db: Database> std::fmt::Debug for OriginAndExtra<Db> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // What is printed has no pools to read a list in them from: for such a list it says how long it is.
        let origin = match self.origin_or_pooled() {
            Ok(origin) => origin,
            Err((edges, _)) => {
                let (long, len) = match edges {
                    PooledEdges::Packed(word) => (false, Some(word.len())),
                    PooledEdges::Wide(word) => (false, Some(word.len())),
                    PooledEdges::LongPacked(_) | PooledEdges::LongWide(_) => (true, None),
                };
                return f
                    .debug_struct(if long { "InPoolLong" } else { "InPool" })
                    .field("edges", &len)
                    .finish();
            }
        };
        if let Some(extra) = self.heap_extra() {
            f.debug_struct("OriginAndExtra<Db>")
                .field("origin", &origin)
                .field("extra", extra)
                .finish()
        } else {
            origin.fmt(f)
        }
    }
}

#[derive(Clone, Copy)]
#[repr(u8)]
enum OriginAndExtraLayout {
    /// The origin has no extra revision data.
    WithoutExtra = 0b0000,

    /// The origin's allocation begins with extra revision data.
    WithExtra = 0b1000,
}

/// The bit of the origin's byte that says its edges are a list in the pools of the storage, which its metadata names, and not an
/// allocation. A derived origin that is so has no extra data (it has it, or has its edges there).
const IN_POOL: u8 = 0b10000;

/// With [`IN_POOL`]: the list is of more edges than a slot of the lists holds, and is one value of a pool of boxed slices.
const LONG: u8 = 0b100000;

/// The bit of the origin's byte that says the extra data is a slot of the pool of extras, which the payload names (`Id::clamped` of the word),
/// where a derived origin's payload is otherwise an allocation or nothing. An origin that has it has no allocation of the other kind of extra.
const SLOT_EXTRA: u8 = 0b1000000;

/// The origin tag and whether the origin has extra revision data, as the one combination of them that an origin can have. The
/// discriminants are the origin's byte with the extra bit (`0b1000`) set when there is extra data.
#[derive(Clone, Copy)]
#[repr(u8)]
enum OriginAndExtraTag {
    Assigned = QueryOriginTag::Assigned as u8,
    AssignedExtra = QueryOriginTag::Assigned as u8 | OriginAndExtraLayout::WithExtra as u8,
    Derived = QueryOriginTag::Derived as u8,
    DerivedExtra = QueryOriginTag::Derived as u8 | OriginAndExtraLayout::WithExtra as u8,
    DerivedWide = QueryOriginTag::DerivedWide as u8,
    DerivedWideExtra = QueryOriginTag::DerivedWide as u8 | OriginAndExtraLayout::WithExtra as u8,
    DerivedUntracked = QueryOriginTag::DerivedUntracked as u8,
    DerivedUntrackedExtra =
        QueryOriginTag::DerivedUntracked as u8 | OriginAndExtraLayout::WithExtra as u8,
    DerivedUntrackedWide = QueryOriginTag::DerivedUntrackedWide as u8,
    DerivedUntrackedWideExtra =
        QueryOriginTag::DerivedUntrackedWide as u8 | OriginAndExtraLayout::WithExtra as u8,
    DerivedPooled = QueryOriginTag::Derived as u8 | IN_POOL,
    DerivedWidePooled = QueryOriginTag::DerivedWide as u8 | IN_POOL,
    DerivedUntrackedPooled = QueryOriginTag::DerivedUntracked as u8 | IN_POOL,
    DerivedUntrackedWidePooled = QueryOriginTag::DerivedUntrackedWide as u8 | IN_POOL,
    DerivedLong = QueryOriginTag::Derived as u8 | IN_POOL | LONG,
    DerivedWideLong = QueryOriginTag::DerivedWide as u8 | IN_POOL | LONG,
    DerivedUntrackedLong = QueryOriginTag::DerivedUntracked as u8 | IN_POOL | LONG,
    DerivedUntrackedWideLong = QueryOriginTag::DerivedUntrackedWide as u8 | IN_POOL | LONG,
    DerivedEmptyEx = QueryOriginTag::Derived as u8 | SLOT_EXTRA,
    DerivedUntrackedEmptyEx = QueryOriginTag::DerivedUntracked as u8 | SLOT_EXTRA,
    DerivedPooledEx = QueryOriginTag::Derived as u8 | IN_POOL | SLOT_EXTRA,
    DerivedWidePooledEx = QueryOriginTag::DerivedWide as u8 | IN_POOL | SLOT_EXTRA,
    DerivedUntrackedPooledEx = QueryOriginTag::DerivedUntracked as u8 | IN_POOL | SLOT_EXTRA,
    DerivedUntrackedWidePooledEx =
        QueryOriginTag::DerivedUntrackedWide as u8 | IN_POOL | SLOT_EXTRA,
    DerivedLongEx = QueryOriginTag::Derived as u8 | IN_POOL | LONG | SLOT_EXTRA,
    DerivedWideLongEx = QueryOriginTag::DerivedWide as u8 | IN_POOL | LONG | SLOT_EXTRA,
    DerivedUntrackedLongEx = QueryOriginTag::DerivedUntracked as u8 | IN_POOL | LONG | SLOT_EXTRA,
    DerivedUntrackedWideLongEx =
        QueryOriginTag::DerivedUntrackedWide as u8 | IN_POOL | LONG | SLOT_EXTRA,
}

impl OriginAndExtraTag {
    const WITH_EXTRA_MASK: u8 = OriginAndExtraLayout::WithExtra as u8;

    /// Whether the edges are in the pools.
    const fn in_pool(self) -> bool {
        self as u8 & IN_POOL != 0
    }

    /// Whether there is extra data, in an allocation of the origin or in a slot of the pool of extras: two bits of the byte, and what the
    /// readers of the extra data (every verification reads them) test before they decode anything.
    #[inline(always)]
    const fn has_extra(self) -> bool {
        self as u8 & (Self::WITH_EXTRA_MASK | SLOT_EXTRA) != 0
    }

    /// Whether the extra data is a slot of the pool of extras.
    #[inline(always)]
    const fn slot_extra(self) -> bool {
        self as u8 & SLOT_EXTRA != 0
    }

    /// A derived origin of no edges whose extra data is a slot of the pool of extras.
    const fn empty_with_slot_extra(kind: DerivedOriginKind) -> Self {
        match kind {
            DerivedOriginKind::Derived => Self::DerivedEmptyEx,
            DerivedOriginKind::DerivedUntracked => Self::DerivedUntrackedEmptyEx,
        }
    }

    /// Whether the edges are a list of a slot of the pools: one test of the byte.
    #[inline(always)]
    const fn pooled_short(self) -> bool {
        self as u8 & (IN_POOL | LONG) == IN_POOL
    }

    /// Whether the edges are of the wide layout: the bit of the byte that the layout is. (Of a derived origin; an assigned one has none.)
    #[inline(always)]
    const fn wide_bit(self) -> bool {
        self as u8 & QueryEdgeLayout::Wide as u8 != 0
    }

    /// Whether the origin is derived with untracked reads: of a derived origin, the low bit of the kind is whether it was tracked.
    #[inline(always)]
    const fn untracked_bit(self) -> bool {
        self as u8 & 1 == 0
    }

    /// Whether the edges are in the pools as one value of a pool of boxed slices.
    const fn long(self) -> bool {
        self as u8 & LONG != 0
    }

    /// A derived origin whose edges are in the pools, as a list of the pools of lists or as a long one.
    const fn pooled(
        kind: DerivedOriginKind,
        layout: QueryEdgeLayout,
        long: bool,
        extra: bool,
    ) -> Self {
        use DerivedOriginKind::{Derived, DerivedUntracked};
        use QueryEdgeLayout::{Packed, Wide};
        match (kind, layout, long, extra) {
            (Derived, Packed, true, false) => Self::DerivedLong,
            (Derived, Wide, true, false) => Self::DerivedWideLong,
            (DerivedUntracked, Packed, true, false) => Self::DerivedUntrackedLong,
            (DerivedUntracked, Wide, true, false) => Self::DerivedUntrackedWideLong,
            (Derived, Packed, true, true) => Self::DerivedLongEx,
            (Derived, Wide, true, true) => Self::DerivedWideLongEx,
            (DerivedUntracked, Packed, true, true) => Self::DerivedUntrackedLongEx,
            (DerivedUntracked, Wide, true, true) => Self::DerivedUntrackedWideLongEx,
            (Derived, Packed, false, true) => Self::DerivedPooledEx,
            (Derived, Wide, false, true) => Self::DerivedWidePooledEx,
            (DerivedUntracked, Packed, false, true) => Self::DerivedUntrackedPooledEx,
            (DerivedUntracked, Wide, false, true) => Self::DerivedUntrackedWidePooledEx,
            (kind, layout, false, false) => Self::pooled_in_a_slot(kind, layout),
        }
    }

    const fn pooled_in_a_slot(kind: DerivedOriginKind, layout: QueryEdgeLayout) -> Self {
        match (kind, layout) {
            (DerivedOriginKind::Derived, QueryEdgeLayout::Packed) => Self::DerivedPooled,
            (DerivedOriginKind::Derived, QueryEdgeLayout::Wide) => Self::DerivedWidePooled,
            (DerivedOriginKind::DerivedUntracked, QueryEdgeLayout::Packed) => {
                Self::DerivedUntrackedPooled
            }
            (DerivedOriginKind::DerivedUntracked, QueryEdgeLayout::Wide) => {
                Self::DerivedUntrackedWidePooled
            }
        }
    }

    const fn without_extra(origin: QueryOriginTag) -> Self {
        match origin {
            QueryOriginTag::Assigned => Self::Assigned,
            QueryOriginTag::Derived => Self::Derived,
            QueryOriginTag::DerivedWide => Self::DerivedWide,
            QueryOriginTag::DerivedUntracked => Self::DerivedUntracked,
            QueryOriginTag::DerivedUntrackedWide => Self::DerivedUntrackedWide,
        }
    }

    const fn with_extra(origin: QueryOriginTag) -> Self {
        match origin {
            QueryOriginTag::Assigned => Self::AssignedExtra,
            QueryOriginTag::Derived => Self::DerivedExtra,
            QueryOriginTag::DerivedWide => Self::DerivedWideExtra,
            QueryOriginTag::DerivedUntracked => Self::DerivedUntrackedExtra,
            QueryOriginTag::DerivedUntrackedWide => Self::DerivedUntrackedWideExtra,
        }
    }

    /// Whether the origin has extra data: the one bit of the byte that says so, which every value of this type has right.
    const fn layout(self) -> OriginAndExtraLayout {
        if self as u8 & Self::WITH_EXTRA_MASK == 0 {
            OriginAndExtraLayout::WithoutExtra
        } else {
            OriginAndExtraLayout::WithExtra
        }
    }

    /// The origin tag: the low three bits of the byte, which every variant has as the discriminant of the [`QueryOriginTag`] it is made
    /// of, read from a table that the mask indexes, so that the read is a load and not a test of each of the variants.
    #[inline(always)]
    const fn origin(self) -> QueryOriginTag {
        Self::ORIGINS[(self as u8 & Self::ORIGIN_MASK) as usize]
    }

    const ORIGIN_MASK: u8 = 0b111;

    /// The origin tag of each value of the low bits: the values that no tag has are never read, and are the first.
    const ORIGINS: [QueryOriginTag; 8] = {
        let mut table = [QueryOriginTag::Assigned; 8];
        table[QueryOriginTag::Assigned as usize] = QueryOriginTag::Assigned;
        table[QueryOriginTag::Derived as usize] = QueryOriginTag::Derived;
        table[QueryOriginTag::DerivedWide as usize] = QueryOriginTag::DerivedWide;
        table[QueryOriginTag::DerivedUntracked as usize] = QueryOriginTag::DerivedUntracked;
        table[QueryOriginTag::DerivedUntrackedWide as usize] = QueryOriginTag::DerivedUntrackedWide;
        table
    };

    /// The origin tag by the variant it is of: what [`Self::origin`] must say for each.
    #[cfg(test)]
    const fn origin_by_variant(self) -> QueryOriginTag {
        match self {
            Self::Assigned | Self::AssignedExtra => QueryOriginTag::Assigned,
            Self::Derived
            | Self::DerivedExtra
            | Self::DerivedPooled
            | Self::DerivedLong
            | Self::DerivedEmptyEx
            | Self::DerivedPooledEx
            | Self::DerivedLongEx => QueryOriginTag::Derived,
            Self::DerivedWide
            | Self::DerivedWideExtra
            | Self::DerivedWidePooled
            | Self::DerivedWideLong
            | Self::DerivedWidePooledEx
            | Self::DerivedWideLongEx => QueryOriginTag::DerivedWide,
            Self::DerivedUntracked
            | Self::DerivedUntrackedExtra
            | Self::DerivedUntrackedPooled
            | Self::DerivedUntrackedLong
            | Self::DerivedUntrackedEmptyEx
            | Self::DerivedUntrackedPooledEx
            | Self::DerivedUntrackedLongEx => QueryOriginTag::DerivedUntracked,
            Self::DerivedUntrackedWide
            | Self::DerivedUntrackedWideExtra
            | Self::DerivedUntrackedWidePooled
            | Self::DerivedUntrackedWideLong
            | Self::DerivedUntrackedWidePooledEx
            | Self::DerivedUntrackedWideLongEx => QueryOriginTag::DerivedUntrackedWide,
        }
    }
}

/// The payload of [`OriginAndExtra`].
union OriginAndExtraPayload {
    /// The allocation storing derived edges and, for origins with extra data, that data.
    allocation: NonNull<()>,

    /// The identity of the assigning query for a directly stored assigned origin.
    index: Id,
}

#[repr(C)]
struct AssignedOriginAndExtra<Db: Database> {
    extra: QueryRevisionsExtraInner<Db>,
    index: Id,
}

/// An input or output query edge.
///
/// This type stores the [`QueryEdgeKind`] as a tag on the `IngredientIndex` without
/// increasing the size of the type. Its 12-byte size is meaningful because inputs and
/// outputs are stored contiguously.
#[derive(Copy, Clone, Eq)]
pub struct QueryEdge {
    // Store the word that an `Id` holds its index in (`NonZeroU32(index + 1)`) rather than nesting an `Id`, which
    // has a generation. Packed origins unpack many transient `QueryEdge`s while flattening cycles; keeping the
    // fields split lets that conversion, `kind`, `Hash`, and `Eq` operate on the decoded words directly, and
    // makes the `Id` of an edge with no arithmetic and nothing to prove: the word is never zero.
    index: NonZeroU32,
    generation: u32,
    ingredient: IngredientIndex,
}

const _: [(); std::mem::size_of::<QueryEdge>()] = [(); 12];

impl QueryEdge {
    /// Create an input query edge with the given index.
    pub const fn input(key: DatabaseKeyIndex) -> QueryEdge {
        let id = key.key_index();

        QueryEdge {
            index: id.index_word(),
            generation: id.generation(),
            ingredient: key.ingredient_index(),
        }
    }

    /// Create an output query edge with the given index.
    pub const fn output(key: DatabaseKeyIndex) -> QueryEdge {
        let id = key.key_index();

        QueryEdge {
            index: id.index_word(),
            generation: id.generation(),
            ingredient: key.ingredient_index().with_tag(true),
        }
    }

    /// Return the key of this query edge.
    pub const fn key(self) -> DatabaseKeyIndex {
        // Clear the tag to restore the original index.
        DatabaseKeyIndex::new(self.ingredient.with_tag(false), self.id())
    }

    /// Returns the kind of this query edge.
    pub const fn kind(self) -> QueryEdgeKind {
        if self.ingredient.tag() {
            QueryEdgeKind::Output
        } else {
            QueryEdgeKind::Input
        }
    }

    /// The edge a persisted memo has in place of its dependencies on inputs of the watermark
    /// durability or higher: it stands for all of them, and is out of date once any input of
    /// that durability has changed since the memo was verified. It belongs to no ingredient
    /// (it uses the one index no ingredient has) and is checked where edges are verified.
    #[cfg(feature = "persistence")]
    pub(crate) const fn watermark() -> QueryEdge {
        QueryEdge {
            index: NonZeroU32::MIN,
            generation: 0,
            ingredient: const { IngredientIndex::from_stored(IngredientIndex::MAX_INDEX) },
        }
    }

    /// Whether this is [`Self::watermark`].
    pub(crate) const fn is_watermark(self) -> bool {
        self.ingredient.as_u32() == IngredientIndex::MAX_INDEX
    }

    /// The edge a restored memo has in place of a set of edges it shares with other memos: the
    /// number of the set among those restored (see `flatten::shared_set`). It stands for every
    /// edge of the set, and is out of date once any of them is. Like the watermark it belongs to
    /// no ingredient (the index below the watermark's) and is checked where edges are verified.
    #[cfg(feature = "persistence")]
    pub(crate) const fn set(number: crate::flatten::RestoredSetId) -> QueryEdge {
        QueryEdge {
            // The number of a set is below the last, as there are not so many sets.
            index: NonZeroU32::MIN.saturating_add(number.number()),
            generation: 0,
            ingredient: const { IngredientIndex::from_stored(IngredientIndex::MAX_INDEX - 1) },
        }
    }

    /// Whether this is a [`Self::set`].
    pub(crate) const fn is_set(self) -> bool {
        self.ingredient.as_u32() == IngredientIndex::MAX_INDEX - 1
    }

    /// The number of the set this edge stands for.
    #[cfg(feature = "persistence")]
    pub(crate) const fn set_number(self) -> u32 {
        self.index.get() - 1
    }

    /// Whether this edge stands for inputs, not for a query: the watermark or a set.
    pub(crate) const fn is_summary(self) -> bool {
        self.is_watermark() || self.is_set()
    }

    const fn id(self) -> Id {
        Id::of_parts(self.index, self.generation)
    }
}

impl PartialEq for QueryEdge {
    /// The index and the generation are compared as one word, then the ingredient: a scan of the edges of a query leaves at the
    /// first compare of an edge that is not this one, whatever order the compiler puts the fields in (it had put the generation,
    /// which is the same for almost every edge, before the index, and a scan paid for both on each edge).
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.index_and_generation() == other.index_and_generation()
            && self.ingredient == other.ingredient
    }
}

impl QueryEdge {
    #[inline]
    const fn index_and_generation(&self) -> u64 {
        self.index.get() as u64 | ((self.generation as u64) << 32)
    }
}

impl std::hash::Hash for QueryEdge {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        let &Self {
            index,
            ingredient,
            generation: _,
        } = self;
        // A query should never depend on the same ingredient and index at different generations:
        // advancing the generation replaces the previous identity. If this assumption is ever
        // violated, `Eq` still compares the generation, so omitting it here only causes a hash
        // collision. The ingredient's tag bit includes the edge kind in the hash.
        state.write_u32(index.get());
        state.write_u32(ingredient.as_u32());
    }
}

impl std::fmt::Debug for QueryEdge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut tuple = match self.kind() {
            QueryEdgeKind::Input => f.debug_tuple("Input"),
            QueryEdgeKind::Output => f.debug_tuple("Output"),
        };
        tuple.field(&self.key()).finish()
    }
}

/// A retained 8-byte query edge.
///
/// Query origins use this representation when every edge fits. Otherwise, the origin
/// retains the existing full-width [`QueryEdge`] slice.
///
/// `metadata` has the following layout, from most significant to least significant
/// bit:
///
/// ```text
/// [ingredient: 12][generation: 20]
/// ```
///
/// `index` stores the complete 32-bit key index separately. Only input edges can use
/// this representation. Output edges, ingredient indices, and generations that do
/// not fit use the wide [`QueryEdge`] layout.
#[derive(Copy, Clone)]
pub(crate) struct PackedQueryEdge {
    index: NonZeroU32,
    metadata: u32,
}

const _: [(); std::mem::size_of::<PackedQueryEdge>()] = [(); 8];

impl PackedQueryEdge {
    const INGREDIENT_SHIFT: u32 = 20;
    const GENERATION_MASK: u32 = 0xFFFFF;
    const INGREDIENT_MASK: u32 = 0xFFF;

    const fn new(edge: QueryEdge) -> Option<Self> {
        let ingredient = edge.ingredient.as_u32();

        if ingredient > Self::INGREDIENT_MASK || edge.generation > Self::GENERATION_MASK {
            return None;
        }

        Some(PackedQueryEdge {
            index: edge.index,
            metadata: edge.generation | (ingredient << Self::INGREDIENT_SHIFT),
        })
    }

    const fn edge(self) -> QueryEdge {
        QueryEdge {
            index: self.index,
            generation: self.metadata & Self::GENERATION_MASK,
            ingredient: IngredientIndex::from_stored(self.metadata >> Self::INGREDIENT_SHIFT),
        }
    }
}

/// A read-only view over the retained edges for a query origin.
#[derive(Copy, Clone)]
pub struct QueryEdges<'a> {
    data: QueryEdgesData<'a>,
}

#[derive(Copy, Clone)]
enum QueryEdgesData<'a> {
    /// Packed edges, in a pool or in an allocation.
    Packed(&'a [edge_cells::PackedCell]),
    /// Wide edges, in a pool or in an allocation.
    Wide(&'a [edge_cells::WideCell]),
    /// Edges that are not in cells: of an origin that is not stored.
    Plain(&'a [QueryEdge]),
}

type PackedWord = crate::wishing_tree::Word<
    edge_cells::PackedCell,
    crate::reading::Edges,
    { crate::reading::LISTS },
    { crate::reading::LIST },
>;
type LongPackedWord = crate::wishing_tree::Word<
    crate::wishing_tree::Once<Box<[edge_cells::PackedCell]>>,
    crate::reading::Edges,
    { crate::reading::LONGS },
    1,
>;
type LongWideWord = crate::wishing_tree::Word<
    crate::wishing_tree::Once<Box<[edge_cells::WideCell]>>,
    crate::reading::Edges,
    { crate::reading::LONGS },
    1,
>;
type WideWord = crate::wishing_tree::Word<
    edge_cells::WideCell,
    crate::reading::Edges,
    { crate::reading::LISTS },
    { crate::reading::LIST },
>;

impl<'a> QueryEdges<'a> {
    const fn packed(edges: &'a [edge_cells::PackedCell]) -> Self {
        QueryEdges {
            data: QueryEdgesData::Packed(edges),
        }
    }

    const fn wide(edges: &'a [edge_cells::WideCell]) -> Self {
        QueryEdges {
            data: QueryEdgesData::Wide(edges),
        }
    }

    pub(crate) const fn plain(edges: &'a [QueryEdge]) -> Self {
        QueryEdges {
            data: QueryEdgesData::Plain(edges),
        }
    }

    pub(crate) const fn len(self) -> usize {
        match self.data {
            QueryEdgesData::Packed(edges) => edges.len(),
            QueryEdgesData::Wide(edges) => edges.len(),
            QueryEdgesData::Plain(edges) => edges.len(),
        }
    }

    #[cfg(test)]
    pub(crate) const fn allocation_size(self) -> usize {
        match self.data {
            QueryEdgesData::Packed(edges) => std::mem::size_of_val(edges),
            QueryEdgesData::Wide(edges) => std::mem::size_of_val(edges),
            QueryEdgesData::Plain(edges) => std::mem::size_of_val(edges),
        }
    }

    #[inline(always)]
    pub(crate) fn iter(self) -> QueryEdgeIter<'a> {
        let data = match self.data {
            QueryEdgesData::Packed(edges) => QueryEdgeIterData::Packed(edges.iter()),
            QueryEdgesData::Wide(edges) => QueryEdgeIterData::Wide(edges.iter()),
            QueryEdgesData::Plain(edges) => QueryEdgeIterData::Plain(edges.iter()),
        };

        QueryEdgeIter { data }
    }

    pub(crate) fn iter_outputs(self) -> impl DoubleEndedIterator<Item = QueryEdge> + use<'a> {
        // Only a list of wide edges has an output: the packed layout is for inputs.
        let (plain, wide) = match self.data {
            QueryEdgesData::Wide(edges) => (&[][..], edges),
            QueryEdgesData::Plain(edges) => (edges, &[][..]),
            QueryEdgesData::Packed(_) => (&[][..], &[][..]),
        };

        plain
            .iter()
            .copied()
            .chain(wide.iter().map(Cell::load))
            .filter(|edge| matches!(edge.kind(), QueryEdgeKind::Output))
    }

    #[cfg(test)]
    const fn is_packed(self) -> bool {
        matches!(self.data, QueryEdgesData::Packed(_))
    }
}

pub struct QueryEdgeIter<'a> {
    data: QueryEdgeIterData<'a>,
}

enum QueryEdgeIterData<'a> {
    Packed(std::slice::Iter<'a, edge_cells::PackedCell>),
    Wide(std::slice::Iter<'a, edge_cells::WideCell>),
    Plain(std::slice::Iter<'a, QueryEdge>),
}

impl Iterator for QueryEdgeIter<'_> {
    type Item = QueryEdge;

    #[inline(always)]
    fn next(&mut self) -> Option<Self::Item> {
        match &mut self.data {
            QueryEdgeIterData::Packed(edges) => {
                edges.next().map(|cell| PackedQueryEdge::edge(cell.load()))
            }
            QueryEdgeIterData::Wide(edges) => edges.next().map(Cell::load),
            QueryEdgeIterData::Plain(edges) => edges.next().copied(),
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let len = self.len();
        (len, Some(len))
    }
}

impl DoubleEndedIterator for QueryEdgeIter<'_> {
    fn next_back(&mut self) -> Option<Self::Item> {
        match &mut self.data {
            QueryEdgeIterData::Packed(edges) => edges
                .next_back()
                .map(|cell| PackedQueryEdge::edge(cell.load())),
            QueryEdgeIterData::Wide(edges) => edges.next_back().map(Cell::load),
            QueryEdgeIterData::Plain(edges) => edges.next_back().copied(),
        }
    }
}

impl ExactSizeIterator for QueryEdgeIter<'_> {
    fn len(&self) -> usize {
        match &self.data {
            QueryEdgeIterData::Packed(edges) => edges.len(),
            QueryEdgeIterData::Wide(edges) => edges.len(),
            QueryEdgeIterData::Plain(edges) => edges.len(),
        }
    }
}

impl std::iter::FusedIterator for QueryEdgeIter<'_> {}

impl<'a> IntoIterator for QueryEdges<'a> {
    type Item = QueryEdge;
    type IntoIter = QueryEdgeIter<'a>;

    #[inline(always)]
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl std::fmt::Debug for QueryEdges<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum QueryEdgeKind {
    Input,
    Output,
}

/// Returns the (tracked) outputs that were executed in computing this memoized value.
///
/// These will always be in execution order.
pub(crate) fn output_edges(
    input_outputs: QueryEdges<'_>,
) -> impl DoubleEndedIterator<Item = DatabaseKeyIndex> + use<'_> {
    input_outputs.iter_outputs().map(QueryEdge::key)
}

/// When a query is pushed onto the `active_query` stack, this guard
/// is returned to represent its slot. The guard can be used to pop
/// the query from the stack -- in the case of unwinding, the guard's
/// destructor will also remove the query.
pub(crate) struct ActiveQueryGuard<'me, Db: Database> {
    local_state: &'me DbLocal<Db>,
    #[cfg(debug_assertions)]
    push_len: usize,
    pub(crate) database_key_index: DatabaseKeyIndex<crate::zalsa::Function>,
}

impl<'me, Db: Database> ActiveQueryGuard<'me, Db> {
    /// Runs `f` on the frame this guard pushed, which must still be on top of the stack.
    ///
    /// # Panics
    ///
    /// Panics if the query stack is empty or already borrowed. The stack stays
    /// mutably borrowed while `f` runs, as in [`ZalsaLocal::with_query_stack_mut`].
    ///
    /// With debug assertions enabled, also panics if the stack depth differs
    /// from its depth when this guard was created.
    #[inline(always)]
    fn with_frame_mut<R>(&self, f: impl UnwindSafe + FnOnce(&mut ActiveQuery) -> R) -> R {
        self.local_state.with_query_stack_mut(|stack| {
            #[cfg(debug_assertions)]
            assert_eq!(stack.len(), self.push_len, "mismatched push and pop");
            f(stack.last_mut().unwrap())
        })
    }

    /// How deep in the stack this guard's frame is: the key of what its query has accumulated, which waits outside the frame.
    #[cfg(feature = "accumulator")]
    #[inline(always)]
    fn depth(&self) -> usize {
        #[cfg(debug_assertions)]
        {
            self.push_len
        }
        #[cfg(not(debug_assertions))]
        {
            self.local_state.with_query_stack(|stack| stack.len())
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn set_ownership(&self, ownership: Box<crate::ownership::MemoOwnership>) {
        self.with_frame_mut(|frame| frame.ownership = Some(ownership));
    }

    /// Initialize the tracked struct ids with the values from the prior execution.
    pub(crate) fn seed_tracked_struct_ids(&self, tracked_struct_ids: &[(Identity, Id)]) {
        if tracked_struct_ids.is_empty() {
            return;
        }

        self.with_frame_mut(|frame| {
            frame.tracked_struct_ids_mut().seed(tracked_struct_ids);
        })
    }

    /// Append the given `outputs` to the query's output list.
    pub(crate) fn seed_iteration(
        &self,
        previous: &QueryRevisions<Db>,
        reading: crate::reading::Reading<'_, Db>,
    ) {
        let durability = previous.durability;
        let changed_at = previous.changed_at;
        let edges = previous.origin(reading).edges();
        let untracked_read = previous.is_derived_untracked();

        let tracked_ids = previous.tracked_struct_ids(reading);

        self.with_frame_mut(|frame| {
            frame.seed_iteration(durability, changed_at, edges, untracked_read, tracked_ids);
        })
    }

    /// Record a read of the previous result before passing it to a cycle callback.
    pub(crate) fn report_previous_result_read(&self, previous: &QueryRevisions<Db>) {
        self.with_frame_mut(|frame| frame.add_previous_result_read(previous))
    }

    #[inline]
    pub(crate) fn has_cycle_heads(&self) -> bool {
        self.with_frame_mut(|frame| !frame.cycle_heads().is_empty())
    }

    pub(crate) fn take_cycle_heads(&mut self) -> CycleHeads {
        self.with_frame_mut(ActiveQuery::take_cycle_heads)
    }

    pub(crate) fn detach(self) -> DetachedQuery<'me, Db> {
        let input_outputs = self.with_frame_mut(ActiveQuery::detach_input_outputs);
        DetachedQuery {
            guard: self,
            input_outputs,
        }
    }

    /// Invoked when the query has successfully completed execution.
    fn complete(
        self,
        iteration: IterationStamp,
        pools: &crate::reading::Lists,
    ) -> CompletedQuery<Db> {
        let query = self.local_state.with_query_stack_mut(|stack| {
            #[cfg(feature = "accumulator")]
            let accumulated = self.local_state.take_staged(stack.len());
            let mut lanes = self.local_state.lanes.borrow_mut();
            stack.pop_into_revisions::<Db>(
                self.database_key_index,
                iteration,
                Some((pools, &mut lanes)),
                #[cfg(debug_assertions)]
                self.push_len,
                #[cfg(feature = "accumulator")]
                accumulated,
            )
        });
        std::mem::forget(self);
        query
    }

    /// Pops an active query from the stack. Returns the [`CompletedQuery`]
    /// which summarizes the other queries that were accessed during this
    /// query's execution.
    #[inline]
    pub(crate) fn pop(
        self,
        iteration: IterationStamp,
        pools: &crate::reading::Lists,
    ) -> CompletedQuery<Db> {
        self.complete(iteration, pools)
    }

    fn pop_detached_completion(
        self,
        iteration: IterationStamp,
        detached_input_outputs: DetachedInputOutputs,
        force_extra: bool,
    ) -> QueryCompletion<Db> {
        let completion = self.local_state.with_query_stack_mut(move |stack| {
            #[cfg(feature = "accumulator")]
            let accumulated = self.local_state.take_staged(stack.len());
            stack.pop_detached_completion::<Db>(
                self.database_key_index,
                iteration,
                detached_input_outputs,
                force_extra,
                #[cfg(debug_assertions)]
                self.push_len,
                #[cfg(feature = "accumulator")]
                accumulated,
            )
        });
        std::mem::forget(self);
        completion
    }
}

pub(crate) struct DetachedQuery<'me, Db: Database> {
    guard: ActiveQueryGuard<'me, Db>,
    input_outputs: DetachedInputOutputs,
}

impl<Db: Database> DetachedQuery<'_, Db> {
    pub(crate) fn input_outputs(&self) -> &[QueryEdge] {
        self.input_outputs.input_outputs()
    }

    pub(crate) fn pop_completion(
        self,
        iteration: IterationStamp,
        force_extra: bool,
    ) -> QueryCompletion<Db> {
        let Self {
            guard,
            input_outputs,
        } = self;
        guard.pop_detached_completion(iteration, input_outputs, force_extra)
    }
}

impl<Db: Database> Drop for ActiveQueryGuard<'_, Db> {
    fn drop(&mut self) {
        // Drop user values after releasing the stack borrow.
        #[cfg(feature = "accumulator")]
        let _discarded = self.local_state.take_staged(self.depth());
        self.local_state
            .query_stack
            .borrow_mut()
            .pop_active_query(
                self.database_key_index,
                #[cfg(debug_assertions)]
                self.push_len,
            )
            .clear();
    }
}

#[cfg(feature = "persistence")]
pub(crate) mod persistence {
    #[cfg(test)]
    use super::QueryOriginRef;
    use super::{QueryEdge, QueryEdges, QueryRevisions, QueryRevisionsExtra};
    use crate::sync::atomic::{AtomicBool, Ordering};
    use crate::{Database, DatabaseKeyIndex};
    use crate::{Durability, Revision};

    impl super::DetachedOrigin {
        /// The origin of a saved one, which owns its edges. Only the references a saved origin has to sets that the state saved are given an
        /// edge each, and only after each has been validated.
        fn from_saved(
            origin: PersistentQueryOrigin,
        ) -> Result<Self, crate::DependencyRestoreError> {
            Ok(match origin {
                PersistentQueryOrigin::Assigned(key) => Self::Assigned(key),
                PersistentQueryOrigin::Derived(edges) => Self::Derived {
                    untracked: false,
                    edges: edges.iter().copied().collect(),
                },
                PersistentQueryOrigin::DerivedUntracked(edges) => Self::Derived {
                    untracked: true,
                    edges: edges.iter().copied().collect(),
                },
                PersistentQueryOrigin::SharedDerived(sets, edges) => Self::Derived {
                    untracked: false,
                    edges: crate::flatten::refer_to_saved(&sets, &edges)?.collect(),
                },
                PersistentQueryOrigin::SharedDerivedUntracked(sets, edges) => Self::Derived {
                    untracked: true,
                    edges: crate::flatten::refer_to_saved(&sets, &edges)?.collect(),
                },
            })
        }
    }

    impl QueryEdge {
        const fn raw_key(self) -> DatabaseKeyIndex {
            DatabaseKeyIndex::new(self.ingredient, self.id())
        }
    }

    impl serde::Serialize for QueryEdge {
        fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
        where
            S: serde::Serializer,
        {
            serde::Serialize::serialize(&self.raw_key(), serializer)
        }
    }

    impl<'de> serde::Deserialize<'de> for QueryEdge {
        fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            let key: DatabaseKeyIndex = serde::Deserialize::deserialize(deserializer)?;
            QueryEdge::saved(key.key_index(), key.ingredient_index())
                .map_err(crate::restore::dependency_error)
        }
    }

    impl QueryEdge {
        /// The edge a state saved as this id of this ingredient. A set is not saved as an edge.
        fn saved(
            id: crate::Id,
            ingredient: crate::IngredientIndex,
        ) -> Result<Self, crate::DependencyRestoreError> {
            if ingredient.with_tag(false).as_u32() == crate::IngredientIndex::MAX_INDEX - 1 {
                return Err(crate::DependencyRestoreError::EncodedSetEdge);
            }
            Ok(QueryEdge {
                index: id.index_word(),
                generation: id.generation(),
                ingredient,
            })
        }
    }

    /// The edges of an origin, saved as one string of bytes by a serializer that is not for a person to read: a
    /// restore reads a memo's edges as a string and not as a value for each of the two numbers of each. What
    /// is for a person to read has them as a sequence, and a restore reads either, from a format that says what
    /// it holds as it is read.
    /// An edge is the bits of its id, then its ingredient's number, both as little-endian bytes.
    mod edges {
        use super::QueryEdge;
        use crate::set_table::{get, put};
        use serde::Serialize;

        /// What an edge is saved as, where the format is not read by people: the key of the query as a number, and the
        /// ingredient it is of with the tag it carries as the last bit, each as a number of the bytes it takes (see
        /// `set_table`). An edge was twelve bytes and is four or five: the keys of a workspace are a few thousand and
        /// its ingredients a few hundred. A list of none is the empty list, which is a byte.
        pub(super) fn serialize<S>(edges: &[QueryEdge], serializer: S) -> Result<S::Ok, S::Error>
        where
            S: serde::Serializer,
        {
            if serializer.is_human_readable() || edges.is_empty() {
                return edges.serialize(serializer);
            }
            let mut bytes = Vec::with_capacity(edges.len() * 5);
            for edge in edges {
                let key = edge.raw_key();
                let ingredient = key.ingredient_index().as_u32();
                put(&mut bytes, key.key_index().as_bits());
                put(
                    &mut bytes,
                    u64::from(
                        (ingredient & crate::IngredientIndex::MAX_INDEX) << 1 | ingredient >> 31,
                    ),
                );
            }
            serializer.serialize_bytes(&bytes)
        }

        pub(super) fn deserialize<'de, D>(deserializer: D) -> Result<Box<[QueryEdge]>, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            struct Edges;

            impl<'de> serde::de::Visitor<'de> for Edges {
                type Value = Box<[QueryEdge]>;

                fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                    formatter.write_str("some edges, as bytes or as a sequence")
                }

                fn visit_bytes<E: serde::de::Error>(self, bytes: &[u8]) -> Result<Self::Value, E> {
                    let mut edges = Vec::with_capacity(bytes.len() / 2);
                    let mut at = 0;
                    while at < bytes.len() {
                        let (Some(id), Some(ingredient)) =
                            (get(bytes, &mut at), get(bytes, &mut at))
                        else {
                            return Err(E::invalid_length(bytes.len(), &"a whole number of edges"));
                        };
                        let id = crate::Id::try_from_bits(id)
                            .ok_or_else(|| E::custom("an edge has an id with no index"))?;
                        let index = u32::try_from(ingredient >> 1)
                            .ok()
                            .and_then(crate::IngredientIndex::admit)
                            .ok_or_else(|| {
                                E::custom("an edge has an ingredient that is not one")
                            })?;
                        let ingredient = index.with_tag(ingredient & 1 != 0);
                        edges.push(
                            QueryEdge::saved(id, ingredient)
                                .map_err(crate::restore::dependency_error)?,
                        );
                    }
                    Ok(edges.into_boxed_slice())
                }

                fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
                where
                    A: serde::de::SeqAccess<'de>,
                {
                    let mut edges = Vec::with_capacity(seq.size_hint().unwrap_or(0).min(4096));
                    while let Some(edge) = seq.next_element()? {
                        edges.push(edge);
                    }
                    Ok(edges.into_boxed_slice())
                }
            }

            // What reads this is not what wrote it: a state says how it was saved by what is in it, and
            // not by what its deserializer says of itself (see `tests/persistence_formats.rs`).
            deserializer.deserialize_any(Edges)
        }
    }

    /// The numbers of the sets a memo refers to, where the format is not read by people: each as its distance from the one
    /// before, which is small where a memo's sets were numbered as they were first reached. Of a list of none, the empty list.
    mod set_ids {
        use crate::set_table::{get, put, unzigzag, width, zigzag};
        use serde::Serialize;

        pub(super) fn serialize<S>(ids: &[u32], serializer: S) -> Result<S::Ok, S::Error>
        where
            S: serde::Serializer,
        {
            if serializer.is_human_readable() || ids.is_empty() {
                return ids.serialize(serializer);
            }
            // As the list MessagePack makes of them, a number is a byte where it is under 128: of a few sets that is smaller than
            // bytes, which are a header more. Neither is made to be measured.
            let distance = |before: &mut i64, id: u32| {
                let distance = zigzag(i64::from(id) - *before);
                *before = i64::from(id);
                distance
            };
            let list = match ids.len() {
                0..=15 => 1,
                16..=0xffff => 3,
                _ => 5,
            } + ids
                .iter()
                .map(|&id| match id {
                    0..=0x7f => 1,
                    0x80..=0xff => 2,
                    0x100..=0xffff => 3,
                    _ => 5,
                })
                .sum::<usize>();
            let mut before = 0;
            let length: usize = ids.iter().map(|&id| width(distance(&mut before, id))).sum();
            let packed = match length {
                0..=0xff => 2,
                0x100..=0xffff => 3,
                _ => 5,
            } + length;
            if list <= packed {
                return ids.serialize(serializer);
            }
            let mut bytes = Vec::with_capacity(length);
            let mut before = 0;
            for &id in ids {
                put(&mut bytes, distance(&mut before, id));
            }
            serializer.serialize_bytes(&bytes)
        }

        pub(super) fn deserialize<'de, D>(deserializer: D) -> Result<Box<[u32]>, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            struct Ids;

            impl<'de> serde::de::Visitor<'de> for Ids {
                type Value = Box<[u32]>;

                fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                    formatter.write_str("the numbers of sets, as bytes or as a sequence")
                }

                fn visit_bytes<E: serde::de::Error>(self, bytes: &[u8]) -> Result<Self::Value, E> {
                    let mut ids = Vec::with_capacity(bytes.len());
                    let (mut at, mut before) = (0, 0i64);
                    while at < bytes.len() {
                        let distance = get(bytes, &mut at)
                            .ok_or_else(|| E::invalid_length(bytes.len(), &"whole numbers"))?;
                        before = before
                            .checked_add(unzigzag(distance))
                            .ok_or_else(|| E::custom("the number of a set is out of range"))?;
                        ids.push(
                            u32::try_from(before)
                                .map_err(|_| E::custom("the number of a set is out of range"))?,
                        );
                    }
                    Ok(ids.into_boxed_slice())
                }

                fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
                where
                    A: serde::de::SeqAccess<'de>,
                {
                    let mut ids = Vec::with_capacity(seq.size_hint().unwrap_or(0).min(4096));
                    while let Some(id) = seq.next_element()? {
                        ids.push(id);
                    }
                    Ok(ids.into_boxed_slice())
                }
            }

            deserializer.deserialize_any(Ids)
        }
    }

    impl serde::Serialize for QueryEdges<'_> {
        fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
        where
            S: serde::Serializer,
        {
            serializer.collect_seq(self.iter())
        }
    }

    /// Safe owning representation of a query origin used for persistence.
    #[derive(Debug, serde::Deserialize)]
    #[serde(rename = "QueryOrigin")]
    pub(crate) enum PersistentQueryOrigin {
        Assigned(DatabaseKeyIndex),
        Derived(#[serde(with = "edges")] Box<[QueryEdge]>),
        DerivedUntracked(#[serde(with = "edges")] Box<[QueryEdge]>),
        /// The edges of the saved sets with these numbers, and these edges besides: a set that
        /// many memos depend on is saved once, in the ingredient's list of sets.
        SharedDerived(
            #[serde(with = "set_ids")] Box<[u32]>,
            #[serde(with = "edges")] Box<[QueryEdge]>,
        ),
        SharedDerivedUntracked(
            #[serde(with = "set_ids")] Box<[u32]>,
            #[serde(with = "edges")] Box<[QueryEdge]>,
        ),
    }

    /// A variant is written as its number where the format is not meant to be read by people, as
    /// every memo has one and a number is a byte where the name is thirteen; what reads it takes
    /// either, so a state saved with names is read as it always was.
    impl serde::Serialize for PersistentQueryOrigin {
        fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
        where
            S: serde::Serializer,
        {
            use serde::ser::SerializeMap as _;

            struct Edges<'a>(&'a [QueryEdge]);
            struct Ids<'a>(&'a [u32]);

            impl serde::Serialize for Ids<'_> {
                fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
                where
                    S: serde::Serializer,
                {
                    set_ids::serialize(self.0, serializer)
                }
            }

            impl serde::Serialize for Edges<'_> {
                fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
                where
                    S: serde::Serializer,
                {
                    edges::serialize(self.0, serializer)
                }
            }

            fn variant<S, T>(
                serializer: S,
                index: u32,
                name: &'static str,
                value: &T,
            ) -> Result<S::Ok, S::Error>
            where
                S: serde::Serializer,
                T: serde::Serialize + ?Sized,
            {
                if serializer.is_human_readable() {
                    return serializer.serialize_newtype_variant("QueryOrigin", index, name, value);
                }
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry(&index, value)?;
                map.end()
            }

            match self {
                Self::Assigned(key) => variant(serializer, 0, "Assigned", key),
                Self::Derived(edges) => variant(serializer, 1, "Derived", &Edges(edges)),
                Self::DerivedUntracked(edges) => {
                    variant(serializer, 2, "DerivedUntracked", &Edges(edges))
                }
                Self::SharedDerived(sets, edges) => {
                    variant(serializer, 3, "SharedDerived", &(Ids(sets), Edges(edges)))
                }
                Self::SharedDerivedUntracked(sets, edges) => variant(
                    serializer,
                    4,
                    "SharedDerivedUntracked",
                    &(sets, Edges(edges)),
                ),
            }
        }
    }

    impl PersistentQueryOrigin {
        pub(crate) const fn assigned(key: DatabaseKeyIndex) -> Self {
            Self::Assigned(key)
        }

        #[cfg(test)]
        pub(crate) fn derived_untracked(edges: impl IntoIterator<Item = QueryEdge>) -> Self {
            Self::DerivedUntracked(edges.into_iter().collect())
        }

        pub(crate) fn shared_derived(sets: Vec<u32>, edges: Box<[QueryEdge]>) -> Self {
            Self::SharedDerived(sets.into_boxed_slice(), edges)
        }

        pub(crate) fn shared_derived_untracked(sets: Vec<u32>, edges: Box<[QueryEdge]>) -> Self {
            Self::SharedDerivedUntracked(sets.into_boxed_slice(), edges)
        }

        #[cfg(test)]
        pub(crate) const fn as_ref(&self) -> QueryOriginRef<'_> {
            match self {
                Self::Assigned(key) => QueryOriginRef::Assigned(*key),
                Self::Derived(edges) => QueryOriginRef::Derived(QueryEdges::plain(edges)),
                Self::DerivedUntracked(edges) => {
                    QueryOriginRef::DerivedUntracked(QueryEdges::plain(edges))
                }
                Self::SharedDerived(..) | Self::SharedDerivedUntracked(..) => {
                    panic!("shared origins must be expanded before borrowing their edges")
                }
            }
        }
    }

    /// A serialization view that separates the packed origin from optional revision data.
    #[derive(serde::Serialize)]
    #[serde(bound = "")]
    pub(crate) struct MappedQueryRevisions<'a, Db: Database> {
        changed_at: Revision,
        durability: Durability,
        #[serde(rename = "origin")]
        origin: PersistentQueryOrigin,
        #[serde(with = "verified_final")]
        verified_final: AtomicBool,
        extra: Option<MappedQueryRevisionsExtra<'a, Db>>,
        #[cfg(feature = "accumulator")]
        accumulated_inputs: bool,
        #[cfg(feature = "accumulator")]
        #[serde(skip_serializing_if = "Option::is_none")]
        pub(crate) contributors: Option<std::sync::Arc<[QueryEdge]>>,
        #[cfg(feature = "accumulator")]
        #[serde(skip_serializing_if = "Option::is_none")]
        pub(crate) contribution_snapshot:
            Option<crate::function::contribution_snapshot::SnapshotForSave<'a, Db>>,
    }

    // Keep the field order and optional-field behavior of QueryRevisionsExtraInner.
    // This view carries save errors explicitly to accumulator payload encoding.
    #[derive(serde::Serialize)]
    #[serde(rename = "QueryRevisionsExtraInner", bound = "")]
    struct MappedQueryRevisionsExtra<'a, Db: Database> {
        #[serde(skip)]
        _db: std::marker::PhantomData<fn() -> Db>,
        ownership: &'a Option<Box<crate::ownership::MemoOwnership>>,
        tracked_struct_ids: &'a thin_vec::ThinVec<(super::Identity, crate::Id)>,
        cycle_heads: &'a crate::cycle::CycleHeads,
        #[cfg(feature = "accumulator")]
        #[serde(
            skip_serializing_if = "crate::accumulator::accumulated_map::persistence::SerializeAccumulatedMap::<Db>::is_empty"
        )]
        accumulated:
            crate::accumulator::accumulated_map::persistence::SerializeAccumulatedMap<'a, Db>,
    }

    impl<Db: Database> QueryRevisions<Db> {
        pub(crate) fn with_origin<'a>(
            &'a self,
            serialized_origin: PersistentQueryOrigin,
            _errors: Option<&'a crate::save::SaveContext>,
            reading: crate::reading::Reading<'a, Db>,
        ) -> MappedQueryRevisions<'a, Db> {
            let QueryRevisions {
                changed_at,
                durability,
                flags: _,
                #[cfg(feature = "accumulator")]
                ref accumulated_inputs,
                ref origin_and_extra,
            } = *self;

            MappedQueryRevisions {
                changed_at,
                durability,
                #[cfg(feature = "accumulator")]
                accumulated_inputs: accumulated_inputs.load().is_any(),
                #[cfg(feature = "accumulator")]
                contributors: self
                    .contribution_snapshot(reading)
                    .filter(|snapshot| snapshot.is_persistable())
                    .map(|_| {
                        self.contributors(reading)
                            .map(std::sync::Arc::from)
                            .unwrap_or_else(|| {
                                // Preserve the live contributor walk for when
                                // the historical snapshot no longer matches.
                                self.accumulator_origin(reading)
                                    .inputs()
                                    .map(QueryEdge::input)
                                    .collect()
                            })
                    }),
                #[cfg(feature = "accumulator")]
                contribution_snapshot: self
                    .contribution_snapshot(reading)
                    .filter(|snapshot| snapshot.is_persistable())
                    .map(|snapshot| {
                        crate::function::contribution_snapshot::SnapshotForSave::new(
                            snapshot.clone(),
                            _errors,
                        )
                    }),
                extra: origin_and_extra
                    .extra(reading)
                    .map(|extra| MappedQueryRevisionsExtra {
                        _db: std::marker::PhantomData,
                        ownership: &extra.ownership,
                        tracked_struct_ids: &extra.tracked_struct_ids,
                        cycle_heads: &extra.cycle_heads,
                        #[cfg(feature = "accumulator")]
                        accumulated: extra.accumulated.for_save(_errors),
                    }),
                origin: serialized_origin,
                verified_final: AtomicBool::new(self.verified_final(Ordering::Relaxed)),
            }
        }
    }

    #[derive(serde::Deserialize)]
    #[serde(bound = "")]
    struct DeserializeQueryRevisions<Db: Database> {
        changed_at: Revision,
        durability: Durability,
        #[serde(rename = "origin")]
        origin: PersistentQueryOrigin,
        #[serde(with = "verified_final")]
        verified_final: AtomicBool,
        extra: QueryRevisionsExtra<Db>,
        #[cfg(feature = "accumulator")]
        #[serde(default)]
        accumulated_inputs: bool,
        #[cfg(feature = "accumulator")]
        #[serde(default)]
        contributors: Option<std::sync::Arc<[QueryEdge]>>,
        #[cfg(feature = "accumulator")]
        #[serde(default)]
        contribution_snapshot: Option<
            std::sync::Arc<crate::function::contribution_snapshot::ContributionSnapshot<Db>>,
        >,
    }

    /// Revisions are restored detached: what is saved has no pool to be in, so they own what they hold until they are attached to the pools
    /// of the storage that they are installed in.
    impl<'de, Db: Database> serde::Deserialize<'de> for super::DetachedRevisions<Db> {
        fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            let revisions = DeserializeQueryRevisions::<Db>::deserialize(deserializer)?;
            #[cfg(feature = "accumulator")]
            let mut revisions = revisions;

            #[cfg(feature = "accumulator")]
            if let Some(snapshot) = revisions.contribution_snapshot {
                revisions
                    .extra
                    .0
                    .get_or_insert_with(super::QueryRevisionsExtraInner::empty)
                    .contribution_snapshot = Some(snapshot);
            }

            #[cfg(feature = "accumulator")]
            if let Some(contributors) = revisions.contributors {
                if let Some(index) = contributors.iter().position(|edge| {
                    edge.is_summary() || edge.kind() != super::QueryEdgeKind::Input
                }) {
                    return Err(crate::restore::dependency_error(
                        crate::DependencyRestoreError::InvalidContributorEdge { index },
                    ));
                }
                revisions
                    .extra
                    .0
                    .get_or_insert_with(super::QueryRevisionsExtraInner::empty)
                    .contributors = Some(contributors);
            }

            #[cfg(feature = "accumulator")]
            let has_contributors = revisions
                .extra
                .0
                .as_ref()
                .and_then(|extra| extra.contributors.as_ref())
                .is_some_and(|edges| !edges.is_empty());
            #[cfg(feature = "accumulator")]
            let has_snapshot = revisions
                .extra
                .0
                .as_ref()
                .is_some_and(|extra| extra.contribution_snapshot.is_some());
            // See `QueryRevisions::has_accumulator_state`.
            #[cfg(feature = "accumulator")]
            let accumulator_state_flag = if revisions.extra.0.as_ref().is_some_and(|extra| {
                extra.contributors.is_some() || extra.contribution_snapshot.is_some()
            }) {
                16
            } else {
                0
            };
            #[cfg(not(feature = "accumulator"))]
            let accumulator_state_flag = 0;
            Ok(super::DetachedRevisions {
                changed_at: revisions.changed_at,
                durability: revisions.durability,
                flags: u8::from(revisions.verified_final.load(Ordering::Relaxed))
                    | accumulator_state_flag,
                #[cfg(feature = "accumulator")]
                accumulated_inputs: if revisions.accumulated_inputs
                    || has_contributors
                    || has_snapshot
                {
                    crate::accumulator::accumulated_map::InputAccumulatedValues::Any
                } else {
                    crate::accumulator::accumulated_map::InputAccumulatedValues::Empty
                },
                origin: super::DetachedOrigin::from_saved(revisions.origin)
                    .map_err(crate::restore::dependency_error)?,
                extra: revisions.extra,
            })
        }
    }

    // A workaround the fact that `shuttle` atomic types do not implement `serde::{Serialize, Deserialize}`.
    pub(super) mod verified_final {
        use crate::sync::atomic::{AtomicBool, Ordering};

        pub fn serialize<S>(value: &AtomicBool, serializer: S) -> Result<S::Ok, S::Error>
        where
            S: serde::Serializer,
        {
            serde::Serialize::serialize(&value.load(Ordering::Relaxed), serializer)
        }

        pub fn deserialize<'de, D>(deserializer: D) -> Result<AtomicBool, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            serde::Deserialize::deserialize(deserializer).map(AtomicBool::new)
        }
    }
}

impl ZalsaLocal {
    #[cfg(feature = "persistence")]
    pub(crate) fn copy_query_ownership(
        &self,
        key: DatabaseKeyIndex,
    ) -> Option<Box<crate::ownership::MemoOwnership>> {
        self.with_query_stack(|stack| {
            stack
                .iter()
                .rev()
                .find(|frame| frame.database_key_index.erase() == key)
                .and_then(|frame| {
                    frame
                        .ownership
                        .as_ref()
                        .map(|ownership| ownership.copy_declaration())
                })
        })
    }
}

#[cfg(test)]
mod tests {
    /// A proof for a test that reads only what is held in the origin itself: the pools of a storage that no one else uses.
    fn reading() -> crate::reading::Reading<'static, TestDb> {
        static POOLS: std::sync::LazyLock<crate::reading::Pools<TestDb>> =
            std::sync::LazyLock::new(crate::reading::Pools::default);
        POOLS.reading()
    }

    type TestDb = crate::DatabaseImpl<crate::storage_layout::Empty>;

    use std::mem::size_of;

    use super::{
        DerivedOriginKind, OriginAndExtraLayout, OriginAndExtraTag, QueryEdgeLayout,
        QueryOriginKind, QueryOriginTag,
    };

    /// Every origin there can be is one value of the tag, which says back what it was made from, in the byte it always had: kind in
    /// `0b011`, wide edges `0b100`, extra data `0b1000`.
    #[test]
    fn an_origin_tag_says_back_what_it_was_made_from() {
        let mut seen = std::collections::BTreeSet::new();
        let derived = [
            (DerivedOriginKind::Derived, QueryOriginKind::Derived),
            (
                DerivedOriginKind::DerivedUntracked,
                QueryOriginKind::DerivedUntracked,
            ),
        ];
        for extra in [false, true] {
            let make = |origin| {
                if extra {
                    OriginAndExtraTag::with_extra(origin)
                } else {
                    OriginAndExtraTag::without_extra(origin)
                }
            };
            let assigned = make(QueryOriginTag::assigned());
            assert_eq!(
                assigned.origin().kind() as u8,
                QueryOriginKind::Assigned as u8
            );
            assert_eq!(
                assigned.origin().layout() as u8,
                QueryEdgeLayout::Packed as u8
            );
            assert_eq!(assigned.layout() as u8 != 0, extra);
            assert_eq!(assigned as u8, 0b01 | (u8::from(extra) << 3));
            assert!(seen.insert(assigned as u8));
            for (kind, said) in derived {
                for layout in [QueryEdgeLayout::Packed, QueryEdgeLayout::Wide] {
                    let tag = make(QueryOriginTag::derived(kind, layout));
                    assert_eq!(tag.origin().kind() as u8, said as u8);
                    assert_eq!(tag.origin().layout() as u8, layout as u8);
                    assert_eq!(
                        tag.layout() as u8,
                        if extra {
                            OriginAndExtraLayout::WithExtra as u8
                        } else {
                            OriginAndExtraLayout::WithoutExtra as u8
                        }
                    );
                    assert_eq!(
                        tag as u8,
                        said as u8 | layout as u8 | (u8::from(extra) << 3)
                    );
                    assert!(seen.insert(tag as u8));
                }
            }
        }
        assert_eq!(seen.len(), 10, "there are ten origins, each its own byte");
    }

    #[cfg(feature = "persistence")]
    use super::QueryEdgeKind;
    #[cfg(feature = "persistence")]
    use super::persistence::PersistentQueryOrigin;
    #[cfg(not(shuttle))]
    use super::{
        AssignedOriginAndExtra, QueryRevisionsExtra, QueryRevisionsExtraInner, SliceWithHeader,
    };
    use super::{OriginAndExtra, PackedQueryEdge, QueryEdge, QueryOriginRef};
    use crate::{DatabaseKeyIndex, Id, IngredientIndex};

    #[test]
    #[cfg(feature = "persistence")]
    fn revisions_without_accumulator_fields_still_restore() {
        crate::in_execution(|| {
            // The pre-codec format used positional MessagePack structs. Optional
            // accumulator fields must remain at the end of both nested structs.
            #[derive(serde::Serialize)]
            struct OldRevisions<'a> {
                changed_at: crate::Revision,
                durability: crate::Durability,
                origin: PersistentQueryOrigin,
                verified_final: bool,
                extra: (Option<()>, Vec<()>, &'a super::CycleHeads),
            }
            let old = OldRevisions {
                changed_at: crate::Revision::start(),
                durability: crate::Durability::LOW,
                origin: PersistentQueryOrigin::derived_untracked([]),
                verified_final: true,
                extra: (None, vec![], super::empty_cycle_heads()),
            };
            let bytes = rmp_serde::to_vec(&old).unwrap();
            let restored: super::DetachedRevisions<TestDb> = rmp_serde::from_slice(&bytes).unwrap();
            let pools = crate::reading::Pools::<TestDb>::default();
            let restored = restored.attach(&pools);
            assert!(restored.is_derived_untracked());
            assert_eq!(restored.changed_at, old.changed_at);
            #[cfg(feature = "accumulator")]
            {
                assert!(restored.accumulated(pools.reading()).is_none());
                assert!(restored.accumulated_inputs.load().is_empty());
            }
        });
    }

    #[cfg(feature = "persistence")]
    #[test]
    #[cfg(not(shuttle))]
    fn layer_invalidation_preserves_cycle_finality_and_vice_versa() {
        use std::sync::atomic::Ordering::Relaxed;

        let revisions = super::QueryRevisions::<TestDb>::empty();
        assert!(revisions.verified_final(Relaxed));
        assert!(!revisions.out_of_date(Relaxed));
        revisions.set_out_of_date(true, Relaxed);
        assert!(revisions.verified_final(Relaxed));
        assert!(revisions.out_of_date(Relaxed));
        revisions.set_verified_final(false, Relaxed);
        assert!(!revisions.verified_final(Relaxed));
        assert!(revisions.out_of_date(Relaxed));
        revisions.set_verified_final(true, Relaxed);
        revisions.set_out_of_date(false, Relaxed);
        assert!(revisions.verified_final(Relaxed));
        assert!(!revisions.out_of_date(Relaxed));
    }

    #[test]
    #[cfg(not(shuttle))]
    fn active_query_ignores_popped_frames() {
        let local = super::DbLocal::<TestDb>::new();
        let outer = local.push_query(function_key(1, 0, 0));
        let inner = local.push_query(function_key(2, 0, 0));
        assert_eq!(
            local.active_query().unwrap().0,
            inner.database_key_index.erase()
        );

        drop(inner);
        assert_eq!(
            local.active_query().unwrap().0,
            outer.database_key_index.erase()
        );
        drop(outer);
        assert!(local.active_query().is_none());
    }

    #[test]
    #[cfg(not(shuttle))]
    fn reentrant_stack_access_checks_both_borrows() {
        use std::panic::catch_unwind;

        let local = super::DbLocal::<TestDb>::new();
        let frame = local.push_query(function_key(1, 0, 0));
        let revision = crate::Revision::start();

        local.with_query_stack(|_| {
            assert!(catch_unwind(|| local.report_untracked_read(revision)).is_err());
        });
        local.with_query_stack_mut(|_| {
            assert!(catch_unwind(|| local.with_query_stack(|stack| stack.is_empty())).is_err());
            assert!(catch_unwind(|| local.report_untracked_read(revision)).is_err());
        });

        // Recording resumes on the original frame once its borrow is released.
        local.report_untracked_read(revision);
        assert!(
            frame
                .pop(Default::default(), reading().pools())
                .revisions
                .is_derived_untracked()
        );
    }

    #[test]
    fn query_origin_packs_edges_that_fit() {
        let input = QueryEdge::input(key(231, 10_842_122, 41));
        let other_input = QueryEdge::input(key(232, 10_842_123, 42));
        let origin =
            OriginAndExtra::<TestDb>::derived([input, other_input].into_iter(), Default::default());
        let QueryOriginRef::Derived(edges) = origin.origin(reading()) else {
            panic!("expected derived origin");
        };

        assert!(edges.is_packed());
        assert_eq!(edges.allocation_size(), 2 * size_of::<PackedQueryEdge>());
        assert_eq!(edges.iter().collect::<Vec<_>>(), vec![input, other_input]);
        assert_eq!(
            edges.iter().rev().collect::<Vec<_>>(),
            vec![other_input, input]
        );
        assert_eq!(
            origin.origin(reading()).inputs().collect::<Vec<_>>(),
            vec![input.key(), other_input.key()]
        );
        assert_eq!(
            origin.origin(reading()).outputs().collect::<Vec<_>>(),
            vec![]
        );
    }

    #[test]
    fn query_origin_spills_all_edges_if_it_contains_an_output() {
        let input = QueryEdge::input(key(231, 10_842_122, 41));
        let output = QueryEdge::output(key(232, 10_842_123, 42));
        let origin =
            OriginAndExtra::<TestDb>::derived([input, output].into_iter(), Default::default());
        let QueryOriginRef::Derived(edges) = origin.origin(reading()) else {
            panic!("expected derived origin");
        };

        assert!(!edges.is_packed());
        assert_eq!(edges.allocation_size(), 2 * size_of::<QueryEdge>());
        assert_eq!(edges.iter().collect::<Vec<_>>(), vec![input, output]);
        assert_eq!(
            origin.origin(reading()).inputs().collect::<Vec<_>>(),
            vec![input.key()]
        );
        assert_eq!(
            origin.origin(reading()).outputs().collect::<Vec<_>>(),
            vec![output.key()]
        );
    }

    /// The origin of `edges` as the pools of a storage make it, and what it reads back as: whether it is in a pool, the edges, and the
    /// outputs.
    fn pooled_origin(edges: &[QueryEdge]) -> (bool, Vec<QueryEdge>, Vec<DatabaseKeyIndex>) {
        let pools = crate::reading::Pools::<TestDb>::default();
        let mut lanes = crate::reading::Lanes::default();
        let origin =
            OriginAndExtra::<TestDb>::derived_in(edges.iter().copied(), false, &pools, &mut lanes);
        let reading = pools.reading();
        let in_pool = origin.tag.in_pool();
        let QueryOriginRef::Derived(read) = origin.origin(reading) else {
            panic!("expected derived origin");
        };
        let outputs = origin.origin(reading).outputs().collect();
        (in_pool, read.iter().collect(), outputs)
    }

    /// A pooled origin of `edges`, in pools that the caller keeps.
    fn pooled_in(
        pools: &crate::reading::Lists,
        lanes: &mut crate::reading::Lanes,
        edges: &[QueryEdge],
    ) -> OriginAndExtra<TestDb> {
        let origin =
            OriginAndExtra::<TestDb>::derived_in(edges.iter().copied(), false, pools, lanes);
        assert!(origin.tag.in_pool());
        origin
    }

    /// The slots lost since the test began. Each test is a process of its own under nextest, so nothing else counts.
    fn lost() -> usize {
        crate::lost_slots()
    }

    #[test]
    fn a_pooled_origin_that_is_dropped_is_a_lost_slot() {
        let pools = crate::reading::Pools::<TestDb>::default();
        let mut lanes = crate::reading::Lanes::default();
        let input = QueryEdge::input(key(231, 10_842_122, 41));
        let before = lost();
        drop(pooled_in(&pools, &mut lanes, &[input]));
        assert_eq!(lost() - before, 1);
    }

    #[test]
    fn a_pooled_origin_that_is_given_back_is_not_lost_and_is_given_once() {
        let pools = crate::reading::Pools::<TestDb>::default();
        let mut lanes = crate::reading::Lanes::default();
        let input = QueryEdge::input(key(231, 10_842_122, 41));
        let before = lost();
        let mut origin = pooled_in(&pools, &mut lanes, &[input, input]);
        origin.give_back(&pools);
        origin.give_back(&pools);
        assert!(!origin.tag.in_pool());
        let QueryOriginRef::Derived(edges) = origin.origin(pools.reading()) else {
            panic!("expected derived origin");
        };
        assert_eq!(edges.len(), 0);
        drop(origin);
        assert_eq!(lost() - before, 0);
    }

    #[test]
    fn a_slot_that_was_given_back_is_dealt_again() {
        let pools = crate::reading::Pools::<TestDb>::default();
        let mut lanes = crate::reading::Lanes::default();
        let input = QueryEdge::input(key(231, 10_842_122, 41));
        let mut first = pooled_in(&pools, &mut lanes, &[input]);
        let slot = first.metadata;
        first.give_back(&pools);
        // The slot went to the stack of the pool, and a lane that is out of slots takes what is there.
        lanes.release(&pools);
        let second = pooled_in(&pools, &mut lanes, &[input]);
        assert_eq!(second.metadata & 0x0FFF_FFFF, slot & 0x0FFF_FFFF);
        std::mem::forget(second);
    }

    /// Revisions of `origin`, with an extra whose `cycle_converged` is set if `extra` is.
    #[cfg(feature = "persistence")]
    fn revisions_of(origin: OriginAndExtra<TestDb>) -> super::QueryRevisions<TestDb> {
        super::QueryRevisions {
            changed_at: crate::Revision::start(),
            durability: crate::Durability::LOW,
            origin_and_extra: origin,
            #[cfg(feature = "accumulator")]
            accumulated_inputs: super::AtomicInputAccumulatedValues::new(
                crate::accumulator::accumulated_map::InputAccumulatedValues::Any,
            ),
            flags: crate::sync::atomic::AtomicU8::new(1),
        }
    }

    /// What revisions read back as: the edges, the extra data's flag, and what the scalars were.
    #[cfg(feature = "persistence")]
    fn read_revisions(
        revisions: &super::QueryRevisions<TestDb>,
        pools: &crate::reading::Pools<TestDb>,
    ) -> (Vec<QueryEdge>, bool, bool) {
        let edges = match revisions.origin_and_extra.origin(pools.reading()) {
            QueryOriginRef::Assigned(_) => Vec::new(),
            QueryOriginRef::Derived(edges) | QueryOriginRef::DerivedUntracked(edges) => {
                edges.iter().collect()
            }
        };
        let converged = revisions
            .origin_and_extra
            .extra(pools.reading())
            .is_some_and(|extra| extra.cycle_converged);
        (
            edges,
            converged,
            revisions.durability == crate::Durability::LOW,
        )
    }

    /// Revisions that are detached hold nothing of the pools, and attached again they read as they did: whether the edges were few, long,
    /// or none, and whether the extra data was there. Nothing of the pools is lost on the way.
    #[cfg(feature = "persistence")]
    #[test]
    fn revisions_that_are_detached_and_attached_again_read_as_they_did() {
        let input = QueryEdge::input(key(231, 10_842_122, 41));
        let output = QueryEdge::output(key(232, 10_842_123, 42));
        let before = lost();
        for (edges, with_extra) in [
            (vec![], false),
            (vec![], true),
            (vec![input, output], false),
            (vec![input, output], true),
            (vec![input; 20], false),
            (vec![input; 20], true),
        ] {
            let pools = crate::reading::Pools::<TestDb>::default();
            let mut lanes = crate::reading::Lanes::default();
            let mut origin = OriginAndExtra::<TestDb>::derived_in(
                edges.iter().copied(),
                false,
                &pools,
                &mut lanes,
            );
            if with_extra {
                let lane = std::cell::RefCell::new(crate::reading::ExtraLane::default());
                origin.put_extra(
                    converged_extra(),
                    crate::reading::Publishing {
                        pools: &pools,
                        lane: &lane,
                    },
                );
            }
            let revisions = revisions_of(origin);
            assert_eq!(
                read_revisions(&revisions, &pools),
                (edges.clone(), with_extra, true)
            );

            let detached = revisions.into_detached(&pools);
            // Everything is given back: a pool that holds nothing of it, read from nothing.
            let alone = crate::reading::Pools::<TestDb>::default();
            let mut attached = detached.attach(&alone);
            assert_eq!(read_revisions(&attached, &alone), (edges, with_extra, true));
            #[cfg(feature = "accumulator")]
            assert!(attached.accumulated_inputs.load().is_any());
            assert_eq!(attached.flags.load(std::sync::atomic::Ordering::Relaxed), 1);
            attached.give_back(&alone);
            drop(attached);
            lanes.release(&pools);
        }
        assert_eq!(lost() - before, 0);
    }

    /// An assigned origin keeps its key through the exchange, with or without extra data.
    #[cfg(feature = "persistence")]
    #[test]
    fn assigned_revisions_that_are_detached_and_attached_again_keep_their_key() {
        let assigning = key(231, 10_842_122, 41);
        for with_extra in [false, true] {
            let pools = crate::reading::Pools::<TestDb>::default();
            let mut origin = OriginAndExtra::<TestDb>::assigned(assigning);
            if with_extra {
                let lane = std::cell::RefCell::new(crate::reading::ExtraLane::default());
                origin.put_extra(
                    converged_extra(),
                    crate::reading::Publishing {
                        pools: &pools,
                        lane: &lane,
                    },
                );
            }
            let detached = revisions_of(origin).into_detached(&pools);
            let alone = crate::reading::Pools::<TestDb>::default();
            let mut attached = detached.attach(&alone);
            let QueryOriginRef::Assigned(key) = attached.origin_and_extra.origin(alone.reading())
            else {
                panic!("expected an assigned origin");
            };
            assert_eq!(key, assigning);
            assert_eq!(
                attached
                    .origin_and_extra
                    .extra(alone.reading())
                    .is_some_and(|extra| extra.cycle_converged),
                with_extra
            );
            attached.give_back(&alone);
        }
    }

    /// The extra data of revisions that have `converged` set, as a value.
    fn converged_extra() -> QueryRevisionsExtraInner<TestDb> {
        let mut extra = QueryRevisionsExtraInner::empty();
        extra.cycle_converged = true;
        extra
    }

    #[test]
    fn an_extra_put_on_a_pooled_origin_is_a_slot_of_the_pool_of_extras_and_both_are_given_back() {
        let pools = crate::reading::Pools::<TestDb>::default();
        let mut lanes = crate::reading::Lanes::default();
        let lane = std::cell::RefCell::new(crate::reading::ExtraLane::default());
        let input = QueryEdge::input(key(231, 10_842_122, 41));
        let before = lost();
        let mut origin = pooled_in(&pools, &mut lanes, &[input, input]);
        origin.put_extra(
            converged_extra(),
            crate::reading::Publishing {
                pools: &pools,
                lane: &lane,
            },
        );
        // The edges and the extra data are both in the pools: nothing of the origin is an allocation.
        assert!(origin.tag.in_pool());
        assert!(origin.tag.slot_extra());
        assert!(origin.extra(pools.reading()).unwrap().cycle_converged);
        let QueryOriginRef::Derived(edges) = origin.origin(pools.reading()) else {
            panic!("expected derived origin");
        };
        assert_eq!(edges.iter().collect::<Vec<_>>(), vec![input, input]);
        origin.give_back(&pools);
        drop(origin);
        assert_eq!(lost() - before, 0);
    }

    #[test]
    fn an_extra_put_on_an_origin_of_no_edges_is_a_slot_of_the_pool_of_extras() {
        let pools = crate::reading::Pools::<TestDb>::default();
        let lane = std::cell::RefCell::new(crate::reading::ExtraLane::default());
        let before = lost();
        let mut origin = OriginAndExtra::<TestDb>::derived(std::iter::empty(), Default::default());
        origin.put_extra(
            converged_extra(),
            crate::reading::Publishing {
                pools: &pools,
                lane: &lane,
            },
        );
        assert!(!origin.tag.in_pool());
        assert!(origin.tag.slot_extra());
        assert!(origin.extra(pools.reading()).unwrap().cycle_converged);
        assert_eq!(origin.origin(pools.reading()).edges().iter().count(), 0);
        origin.give_back(&pools);
        drop(origin);
        assert_eq!(lost() - before, 0);
    }

    #[test]
    fn an_extra_that_is_lost_with_its_origin_is_counted() {
        let pools = crate::reading::Pools::<TestDb>::default();
        let lane = std::cell::RefCell::new(crate::reading::ExtraLane::default());
        let before = lost();
        let mut origin = OriginAndExtra::<TestDb>::derived(std::iter::empty(), Default::default());
        origin.put_extra(
            converged_extra(),
            crate::reading::Publishing {
                pools: &pools,
                lane: &lane,
            },
        );
        drop(origin);
        assert_eq!(lost() - before, 1);
    }

    #[test]
    fn a_pooled_origin_reads_back_the_edges_it_was_made_of() {
        let input = QueryEdge::input(key(231, 10_842_122, 41));
        let (in_pool, read, outputs) = pooled_origin(&[input, input]);
        assert!(in_pool);
        assert_eq!(read, vec![input, input]);
        assert!(outputs.is_empty());
    }

    #[test]
    fn a_pooled_origin_with_an_output_keeps_it_an_output() {
        let input = QueryEdge::input(key(231, 10_842_122, 41));
        let output = QueryEdge::output(key(232, 10_842_123, 42));
        let (in_pool, read, outputs) = pooled_origin(&[input, output, input]);
        assert!(in_pool);
        assert_eq!(read, vec![input, output, input]);
        assert_eq!(outputs, vec![output.key()]);
    }

    #[test]
    fn a_pooled_origin_that_does_not_pack_moves_to_the_wide_pool_whole() {
        let narrow = QueryEdge::input(key(231, 10_842_122, 41));
        let wide = QueryEdge::input(key(232, 10_842_123, PackedQueryEdge::GENERATION_MASK + 1));
        let (in_pool, read, _) = pooled_origin(&[narrow, narrow, wide, narrow]);
        assert!(in_pool);
        assert_eq!(read, vec![narrow, narrow, wide, narrow]);
    }

    /// The origin tag is read from the low bits of the byte by a table: for every tag that an origin can have it is what the variant says.
    #[test]
    fn the_origin_tag_read_from_the_bits_is_the_one_of_every_variant() {
        use OriginAndExtraTag as T;
        for tag in [
            T::Assigned,
            T::AssignedExtra,
            T::Derived,
            T::DerivedExtra,
            T::DerivedWide,
            T::DerivedWideExtra,
            T::DerivedUntracked,
            T::DerivedUntrackedExtra,
            T::DerivedUntrackedWide,
            T::DerivedUntrackedWideExtra,
            T::DerivedPooled,
            T::DerivedWidePooled,
            T::DerivedUntrackedPooled,
            T::DerivedUntrackedWidePooled,
            T::DerivedLong,
            T::DerivedWideLong,
            T::DerivedUntrackedLong,
            T::DerivedUntrackedWideLong,
        ] {
            assert_eq!(tag.origin() as u8, tag.origin_by_variant() as u8);
            if tag.in_pool() {
                let origin = tag.origin();
                assert_eq!(tag.pooled_short(), !tag.long());
                assert_eq!(
                    tag.wide_bit(),
                    matches!(origin.layout(), QueryEdgeLayout::Wide)
                );
                assert_eq!(
                    tag.untracked_bit(),
                    matches!(origin.kind(), QueryOriginKind::DerivedUntracked)
                );
            }
        }
    }

    #[test]
    fn an_origin_of_more_edges_than_a_slot_holds_is_a_long_list_in_the_pools() {
        let input = QueryEdge::input(key(231, 10_842_122, 41));
        let edges = vec![input; crate::reading::LIST + 1];
        let pools = crate::reading::Pools::<TestDb>::default();
        let mut lanes = crate::reading::Lanes::default();
        let origin = pooled_in(&pools, &mut lanes, &edges);
        assert!(origin.tag.long());
        let QueryOriginRef::Derived(read) = origin.origin(pools.reading()) else {
            panic!("expected derived origin");
        };
        assert!(read.is_packed());
        assert_eq!(read.iter().collect::<Vec<_>>(), edges);
        std::mem::forget(origin);
    }

    #[test]
    fn a_long_list_that_does_not_pack_is_a_long_wide_list_with_every_edge_in_order() {
        let narrow = QueryEdge::input(key(231, 10_842_122, 41));
        let wide = QueryEdge::input(key(232, 10_842_123, PackedQueryEdge::GENERATION_MASK + 1));
        let output = QueryEdge::output(key(233, 10_842_124, 43));
        let mut edges = vec![narrow; 12];
        edges[7] = wide;
        edges[10] = output;
        let pools = crate::reading::Pools::<TestDb>::default();
        let mut lanes = crate::reading::Lanes::default();
        let origin = pooled_in(&pools, &mut lanes, &edges);
        assert!(origin.tag.long());
        let QueryOriginRef::Derived(read) = origin.origin(pools.reading()) else {
            panic!("expected derived origin");
        };
        assert!(!read.is_packed());
        assert_eq!(read.iter().collect::<Vec<_>>(), edges);
        assert_eq!(
            origin.origin(pools.reading()).outputs().collect::<Vec<_>>(),
            vec![output.key()]
        );
        std::mem::forget(origin);
    }

    /// A long list is a value that is dropped: it is buried when its origin gives it back, is not lost, and is dropped by the sweep, after
    /// which its slot is dealt again.
    #[test]
    fn a_long_list_that_is_given_back_is_buried_and_dropped_by_the_sweep() {
        let mut pools = crate::reading::Pools::<TestDb>::default();
        let mut lanes = crate::reading::Lanes::default();
        let input = QueryEdge::input(key(231, 10_842_122, 41));
        let edges = vec![input; 20];
        let before = lost();
        let mut origin = pooled_in(&pools, &mut lanes, &edges);
        let slot = origin.metadata;
        origin.give_back(&pools);
        assert!(!origin.tag.in_pool());
        drop(origin);
        assert_eq!(lost() - before, 0);
        pools.sweep();
        lanes.release(&pools);
        let again = pooled_in(&pools, &mut lanes, &edges);
        let dealt = again.metadata;
        assert_eq!(dealt, slot);
        std::mem::forget(again);
    }

    #[test]
    fn query_origin_packs_largest_supported_generation() {
        let input = QueryEdge::input(key(231, 10_842_122, PackedQueryEdge::GENERATION_MASK));
        let origin = OriginAndExtra::<TestDb>::derived([input].into_iter(), Default::default());
        let QueryOriginRef::Derived(edges) = origin.origin(reading()) else {
            panic!("expected derived origin");
        };

        assert!(edges.is_packed());
        assert_eq!(edges.iter().collect::<Vec<_>>(), vec![input]);
    }

    #[test]
    fn query_origin_spills_all_edges_if_generation_does_not_fit() {
        let packed = QueryEdge::input(key(231, 10_842_122, 41));
        let wide = QueryEdge::input(key(232, 10_842_123, PackedQueryEdge::GENERATION_MASK + 1));
        let origin =
            OriginAndExtra::<TestDb>::derived([packed, wide].into_iter(), Default::default());
        let QueryOriginRef::Derived(edges) = origin.origin(reading()) else {
            panic!("expected derived origin");
        };

        assert!(!edges.is_packed());
        assert_eq!(edges.allocation_size(), 2 * size_of::<QueryEdge>());
        assert_eq!(edges.iter().collect::<Vec<_>>(), vec![packed, wide]);
    }

    #[test]
    fn query_origin_spills_if_ingredient_does_not_fit() {
        let wide = QueryEdge::input(key(PackedQueryEdge::INGREDIENT_MASK + 1, 10_842_122, 41));
        let origin = OriginAndExtra::<TestDb>::derived([wide].into_iter(), Default::default());
        let QueryOriginRef::Derived(edges) = origin.origin(reading()) else {
            panic!("expected derived origin");
        };

        assert!(!edges.is_packed());
        assert_eq!(edges.iter().collect::<Vec<_>>(), vec![wide]);
    }

    #[cfg(all(not(feature = "persistence"), not(shuttle)))]
    #[test]
    fn clearing_edges_leaves_an_untracked_origin_of_no_edges() {
        let packed = QueryEdge::input(key(231, 10_842_122, 41));
        let wide = QueryEdge::input(key(PackedQueryEdge::INGREDIENT_MASK + 1, 10_842_123, 42));

        for edge in [packed, wide] {
            let mut origin = OriginAndExtra::<TestDb>::derived_untracked(
                [edge].into_iter(),
                QueryRevisionsExtra::default(),
            );

            origin.clear_edges(&crate::reading::Pools::<TestDb>::default());

            let QueryOriginRef::DerivedUntracked(edges) = origin.origin(reading()) else {
                panic!("expected untracked derived origin");
            };
            assert!(edges.is_packed());
            assert!(edges.iter().next().is_none());
        }
    }

    #[cfg(not(shuttle))]
    #[test]
    fn stored_derived_origin_inlines_extra_before_packed_edges() {
        let input = QueryEdge::input(key(231, 10_842_122, 41));
        let other_input = QueryEdge::input(key(232, 10_842_123, 42));
        let mut origin =
            OriginAndExtra::<TestDb>::derived([input, other_input].into_iter(), Default::default());

        origin.with_heap_extra(converged_extra(), reading());

        assert_eq!(
            origin.allocation_size(reading()),
            SliceWithHeader::<QueryRevisionsExtraInner<TestDb>, PackedQueryEdge>::layout(2)
                .0
                .size()
        );
        assert!(origin.extra(reading()).unwrap().cycle_converged);
        assert_eq!(
            origin.origin(reading()).edges().iter().collect::<Vec<_>>(),
            vec![input, other_input]
        );
    }

    #[cfg(not(shuttle))]
    #[test]
    fn stored_derived_origin_builds_directly_with_extra() {
        let input = QueryEdge::input(key(231, 10_842_122, 41));
        let mut extra = QueryRevisionsExtraInner::empty();
        extra.cycle_converged = true;

        let origin = OriginAndExtra::<TestDb>::derived(
            [input].into_iter(),
            QueryRevisionsExtra(Some(extra)),
        );

        assert!(origin.extra(reading()).unwrap().cycle_converged);
        assert_eq!(
            origin.origin(reading()).edges().iter().collect::<Vec<_>>(),
            vec![input]
        );
        assert_eq!(
            origin.allocation_size(reading()),
            SliceWithHeader::<QueryRevisionsExtraInner<TestDb>, PackedQueryEdge>::layout(1)
                .0
                .size()
        );
    }

    #[cfg(not(shuttle))]
    #[test]
    fn stored_wide_origin_builds_directly_with_extra() {
        let input = QueryEdge::input(key(PackedQueryEdge::INGREDIENT_MASK + 1, 10_842_122, 41));
        let origin = OriginAndExtra::<TestDb>::derived(
            [input].into_iter(),
            QueryRevisionsExtra(Some(QueryRevisionsExtraInner::empty())),
        );

        assert_eq!(
            origin.origin(reading()).edges().iter().collect::<Vec<_>>(),
            vec![input]
        );
        assert_eq!(
            origin.allocation_size(reading()),
            SliceWithHeader::<QueryRevisionsExtraInner<TestDb>, QueryEdge>::layout(1)
                .0
                .size()
        );
    }

    #[cfg(not(shuttle))]
    #[test]
    fn assigned_origin_with_extra_keeps_the_key() {
        let key = key(231, 10_842_122, 41);
        let mut origin = OriginAndExtra::<TestDb>::assigned(key);
        origin.with_heap_extra(converged_extra(), reading());

        assert_eq!(
            origin.allocation_size(reading()),
            size_of::<AssignedOriginAndExtra<TestDb>>()
        );
        assert!(origin.extra(reading()).unwrap().cycle_converged);
        let QueryOriginRef::Assigned(stored_key) = origin.origin(reading()) else {
            panic!("expected assigned origin");
        };
        assert_eq!(stored_key, key);
    }

    #[cfg(feature = "persistence")]
    #[test]
    fn query_origin_serde_round_trip_preserves_edges() {
        let input = QueryEdge::input(key(231, 10_842_122, 41));
        let output = QueryEdge::output(key(232, 10_842_123, PackedQueryEdge::GENERATION_MASK + 1));
        let origin = PersistentQueryOrigin::derived_untracked([input, output]);
        let serialized = serde_json::to_string(&origin).unwrap();
        let deserialized_origin: PersistentQueryOrigin = serde_json::from_str(&serialized).unwrap();
        let QueryOriginRef::DerivedUntracked(edges) = deserialized_origin.as_ref() else {
            panic!("expected untracked derived origin");
        };

        assert!(!edges.is_packed());
        assert_eq!(edges.iter().collect::<Vec<_>>(), vec![input, output]);
        assert_eq!(
            edges.iter().map(QueryEdge::kind).collect::<Vec<_>>(),
            vec![QueryEdgeKind::Input, QueryEdgeKind::Output]
        );
    }

    #[cfg(feature = "persistence")]
    #[test]
    fn a_saved_origin_is_written_as_a_number_and_read_as_a_number_or_a_name() {
        let origin = PersistentQueryOrigin::shared_derived(vec![7], Box::new([]));

        let bytes = rmp_serde::to_vec(&origin).unwrap();
        assert_eq!(
            bytes[..2],
            [0x81, 3],
            "a map of one: the number of the variant"
        );

        let named = rmp_serde::to_vec(&serde_json::json!({ "SharedDerived": [[7], []] })).unwrap();
        assert!(named.len() > bytes.len() + 10);
        for from in [&bytes, &named] {
            let read: PersistentQueryOrigin = rmp_serde::from_slice(from).unwrap();
            assert_eq!(format!("{read:?}"), format!("{origin:?}"));
        }

        let json = serde_json::to_string(&origin).unwrap();
        assert!(
            json.contains("SharedDerived"),
            "people read the name: {json}"
        );
    }

    #[cfg(feature = "persistence")]
    #[test]
    fn edges_and_set_numbers_are_saved_as_the_bytes_they_take_and_come_back() {
        crate::in_execution(|| {
            let edges: Vec<QueryEdge> = (0..40)
                .map(|n| {
                    let key = key(200 + n % 7, 1_000 + n * 97, 0);
                    if n % 5 == 0 {
                        QueryEdge::output(key)
                    } else {
                        QueryEdge::input(key)
                    }
                })
                .collect();
            // Numbers that go up by one, jump back and forth, and are as large as a table of sets is.
            let sets = vec![1962, 1963, 2, 1964, 1965, 60, 63, 64, 1813, 1814, 4_000_000];
            let origin = PersistentQueryOrigin::shared_derived(sets, edges.into_iter().collect());

            let bytes = rmp_serde::to_vec(&origin).unwrap();
            assert!(
                bytes.len() < 40 * 6 + 11 * 2 + 16,
                "{} bytes for 40 edges and 11 sets",
                bytes.len()
            );
            let read: PersistentQueryOrigin = rmp_serde::from_slice(&bytes).unwrap();
            assert_eq!(format!("{read:?}"), format!("{origin:?}"));

            // What people read is the lists, as it was.
            let json = serde_json::to_string(&origin).unwrap();
            let read: PersistentQueryOrigin = serde_json::from_str(&json).unwrap();
            assert_eq!(format!("{read:?}"), format!("{origin:?}"));
        });
    }

    #[cfg(feature = "persistence")]
    #[test]
    fn a_list_of_none_is_the_empty_list_and_damaged_numbers_are_refused() {
        let origin = PersistentQueryOrigin::shared_derived(Vec::new(), Box::new([]));
        // A map of one entry, the number of the variant, and two lists of none: a byte each.
        assert_eq!(
            rmp_serde::to_vec(&origin).unwrap(),
            [0x81, 3, 0x92, 0x90, 0x90]
        );

        // Of a few small numbers, the list is smaller than bytes, and is what is written.
        let few = PersistentQueryOrigin::shared_derived(vec![1, 2, 130], Box::new([]));
        assert_eq!(
            rmp_serde::to_vec(&few).unwrap(),
            [0x81, 3, 0x92, 0x93, 1, 2, 0xcc, 130, 0x90]
        );

        // The edges end in the middle of one: its key is there and its ingredient is not.
        let cut = [0x81, 2, 0xc4, 1, 0x05];
        assert!(rmp_serde::from_slice::<PersistentQueryOrigin>(&cut).is_err());
        // A set number that is below nought.
        let below = [0x81, 3, 0x92, 0xc4, 1, 0x01, 0x90];
        assert!(rmp_serde::from_slice::<PersistentQueryOrigin>(&below).is_err());
        // A key that is nought is no key.
        let nought = [0x81, 2, 0xc4, 2, 0x00, 0x00];
        assert!(rmp_serde::from_slice::<PersistentQueryOrigin>(&nought).is_err());
    }

    #[cfg(not(shuttle))]
    fn function_key(
        ingredient: u32,
        index: u32,
        generation: u32,
    ) -> DatabaseKeyIndex<crate::zalsa::Function> {
        let id = Id::clamped(index).with_generation(generation);

        DatabaseKeyIndex::of_function(
            IngredientIndex::of_function_made_with(IngredientIndex::new(ingredient)),
            id.of_kind(),
        )
    }

    fn key(ingredient: u32, index: u32, generation: u32) -> DatabaseKeyIndex {
        let id = Id::clamped(index).with_generation(generation);

        DatabaseKeyIndex::new(IngredientIndex::new(ingredient), id)
    }

    // A probe, not a test: the instructions to turn the edges of a finished query into its origin, by how they are fed in. Run
    // under callgrind with `--toggle-collect='*timed_*'`, one variant to a run: `EDGE_VARIANT=drain EDGE_COUNT=16`.
    #[inline(never)]
    fn timed_drain(edges: &mut Vec<QueryEdge>) {
        let origin = OriginAndExtra::<TestDb>::derived(edges.drain(..), Default::default());
        std::hint::black_box(&origin);
    }

    #[inline(never)]
    fn timed_slice(edges: &mut Vec<QueryEdge>) {
        let origin = OriginAndExtra::<TestDb>::derived(edges.iter().copied(), Default::default());
        std::hint::black_box(&origin);
        edges.clear();
    }

    #[test]
    #[ignore = "a probe for callgrind, see the comment on timed_drain"]
    fn probe_edge_packing() {
        let variant = std::env::var("EDGE_VARIANT").unwrap_or_default();
        let count: u32 = std::env::var("EDGE_COUNT").map_or(16, |n| n.parse().unwrap());
        let mut edges = Vec::new();
        for _ in 0..1000 {
            edges.extend((0..count).map(|i| QueryEdge::input(key(231, 10_842_122 + i, 41))));
            match variant.as_str() {
                "drain" => timed_drain(&mut edges),
                "slice" => timed_slice(&mut edges),
                other => panic!("no variant {other}"),
            }
        }
    }
}
