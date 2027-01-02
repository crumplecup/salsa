use crate::Database;
use crate::wishing_tree::Cell;
use std::cell::RefCell;
use std::fmt;
use std::fmt::Formatter;
use std::marker::PhantomData;
use std::num::NonZeroU32;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use rustc_hash::FxHashMap;
use thin_vec::ThinVec;

#[cfg(feature = "accumulator")]
use crate::accumulator::{
    Accumulator,
    accumulated_map::{AccumulatedMap, AtomicInputAccumulatedValues, InputAccumulatedValues},
};
#[cfg(feature = "persistence")]
use crate::active_query::Scope;
use crate::active_query::{ActiveQuery, CompletedQuery, DetachedInputOutputs, Frame, Link, Spare};
use crate::cycle::{CycleHeads, HeadKey, IterationStamp};
use crate::durability::Durability;
use crate::key::DatabaseKeyIndex;
use crate::runtime::Stamp;
use crate::table::column::StructColumns;
use crate::table::{PageWriter, Slot, Table};
use crate::tracked_struct::{Identity, IdentityMap};
use crate::zalsa::{IngredientIndex, Zalsa};
use crate::{Id, Revision};

/// State that is specific to a single execution thread.
///
/// Internally, this type uses ref-cells.
///
/// **Note also that all mutations to the database handle (and hence
/// to the local-state) must be undone during unwinding.**
pub struct ZalsaLocal {
    /// Why a read last gave no value. It is written only where one does, which is cold.
    why: Option<crate::Failed>,

    /// The queries that this handle has claimed. Empty between reads.
    claims: crate::function::HandleClaims,

    /// Whether that read has learnt anything about its cycles, which all but none ever do.
    taught: bool,

    /// What it has learnt: for each pair, the second is to be entered before the first.
    lessons: Vec<(crate::cycle::FunctionKey, crate::cycle::FunctionKey)>,

    /// That it has just learnt something, and can go back to the start.
    learnt: Option<Learnt>,

    /// Stores the most recent page for a given ingredient.
    /// It is the state's own, so that writing it does not contend.
    ///
    /// What it holds is the right to write a page, which no other thread has.
    most_recent_pages: FxHashMap<IngredientIndex, PageWriter>,

    /// The token of the handle that the session runs on, which is the session's from the moment it is lent.
    cancelled: CancellationToken,

    /// The slots of the pools of edges that this thread has been dealt.
    lanes: crate::reading::Lanes,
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

    pub(crate) fn reset(&self) {
        self.0.store(0, Ordering::Relaxed);
    }
}

/// That a read has learnt something new about a cycle: what going back to the start takes, so that it cannot be done for ever.
#[derive(Clone, Copy)]
pub(crate) struct Learnt(());

impl ZalsaLocal {
    /// Keeps that a pool of the storage had no slot to give, and says that the read gives no value: what was computed has nowhere to be
    /// kept.
    #[cold]
    pub(crate) fn exhausted(&mut self, full: crate::wishing_tree::Full) -> crate::Stopped {
        self.why = Some(crate::Failed::from(full));
        crate::Stopped::new()
    }

    pub(crate) fn new() -> Self {
        ZalsaLocal {
            why: None,
            claims: crate::function::HandleClaims::default(),
            taught: false,
            lessons: Vec::new(),
            learnt: None,
            most_recent_pages: FxHashMap::default(),
            cancelled: CancellationToken::default(),
            lanes: crate::reading::Lanes::default(),
        }
    }

    /// Allocate a new id in `table` for the given ingredient
    /// storing `value`. Remembers the most recent page from this
    /// thread and attempts to reuse it.
    pub(crate) fn allocate<'db, T: Slot, Db: Database>(
        &mut self,
        zalsa: &'db Zalsa<Db>,
        ingredient: IngredientIndex,
        columns: &StructColumns,
        pages: &'db crate::table::owned::OwnedPages<T>,
        mut value: impl FnOnce(Id<crate::table::column::One<T>>) -> T,
    ) -> (Id<crate::table::column::One<T>>, &'db T) {
        // Fast-path, we already have an unfilled page available.
        if let Some(writer) = self.most_recent_pages.get_mut(&ingredient) {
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
        &mut self,
        zalsa: &'db Zalsa<Db>,
        ingredient: IngredientIndex,
        columns: &StructColumns,
        pages: &'db crate::table::owned::OwnedPages<T>,
        mut value: impl FnOnce(Id<crate::table::column::One<T>>) -> T,
    ) -> (Id<crate::table::column::One<T>>, &'db T) {
        // Find the most recent page, pushing a page if needed
        let writer = self.most_recent_pages.entry(ingredient).or_insert_with(|| {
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

    #[inline]
    pub(crate) fn is_taught(&self) -> bool {
        self.taught
    }

    /// The same read sets out again, knowing what it has learnt. Only having learnt something is a reason to.
    pub(crate) fn begin_again(&self, _learnt: Learnt) {}

    /// The queries to be entered before `key`.
    pub(crate) fn enter_before(
        &self,
        key: crate::cycle::FunctionKey,
    ) -> Vec<crate::cycle::FunctionKey> {
        self.lessons
            .iter()
            .filter(|(closing, _)| *closing == key)
            .map(|&(_, head)| head)
            .collect()
    }

    /// The claims of this handle, to be looked at.
    #[inline]
    pub(crate) fn claims(&self) -> &crate::function::HandleClaims {
        &self.claims
    }

    /// Why this handle was last stopped.
    pub(crate) fn why(&self) -> Option<crate::Failed> {
        self.why.clone()
    }

    #[inline]
    pub fn should_trigger_local_cancellation(&self) -> bool {
        self.cancelled.should_trigger_local_cancellation()
    }

    #[inline]
    pub(crate) fn set_cancellation_disabled(&self, was_disabled: bool) -> bool {
        self.cancelled.set_cancellation_disabled(was_disabled)
    }
}

/// The thread's state for one database: what does not depend on the database ([`ZalsaLocal`], which it derefs to), the slots of the pools
/// of extras that it has been dealt, and the frames that were used before, which are used again.
pub struct DbLocal<Db: crate::storage_layout::HasJars> {
    core: ZalsaLocal,
    /// The slots of the pools of extras that this thread has been dealt (the pools of extras are of the database, so the lanes are).
    extra_lanes: crate::reading::ExtraLanes<Db>,
    /// The slots of the pools of the ingredients (the memos of each query) that this thread has been dealt: the lane of each ingredient,
    /// in the shape of the jars, so that which one is a constant of the type and is not looked up.
    pub(crate) ingredient_lanes: IngredientLanes<Db>,
    /// The frames of queries that have finished, clean, so that a query starts on allocations that are there.
    spare: Vec<Spare<Db>>,
    /// The scopes that do not record, where no query runs.
    #[cfg(feature = "persistence")]
    outside: Scope,
    /// What the queries started by the one that runs have taken so far, for the one that says how long it took.
    children: Children,
    /// Where the tracked function that is being called was called from: said by the call (`Session::note_site`) and read by the fetch it makes,
    /// so that a hit is counted for the place.
    #[cfg(feature = "statistics")]
    called_from: Option<&'static std::panic::Location<'static>>,
    /// What cancellation was raised in the sessions that this state has run.
    pub(crate) raised: crate::cancelled::Raised,
    /// What the sessions that this state has run counted: plain numbers, as the state is exclusive to one of them at a time.
    pub(crate) statistics: crate::statistics::Statistics,
    /// What this handle has found of the restored sets in the epoch that it is in (see [`crate::flatten::SetVerdicts`]).
    #[cfg(feature = "persistence")]
    set_verdicts: crate::flatten::SetVerdicts,
    /// The sets that flattening the dependencies of a cycle's head is done in, kept for the next one: allocating and growing them again each time was
    /// found to cost.
    flatten: FlattenScratch,
    _db: PhantomData<fn() -> Db>,
}

/// The sets that the dependencies of a cycle's head are flattened in: what it has flattened to, and the queries it has looked at. They are empty when they
/// are given and when they are given back.
#[derive(Default)]
pub(crate) struct FlattenScratch {
    pub(crate) flattened: crate::hash::FxIndexSet<QueryEdge>,
    pub(crate) seen: crate::hash::FxHashSet<DatabaseKeyIndex>,
}

/// What the queries started by the one that runs have taken so far: the time they ran, the time the thread was running for them (which is not what they
/// waited for), and how many ran. The query that is timed takes what its parent had, starts from nothing, and gives its parent what the parent had and its own
/// total when it ends, so the queries below a query add up to it and not to each other.
#[derive(Clone, Copy, Default)]
pub(crate) struct Children {
    pub(crate) nanos: u64,
    pub(crate) cpu_nanos: u64,
    pub(crate) run: u64,
}

/// What a running query is given of the thread's state, and the round it runs under: the `DbLocal` of the database handle, borrowed for
/// as long as the query runs, and the memos that a cycle's iteration has made and not settled, which the query that iterates owns
/// and lends to what runs under it.
///
/// The two lifetimes are the two things it is given: `'s` is for as long as the state is lent to this one, which what it calls is lent it
/// again for less, and `'r` is for as long as what it reads is its own, which is the frame's, and the round's if it runs under one, and
/// is not shortened by calling. What is read is bound to `'r`, and so is not given up when the state is lent on.
///
/// It is also the right to write the frame of the query that runs, which is exclusive like the rest, and to look at the frames below it:
/// the guard of a frame owns it, and lends it to what its query runs; the frames of the queries that asked for it are lent as a chain
/// that is shared, so that they are looked at (a backtrace, the path of a cycle) and not written. Where no query runs there is no frame,
/// and what is read there is not recorded.
pub struct Local<'s, 'r, Db: crate::storage_layout::HasJars, S, W, T: Top<Db>> {
    local: &'s mut DbLocal<Db>,
    /// What is held of the frame on top. Whatever it is, it is a reference or nothing, so it has nothing to drop, which the type says, and a
    /// lent top does not keep the borrow it was lent from until the end of the scope that it is in.
    top: std::mem::ManuallyDrop<T>,
    below: Option<&'s Link<'s, Db>>,
    /// What the running query stands as to the round it runs under: its own, if it recovers, or the head's that it runs beneath.
    round: S,
    /// What a verification with this does with what it cannot tell without running a query: see [`Walks`].
    walk: PhantomData<fn() -> W>,
    /// The task that this is the right to run of: what the claims that it takes are held under.
    task: crate::task::Task,
    _round: PhantomData<&'r ()>,
}

/// What a [`Local`] holds of the frame on top: the frame itself, for a query that runs, and nothing for a session that is opened from outside every
/// query. The type says which, so what needs the frame has it and what is read where no query runs is not looked for.
#[doc(hidden)]
pub trait Top<Db: crate::storage_layout::HasJars>: Sized {
    /// What is held, lent for less.
    type Lent<'a>: Top<Db>
    where
        Self: 'a;

    /// What `some` says of the frame, where one is held, and `none` where none is: the type chooses, so what is recorded in the frame of
    /// the running query is written once, and where no query runs it is not built. Nothing is looked at to decide.
    fn with<'a, R>(&'a self, none: R, some: impl FnOnce(&'a Frame<Db>) -> R) -> R
    where
        Db: 'a;

    /// [`Self::with`], for what writes the frame.
    fn with_mut<'a, R>(&'a mut self, none: R, some: impl FnOnce(&'a mut Frame<Db>) -> R) -> R
    where
        Db: 'a;

    /// The frame that is held, as the innermost of the queries that run: none where none runs.
    fn frames<'a>(&'a self) -> impl Iterator<Item = &'a Frame<Db>>
    where
        Db: 'a;

    /// What is held, lent for as long as this is borrowed.
    fn lend(&mut self) -> Self::Lent<'_>;
}

impl<'s, 'r, Db: Database, S, W> Local<'s, 'r, Db, S, W, &'s mut Frame<Db>> {
    /// What the running query has seen so far: its stamp, with the frame's own reach. There is a frame, so there is nothing to check.
    #[inline]
    pub(crate) fn running_context(
        &self,
        running: DatabaseKeyIndex,
    ) -> (DatabaseKeyIndex, Stamp, crate::round::Reach<Db>) {
        (
            running,
            self.top.query.stamp(),
            self.top.waiting.reach.clone(),
        )
    }

    /// Adds a value to what the running query has accumulated: there is a frame, so there is no query to look for, and no case where there is none.
    #[cfg(feature = "accumulator")]
    #[inline]
    pub(crate) fn accumulate<A: Accumulator>(&mut self, value: A)
    where
        Db: crate::zalsa::StoresJar<crate::accumulator::JarImpl<A>>,
    {
        self.top.waiting.accumulated.accumulate(value);
    }

    /// Temporarily borrow the tracked identities of the running query, with its stamp.
    #[inline]
    pub(crate) fn with_tracked_struct_ids<R>(
        &mut self,
        f: impl FnOnce(&mut IdentityMap, DatabaseKeyIndex) -> R,
    ) -> (Stamp, R) {
        let query = &mut self.top.query;
        let key = query.database_key_index.erase();
        let value = f(query.tracked_struct_ids_mut(), key);
        (query.stamp(), value)
    }
}

/// No query runs: there is no frame, and what is read is not recorded.
impl<Db: crate::storage_layout::HasJars> Top<Db> for () {
    type Lent<'a> = ();

    #[inline(always)]
    fn with<'a, R>(&'a self, none: R, _some: impl FnOnce(&'a Frame<Db>) -> R) -> R
    where
        Db: 'a,
    {
        none
    }

    #[inline(always)]
    fn with_mut<'a, R>(&'a mut self, none: R, _some: impl FnOnce(&'a mut Frame<Db>) -> R) -> R
    where
        Db: 'a,
    {
        none
    }

    #[inline(always)]
    fn frames<'a>(&'a self) -> impl Iterator<Item = &'a Frame<Db>>
    where
        Db: 'a,
    {
        std::iter::empty()
    }

    #[inline(always)]
    fn lend(&mut self) -> Self::Lent<'_> {}
}

/// A query runs: the frame is held, and what is read is recorded in it.
impl<Db: crate::storage_layout::HasJars> Top<Db> for &mut Frame<Db> {
    type Lent<'a>
        = &'a mut Frame<Db>
    where
        Self: 'a;

    #[inline(always)]
    fn with<'a, R>(&'a self, _none: R, some: impl FnOnce(&'a Frame<Db>) -> R) -> R
    where
        Db: 'a,
    {
        some(&**self)
    }

    #[inline(always)]
    fn with_mut<'a, R>(&'a mut self, _none: R, some: impl FnOnce(&'a mut Frame<Db>) -> R) -> R
    where
        Db: 'a,
    {
        some(&mut **self)
    }

    #[inline(always)]
    fn frames<'a>(&'a self) -> impl Iterator<Item = &'a Frame<Db>>
    where
        Db: 'a,
    {
        std::iter::once(&**self)
    }

    #[inline(always)]
    fn lend(&mut self) -> Self::Lent<'_> {
        &mut **self
    }
}

/// What a verification does with a memo that it could only show current by running a query, as the type of the [`Local`] that verifies: the
/// query is run ([`Runs`]), or the memo is taken as changed and left as it is ([`Reads`]). A `Local` of one walk is made into one of the other
/// only by an exchange: a walk that runs can be lent to read (`reborrow_reading`), and a walk that reads has no way back, so what runs a
/// query takes a `Local` that [`Runs`] and the compiler says where a walk that reads could reach it.
pub trait Walks: walks_sealed::Sealed + Sized + 'static {
    /// Whether a verification of this walk runs queries: what a report of it says, and nothing that decides is read from it (what runs is
    /// given the right to by the walk's own exchange).
    const RUNS_QUERIES: bool;

    /// The exchange that lets a verification that holds a claim go on to run the query: a walk that runs gives the claim back as one that
    /// runs, and a walk that reads has none to give, so what runs a query takes a claim of a walk that [`Runs`] and a walk that reads cannot reach
    /// it.
    #[doc(hidden)]
    fn running_claim<
        's,
        'db,
        C: crate::function::Configuration,
        T: crate::zalsa_local::Top<C::DbView>,
    >(
        claim: crate::function::Claim<'s, 'db, C, Self, T>,
    ) -> Option<crate::function::Claim<'s, 'db, C, Runs, T>>;

    /// The same exchange, for the state that a walk holds.
    #[doc(hidden)]
    fn running<'s, 'r, Db: Database, T: crate::zalsa_local::Top<Db>>(
        local: Walking<'s, 'r, Db, Self, T>,
    ) -> Option<Walking<'s, 'r, Db, Runs, T>>;
}

mod walks_sealed {
    pub trait Sealed {}
}

/// What can only be told by running a query is told by running it.
pub struct Runs;

/// What can only be told by running a query is changed: a walk of restored memos, which a save or a comparison makes, calculates nothing.
pub struct Reads;

/// The right to run that asks for queries beneath the round it is given, with what it holds of the frame on top.
pub type Asking<'s, 'r, Db, T> = Local<'s, 'r, Db, crate::round::Beneath<'r, Db>, Runs, T>;

/// The right to run of a query that is running: it holds the frame that the query runs in, lent for as long as the state is, so what is made
/// or recorded in the running query is not looked for.
pub type Framed<'s, 'r, Db> =
    Local<'s, 'r, Db, crate::round::Beneath<'r, Db>, Runs, &'s mut Frame<Db>>;

/// The right to run on which a verification may run a query, or take what it would run as changed, as `W` says.
pub type Walking<'s, 'r, Db, W, T> = Local<'s, 'r, Db, crate::round::Beneath<'r, Db>, W, T>;

/// The right to verify, running no query.
#[cfg(feature = "persistence")]
pub(crate) type Survey<'s, 'r, Db> = Walking<'s, 'r, Db, Reads, ()>;

impl walks_sealed::Sealed for Runs {}
impl Walks for Runs {
    const RUNS_QUERIES: bool = true;

    #[inline(always)]
    fn running_claim<
        's,
        'db,
        C: crate::function::Configuration,
        T: crate::zalsa_local::Top<C::DbView>,
    >(
        claim: crate::function::Claim<'s, 'db, C, Self, T>,
    ) -> Option<crate::function::Claim<'s, 'db, C, Runs, T>> {
        Some(claim)
    }

    #[inline(always)]
    fn running<'s, 'r, Db: Database, T: crate::zalsa_local::Top<Db>>(
        local: Walking<'s, 'r, Db, Self, T>,
    ) -> Option<Walking<'s, 'r, Db, Runs, T>> {
        Some(local)
    }
}

impl walks_sealed::Sealed for Reads {}
impl Walks for Reads {
    const RUNS_QUERIES: bool = false;

    #[inline(always)]
    fn running_claim<
        's,
        'db,
        C: crate::function::Configuration,
        T: crate::zalsa_local::Top<C::DbView>,
    >(
        _claim: crate::function::Claim<'s, 'db, C, Self, T>,
    ) -> Option<crate::function::Claim<'s, 'db, C, Runs, T>> {
        None
    }

    #[inline(always)]
    fn running<'s, 'r, Db: Database, T: crate::zalsa_local::Top<Db>>(
        _local: Walking<'s, 'r, Db, Self, T>,
    ) -> Option<Walking<'s, 'r, Db, Runs, T>> {
        None
    }
}

impl<'s, 'r, Db: Database> Local<'s, 'r, Db, crate::round::Beneath<'r, Db>, Runs, ()> {
    /// The state of a database handle, outside every round and every query: what is read with it is not recorded.
    #[inline(always)]
    pub(crate) fn of(local: &'s mut DbLocal<Db>, task: crate::task::Task) -> Self {
        Self {
            local,
            top: std::mem::ManuallyDrop::new(()),
            below: None,
            round: crate::round::Beneath::outside(),
            walk: PhantomData,
            task,
            _round: PhantomData,
        }
    }
}

impl<'s, 'r, Db: Database, S: crate::round::Standing<'r, Db>, W: Walks, T: Top<Db>>
    Local<'s, 'r, Db, S, W, T>
{
    /// The claims of this handle, to be changed: they are the handle's alone, and only what runs on it changes them.
    #[inline]
    pub(crate) fn claims_mut(&mut self) -> &mut crate::function::HandleClaims {
        &mut self.local.core.claims
    }

    /// What publishes revisions into the pools of `zalsa`, with the slots that this thread has been dealt: lent for as long as it is held,
    /// since the slots are the thread's alone.
    #[inline(always)]
    pub(crate) fn publishing<'a>(
        &'a mut self,
        zalsa: &'a crate::zalsa::Zalsa<Db>,
    ) -> crate::reading::Publishing<'a, Db> {
        crate::reading::Publishing {
            pools: &zalsa.store.pools,
            lanes: &mut self.local.extra_lanes,
        }
    }

    /// A read from outside every query sets out to compute: what an earlier one left that is not final is nobody's.
    #[inline]
    pub(crate) fn begin_attempt(&mut self) {
        if std::mem::take(&mut self.local.taught) {
            self.local.lessons.clear();
            self.local.learnt = None;
        }
    }

    /// A cycle closed on `closing`, which cannot start, and `head` on the path to here can: it is to be entered first. Nothing is
    /// learnt if that was known already, and going back would find the same.
    pub(crate) fn learn(
        &mut self,
        closing: crate::cycle::FunctionKey,
        head: crate::cycle::FunctionKey,
    ) {
        if !self.local.lessons.contains(&(closing, head)) {
            self.local.lessons.push((closing, head));
            self.local.taught = true;
            self.local.learnt = Some(Learnt(()));
        }
    }

    pub(crate) fn take_learnt(&mut self) -> Option<Learnt> {
        self.local.learnt.take()
    }

    /// Keeps why a read gives no value, and says that it does not. A walk that only verifies, and meets the same, has given no
    /// query anything: the frame is marked by the read ([`DbLocal::mark_stopped`]).
    #[cold]
    pub(crate) fn refused(&mut self, failed: crate::Failed) -> crate::Stopped {
        // A session that a read was cancelled in is given back as cancelled, whatever its job makes of it.
        if let crate::Reason::Cancelled(cancelled) = failed.reason() {
            self.local.raised.note(*cancelled);
        }
        self.local.why = Some(failed);
        crate::Stopped::new()
    }

    /// Says where the tracked function that is being called was called from: the hits of the fetch it makes are counted for that place.
    #[cfg(feature = "statistics")]
    #[inline(always)]
    pub(crate) fn note_site(&mut self, at: &'static std::panic::Location<'static>) {
        self.local.called_from = Some(at);
    }

    /// Where the tracked function that is being called said it was called from.
    #[cfg(feature = "statistics")]
    #[inline(always)]
    pub(crate) fn called_from(&self) -> Option<&'static std::panic::Location<'static>> {
        self.local.called_from
    }

    /// What this handle has found of the restored sets in the epoch `epoch` of the storage: what it found in an epoch that ended is gone.
    #[cfg(feature = "persistence")]
    #[inline(always)]
    pub(crate) fn set_verdicts(&mut self, epoch: u64) -> &mut crate::flatten::SetVerdicts {
        self.local.set_verdicts.in_epoch(epoch)
    }

    /// What the session that this runs in counts, to be counted in.
    #[inline(always)]
    pub(crate) fn statistics_mut(&mut self) -> &mut crate::statistics::Statistics {
        &mut self.local.statistics
    }

    /// A fetch found its memo of `ingredient` current and returned it: counted by query, by the place it was called from, and by the
    /// query that is running.
    #[cfg(feature = "statistics")]
    #[inline(always)]
    pub(crate) fn note_fetch_hit(&mut self, ingredient: IngredientIndex) {
        let site = self.called_from();
        let reader = self
            .active_query()
            .map(|(key, _)| key.ingredient_index().erase());
        self.local
            .statistics
            .note_fetch_hit(ingredient, site, reader);
    }

    /// Without the `statistics` feature nothing is counted.
    #[cfg(not(feature = "statistics"))]
    #[inline(always)]
    pub(crate) fn note_fetch_hit(&mut self, _ingredient: IngredientIndex) {}

    /// Unwinds this thread because the query it waited on panicked, after saying so to the session it runs in.
    #[cold]
    pub(crate) fn propagate_panic(&mut self) -> ! {
        self.note_raised(crate::Cancelled::PropagatedPanic);
        crate::Cancelled::unwind_propagated()
    }

    /// Says that `cancelled` was raised in this session: by a read that was refused, or by a session that was opened inside it.
    #[cold]
    pub(crate) fn note_raised(&mut self, cancelled: crate::Cancelled) {
        self.local.raised.note(cancelled);
    }

    /// What the queries started by the one that runs have taken, to be changed by the query that is timed (see [`Children`]).
    #[inline(always)]
    pub(crate) fn children_mut(&mut self) -> &mut Children {
        &mut self.local.children
    }

    /// The same right, in no query: what is read with it is not recorded anywhere. What reads to compare or to describe, and is not
    /// to be depended on, is given this, and the frame it held is lent on no further.
    #[cfg(feature = "persistence")]
    #[inline(always)]
    pub(crate) fn unframed(self) -> Local<'s, 'r, Db, S, W, ()> {
        Local {
            local: self.local,
            top: std::mem::ManuallyDrop::new(()),
            below: self.below,
            round: self.round,
            walk: PhantomData,
            task: self.task,
            _round: PhantomData,
        }
    }

    /// The same right to run, for what runs beneath the round that this runs under: a callee, which is no head of it. What does not care
    /// whether the query that it is given is a head, because it looks at its frame or its claims and not at what it is of its round, is
    /// given this.
    #[doc(hidden)]
    #[inline(always)]
    pub fn beneath(self) -> Local<'s, 'r, Db, crate::round::Beneath<'r, Db>, W, T> {
        Local {
            local: self.local,
            top: self.top,
            below: self.below,
            round: self.round.beneath(),
            walk: PhantomData,
            task: self.task,
            _round: PhantomData,
        }
    }

    /// [`Local::beneath`] of this, lent for as long as the borrow lasts: for code that is given the right to run and looks at its frame and
    /// its claims, and not at what it is of its round.
    #[doc(hidden)]
    #[inline(always)]
    pub fn reborrow_beneath(
        &mut self,
    ) -> Local<'_, 'r, Db, crate::round::Beneath<'r, Db>, W, T::Lent<'_>> {
        self.reborrow().beneath()
    }

    /// The same right to run, lent for as long as the borrow of this lasts: what is given to a callee, which gives it back by ending.
    #[inline(always)]
    pub(crate) fn reborrow(&mut self) -> Local<'_, 'r, Db, S, W, T::Lent<'_>> {
        Local {
            local: &mut *self.local,
            top: std::mem::ManuallyDrop::new(self.top.lend()),
            below: self.below,
            round: self.round,
            walk: PhantomData,
            task: self.task,
            _round: PhantomData,
        }
    }

    /// The task that this is the right to run of.
    #[inline(always)]
    pub(crate) const fn task(&self) -> crate::task::Task {
        self.task
    }

    /// This, lent for as long as the borrow lasts, to verify running no query (see [`Walks`]): what can only be told by running one is changed.
    #[cfg(feature = "persistence")]
    #[inline(always)]
    pub(crate) fn reborrow_reading(&mut self) -> Local<'_, 'r, Db, S, Reads, T::Lent<'_>> {
        Local {
            local: &mut *self.local,
            top: std::mem::ManuallyDrop::new(self.top.lend()),
            below: self.below,
            round: self.round,
            walk: PhantomData,
            task: self.task,
            _round: PhantomData,
        }
    }

    /// The queries that run, the one that runs now first: the frames that it is lent, and the chain of those that asked for it.
    pub(crate) fn running(&self) -> impl Iterator<Item = &Frame<Db>> {
        let mut below = self.below;
        self.top.frames().chain(std::iter::from_fn(move || {
            let link = below?;
            below = link.up;
            Some(link.frame)
        }))
    }

    /// How many queries are running on this thread, the one that is starting not counted: how deep a chain of queries is, for the event
    /// that says a query began.
    pub(crate) fn query_depth(&self) -> usize {
        self.running().count()
    }

    /// The keys of the queries that run, the one that was asked for first.
    pub(crate) fn query_stack_keys(&self) -> Vec<DatabaseKeyIndex> {
        let mut keys: Vec<_> = self
            .running()
            .map(|frame| frame.query.database_key_index.erase())
            .collect();
        keys.reverse();
        keys
    }

    /// The queries that run, from the one for `key` to the one that runs now, if it is one of them.
    pub(crate) fn path_from(
        &self,
        key: crate::cycle::FunctionKey,
    ) -> Vec<crate::cycle::FunctionKey> {
        let mut path: Vec<_> = self
            .running()
            .map(|frame| frame.query.database_key_index)
            .collect();
        path.reverse();
        path.into_iter()
            .skip_while(|&running| running != key)
            .collect()
    }

    /// The query for `key`, if it is running, and what it keeps of the ownership of its memo, copied.
    #[cfg(feature = "persistence")]
    pub(crate) fn copy_query_ownership(
        &self,
        key: DatabaseKeyIndex,
    ) -> Option<Box<crate::ownership::MemoOwnership>> {
        self.running()
            .find(|frame| frame.query.database_key_index.erase() == key)
            .and_then(|frame| {
                frame
                    .query
                    .ownership
                    .as_ref()
                    .map(|ownership| ownership.copy_declaration())
            })
    }

    /// The scope that is open where reads are recorded: the running query's own, or the thread's where no query runs.
    #[cfg(feature = "persistence")]
    #[inline(always)]
    fn scope_mut(&mut self) -> &mut Scope {
        self.top
            .with_mut(&mut self.local.outside, |frame| &mut frame.query.unrecorded)
    }

    #[cfg(feature = "persistence")]
    #[inline(always)]
    fn scope(&self) -> &Scope {
        self.top
            .with(&self.local.outside, |frame| &frame.query.unrecorded)
    }

    /// Opens a scope that does not record what is read where the running query is (see `keyed::unrecorded`).
    #[cfg(feature = "persistence")]
    pub(crate) fn open_unrecorded(&mut self) {
        self.scope_mut().open();
    }

    /// Closes the innermost scope that does not record.
    #[cfg(feature = "persistence")]
    pub(crate) fn close_unrecorded(&mut self) {
        self.scope_mut().close();
    }

    /// The lowest durability of what was read in the scopes that did not record it, since the outermost began.
    #[cfg(feature = "persistence")]
    pub(crate) fn unrecorded_durability(&self) -> Durability {
        self.scope().durability()
    }

    /// Whether what the running query reads is not to be recorded: a scope is open in it. A query that it runs has a frame, and so a scope,
    /// of its own, which is not open, so what that reads is recorded as it always is.
    #[cfg(feature = "persistence")]
    #[inline]
    fn not_recording(&self) -> bool {
        self.scope().is_open()
    }

    /// Only a keyed reader opens a scope that does not record.
    #[cfg(not(feature = "persistence"))]
    #[inline(always)]
    fn not_recording(&self) -> bool {
        false
    }

    /// Returns the index of the active query along with its *current* durability/changed-at
    /// information. As the query continues to execute, naturally, that information may change.
    #[inline]
    pub(crate) fn active_query(&self) -> Option<(DatabaseKeyIndex, Stamp)> {
        self.top.with(None, |frame| {
            Some((frame.query.database_key_index.erase(), frame.query.stamp()))
        })
    }

    /// The query that runs, if one does, to be written.
    #[inline(always)]
    fn with_active_query_mut<R>(&mut self, f: impl FnOnce(&mut ActiveQuery) -> R) -> Option<R> {
        self.top.with_mut(None, |frame| Some(f(&mut frame.query)))
    }

    /// Runs `f` on the query that runs, if one does, to be looked at.
    pub(crate) fn with_active_query<R>(&self, f: impl FnOnce(&ActiveQuery) -> R) -> Option<R> {
        self.top.with(None, |frame| Some(f(&frame.query)))
    }

    /// Add an output to the current query's list of dependencies, returning whether it was new.
    pub(crate) fn add_output(&mut self, entity: DatabaseKeyIndex) -> bool {
        self.with_active_query_mut(|query| query.add_output(entity))
            .unwrap_or(false)
    }

    /// Marks the running query, if there is one, as given no value by a read of it: what it computes is not published.
    #[cold]
    pub(crate) fn mark_stopped(&mut self) {
        self.with_active_query_mut(|query| query.stopped = true);
    }

    /// Whether the running query was given no value by a read.
    #[inline]
    pub(crate) fn take_stopped(&mut self) -> bool {
        self.with_active_query_mut(|query| std::mem::take(&mut query.stopped))
            .unwrap_or(false)
    }

    #[inline(always)]
    pub(crate) fn note_tracked_read(
        &self,
        input: DatabaseKeyIndex,
        revisions: &QueryRevisions<Db>,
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
    }

    /// Record a read that proves only the accumulated contributions of a query (see
    /// [`ActiveQuery::add_retained_contributions_read`]).
    #[cfg(all(feature = "persistence", feature = "accumulator"))]
    pub(crate) fn report_retained_contributions_read(
        &mut self,
        input: DatabaseKeyIndex,
        revision: Revision,
    ) {
        self.with_active_query_mut(|query| query.add_retained_contributions_read(input, revision));
    }

    #[inline(always)]
    pub(crate) fn report_tracked_read_simple(
        &mut self,
        input: DatabaseKeyIndex,
        durability: Durability,
        changed_at: Revision,
    ) {
        #[cfg(feature = "persistence")]
        if self.not_recording() {
            self.scope_mut().note(durability);
            return;
        }
        crate::tracing::debug!(
            "report_tracked_read(input={:?}, durability={:?}, changed_at={:?})",
            input,
            durability,
            changed_at
        );

        let recorded = self
            .with_active_query_mut(|query| query.add_read_simple(input, durability, changed_at));
        self.count_read(recorded);
    }

    /// What a read gave the running query is counted by the session it runs in.
    #[inline(always)]
    fn count_read(&mut self, recorded: Option<crate::active_query::Recorded>) {
        if let Some(crate::active_query::Recorded::Read(ingredient, new)) = recorded {
            self.local.statistics.note_read_edge(ingredient, new);
        }
    }

    /// Update the active query's changed revision and return its durability.
    pub(crate) fn report_tracked_read_revision(
        &mut self,
        changed_at: Revision,
    ) -> Option<Durability> {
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
    pub(crate) fn report_untracked_read(&mut self, current_revision: Revision) {
        self.with_active_query_mut(|query| query.add_untracked_read(current_revision));
    }

    /// Records that the running query read a query's result that is final: it is no cycle's, so reading it makes the reader none.
    #[inline(always)]
    pub(crate) fn report_settled_read(
        &mut self,
        input: DatabaseKeyIndex,
        revisions: &QueryRevisions<Db>,
        reading: crate::reading::Reading<'_, Db>,
    ) {
        self.note_tracked_read(input, revisions);
        let recorded = self.with_active_query_mut(|query| {
            if cfg!(feature = "accumulator") {
                query.add_read(input, revisions, false, reading)
            } else {
                query.add_read_simple(input, revisions.durability, revisions.changed_at)
            }
        });
        self.count_read(recorded);
    }

    /// Records that the running query read a result that a cycle's iteration has not settled: the reader is the cycle's, and depends on
    /// every head that the result does.
    #[inline(always)]
    pub(crate) fn report_unsettled_read(
        &mut self,
        input: DatabaseKeyIndex,
        revisions: &QueryRevisions<Db>,
        driver: crate::round::Driven<Db>,
        reading: crate::reading::Reading<'_, Db>,
    ) {
        self.note_tracked_read(input, revisions);
        let heads = revisions.cycle_heads(reading);
        let in_cycle = !heads.is_empty();
        let standing = self.round;
        let recorded = self.top.with_mut(None, |frame| {
            let recorded = frame.query.add_read(input, revisions, in_cycle, reading);
            standing.unsettled(&mut frame.waiting.reach, heads, driver);
            Some(recorded)
        });
        self.count_read(recorded);
    }

    /// Records that the running query read the result that a head that is running made in the lap before: the reader is the cycle's, and
    /// depends on that head alone, whatever the result depended on.
    #[inline(always)]
    pub(crate) fn report_head_read(
        &mut self,
        input: DatabaseKeyIndex,
        revisions: &QueryRevisions<Db>,
        driven: crate::round::Driven<Db>,
        reading: crate::reading::Reading<'_, Db>,
    ) {
        self.note_tracked_read(input, revisions);
        let standing = self.round;
        let recorded = self.top.with_mut(None, |frame| {
            let recorded = frame.query.add_read(input, revisions, true, reading);
            standing.head(&mut frame.waiting.reach, driven);
            Some(recorded)
        });
        self.count_read(recorded);
    }

    /// Records that the running query was told how the heads in `heads` completed, which a run that it started made and that it did not
    /// read as a dependency: it does not depend on them for it, and what it learns is what it and what runs under it know of them.
    #[inline]
    pub(crate) fn report_known(&mut self, heads: &CycleHeads<Db>) {
        self.top.with_mut((), |frame| {
            for head in heads.iter().filter(|head| head.completion().is_some()) {
                frame.waiting.known.learn(head);
            }
        });
    }

    /// The round that runs the query under it lend: this one, with `round` as the innermost, which the query that is run is the head of.
    #[inline(always)]
    pub(crate) fn under<'n>(
        self,
        round: &'n crate::round::Round<'n, Db>,
    ) -> Local<'s, 'n, Db, crate::round::Heading<'n, Db>, W, T>
    where
        'r: 'n,
    {
        Local {
            local: self.local,
            top: self.top,
            below: self.below,
            round: crate::round::Heading::of(round),
            walk: PhantomData,
            task: self.task,
            _round: PhantomData,
        }
    }

    /// The round of the query that is running, if it runs under one.
    #[inline(always)]
    pub(crate) fn round(&self) -> Option<&'r crate::round::Round<'r, Db>> {
        self.round.round()
    }

    /// The round of `owner`, if it is iterating under this one.
    pub(crate) fn round_of(
        &self,
        owner: crate::cycle::FunctionKey,
    ) -> Option<&'r crate::round::Round<'r, Db>> {
        self.round()?.iterating(owner)
    }

    /// The round that was made under `claim`, which is the claim of a query that is computed further down this path, if that query runs
    /// under one.
    pub(crate) fn round_under(
        &self,
        claim: crate::function::custody::Taking,
    ) -> Option<(crate::round::Depth, &'r crate::round::Round<'r, Db>)> {
        self.round()?.made_under(claim)
    }

    /// The state of the database handle, as it is borrowed.
    #[doc(hidden)]
    #[inline(always)]
    pub fn local(self) -> &'s DbLocal<Db> {
        self.local
    }
}

impl<'s, 'r, Db: Database, S: crate::round::Standing<'r, Db>, T: Top<Db>>
    Local<'s, 'r, Db, S, Runs, T>
{
    /// Starts running `database_key_index`, a query that does not recover from cycles: it stands beneath the round that this runs under.
    /// The frame is made, from one that was used before if there is one, and is the guard's. What is lent is lent for as long as this is
    /// borrowed, and the frame that runs now is, for that long, one that is looked at.
    #[inline]
    pub(crate) fn push_query(
        &mut self,
        database_key_index: DatabaseKeyIndex<crate::zalsa::Function>,
    ) -> ActiveQueryGuard<'_, Db, Fresh, crate::round::Beneath<'_, Db>> {
        let round = self.round.beneath();
        self.push_with(database_key_index, round)
    }

    /// The frame of `database_key_index`, which runs with the standing `round`.
    #[inline(always)]
    fn push_with<'n, N: crate::round::Standing<'n, Db>>(
        &'n mut self,
        database_key_index: DatabaseKeyIndex<crate::zalsa::Function>,
        round: N,
    ) -> ActiveQueryGuard<'n, Db, Fresh, N> {
        let Self {
            local,
            top,
            below,
            task,
            ..
        } = self;
        let frame = match local.spare.pop() {
            Some(spare) => spare.begin(database_key_index),
            None => Box::new(Frame::new(database_key_index)),
        };
        let link = top.frames().next().map(|running| Link {
            frame: running,
            up: *below,
        });
        ActiveQueryGuard {
            local: &mut **local,
            link,
            frame,
            round,
            task: *task,
            database_key_index,
            state: PhantomData,
        }
    }
}

impl<'s, 'r, Db: Database, T: Top<Db>> Local<'s, 'r, Db, crate::round::Heading<'r, Db>, Runs, T> {
    /// Starts running the query whose round this is under: its frame stands as the head of the round, and is the only one that does.
    #[inline]
    pub(crate) fn push_own_query(
        &mut self,
        database_key_index: DatabaseKeyIndex<crate::zalsa::Function>,
    ) -> ActiveQueryGuard<'_, Db, Fresh, crate::round::Heading<'_, Db>> {
        let round = self.round;
        self.push_with(database_key_index, round)
    }
}

impl<Db: Database, S, W, T: Top<Db>> std::ops::Deref for Local<'_, '_, Db, S, W, T> {
    type Target = DbLocal<Db>;

    #[inline(always)]
    fn deref(&self) -> &DbLocal<Db> {
        &*self.local
    }
}

impl<Db: Database, S, W, T: Top<Db>> std::ops::DerefMut for Local<'_, '_, Db, S, W, T> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut DbLocal<Db> {
        &mut *self.local
    }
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

impl<Db: crate::storage_layout::HasJars> DbLocal<Db> {
    pub(crate) fn new() -> Self {
        Self {
            core: ZalsaLocal::new(),
            extra_lanes: crate::reading::ExtraLanes::default(),
            ingredient_lanes: Default::default(),
            spare: Vec::new(),
            #[cfg(feature = "persistence")]
            outside: Scope::new(),
            children: Children::default(),
            #[cfg(feature = "statistics")]
            called_from: None,
            raised: Default::default(),
            statistics: Default::default(),
            #[cfg(feature = "persistence")]
            set_verdicts: Default::default(),
            flatten: FlattenScratch::default(),
            _db: PhantomData,
        }
    }

    /// Takes what a handle has of the pools into this state, for a session that runs on it, and the token that cancels it. What the
    /// handle had is the handle's no longer, which is why nothing else can read it while the session runs.
    pub(crate) fn lend(&mut self, from: Pooled<Db>, cancelled: &CancellationToken) {
        self.core.most_recent_pages = from.pages;
        self.core.lanes = from.lanes;
        self.extra_lanes = from.extra_lanes;
        self.ingredient_lanes = from.ingredient_lanes;
        self.core.cancelled = cancelled.clone();
    }

    /// Gives back what the session was dealt of the pools, for the handle to keep until the next one.
    pub(crate) fn give_back(&mut self) -> Pooled<Db> {
        Pooled {
            pages: std::mem::take(&mut self.core.most_recent_pages),
            lanes: std::mem::take(&mut self.core.lanes),
            extra_lanes: std::mem::take(&mut self.extra_lanes),
            ingredient_lanes: std::mem::take(&mut self.ingredient_lanes),
        }
    }
}

/// What a thread has been dealt of the pools of the ingredients of a database: one lane for each that has a pool, in the shape of its jars.
pub type IngredientLanes<Db> =
    <<Db as crate::storage_layout::HasJars>::Jars as crate::storage_layout::Jars<Db>>::Lane;

/// What a thread has been dealt of the pools of a storage: the pages it writes to, and the slots of the pools of edges and of extras.
/// It is the thread's alone, and is held by whatever runs on the thread: the handle between sessions, and the state of a session while it runs.
pub struct Pooled<Db: crate::storage_layout::HasJars> {
    pages: FxHashMap<IngredientIndex, PageWriter>,
    lanes: crate::reading::Lanes,
    extra_lanes: crate::reading::ExtraLanes<Db>,
    ingredient_lanes: IngredientLanes<Db>,
}

impl<Db: crate::storage_layout::HasJars> Default for Pooled<Db> {
    fn default() -> Self {
        Self {
            pages: FxHashMap::default(),
            lanes: crate::reading::Lanes::default(),
            extra_lanes: crate::reading::ExtraLanes::default(),
            ingredient_lanes: Default::default(),
        }
    }
}

impl<Db: crate::storage_layout::HasJars> Pooled<Db> {
    /// Gives back what was dealt: the unfilled pages to the table and the slots to the pools, for a handle that is done.
    pub(crate) fn release(
        mut self,
        table: &Table,
        pools: &crate::reading::Pools<Db>,
        jars: &Db::Jars,
    ) {
        crate::storage_layout::Jars::release_lanes(jars, &mut self.ingredient_lanes);
        self.pages
            .drain()
            .for_each(|(ingredient, page)| table.record_unfilled_page(ingredient, page));
        self.lanes.release(pools);
        self.extra_lanes.release(pools);
    }
}

/// What a database handle keeps of its thread's state: the token that cancels what runs on it, and what the thread has been dealt of the
/// pools while no session runs, which is lent to a session and given back when it ends. Of the state of a query nothing is kept here: that
/// is the session's, and lives in the [`Outside`](crate::Outside) that runs it.
pub struct Parked<Db: crate::storage_layout::HasJars> {
    /// `None` while a session has it.
    pooled: RefCell<Option<Pooled<Db>>>,
    cancelled: CancellationToken,
}

impl<Db: crate::storage_layout::HasJars> Parked<Db> {
    pub(crate) fn new() -> Self {
        Self {
            pooled: RefCell::new(Some(Pooled::default())),
            cancelled: CancellationToken::default(),
        }
    }

    pub(crate) fn cancelled(&self) -> &CancellationToken {
        &self.cancelled
    }

    /// What the handle has of the pools, for a session to run with: nothing but what is new if another session of this handle runs.
    pub(crate) fn lend(&self) -> Pooled<Db> {
        self.pooled.borrow_mut().take().unwrap_or_default()
    }

    /// What a session was dealt of the pools, kept for the next, or given back to the pools if the handle already has what another
    /// session gave.
    pub(crate) fn take_back(
        &self,
        back: Pooled<Db>,
        table: &Table,
        pools: &crate::reading::Pools<Db>,
        jars: &Db::Jars,
    ) {
        let mut parked = self.pooled.borrow_mut();
        match &*parked {
            None => *parked = Some(back),
            Some(_) => back.release(table, pools, jars),
        }
    }

    /// Forgets what was dealt, for a runtime that is replaced: the pages belong to the table that is going away.
    #[cfg(feature = "persistence")]
    pub(crate) fn forget_pools(&mut self) {
        *self.pooled.get_mut() = Some(Pooled::default());
    }

    /// Gives back what is kept, for a handle that is done.
    pub(crate) fn release(
        &mut self,
        table: &Table,
        pools: &crate::reading::Pools<Db>,
        jars: &Db::Jars,
    ) {
        if let Some(pooled) = self.pooled.get_mut().take() {
            pooled.release(table, pools, jars);
        }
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

    /// Bit 1: a layer swap made this
    /// memo out of date regardless of its inputs. Bit 2: its accumulator input
    /// summary changed since restoration. Bit 3: its historical contributions
    /// no longer match. Bit 4: it has contributors or a snapshot, or had (see
    /// `has_accumulator_state`). Sharing one byte preserves
    /// the compact layout of every memo's revisions.
    #[cfg(feature = "persistence")]
    pub(super) flags: crate::sync::atomic::AtomicU8,
}

impl<Db: Database> QueryRevisions<Db> {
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
    #[inline(always)]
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
            #[cfg(feature = "persistence")]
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
        cycle_heads: &mut CycleHeads<Db>,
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
                iteration,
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
    cycle_heads: CycleHeads<Db>,

    #[cfg_attr(feature = "persistence", serde(skip))]
    iteration: IterationStamp,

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
            cycle_heads: CycleHeads::default(),
            iteration: IterationStamp::default(),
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
            iteration: self.iteration,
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
            .field("iteration", &self.iteration);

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

    fn cycle_heads_of(extra: Option<&Self>) -> &CycleHeads<Db> {
        match extra {
            Some(extra) => &extra.cycle_heads,
            None => CycleHeads::EMPTY,
        }
    }

    fn iteration_of(extra: Option<&Self>) -> IterationStamp {
        match extra {
            Some(extra) => extra.iteration,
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
        #[cfg(feature = "persistence")]
        f.field("flags", &self.flags);
        f.finish()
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

    /// Returns a reference to the `CycleHeads` for this query.
    pub(crate) fn cycle_heads<'a>(
        &'a self,
        reading: crate::reading::Reading<'a, Db>,
    ) -> &'a CycleHeads<Db> {
        QueryRevisionsExtraInner::cycle_heads_of(self.extra(reading))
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
            origin_and_extra: OriginAndExtra::without_edges(DerivedOriginKind::Derived),
            #[cfg(feature = "accumulator")]
            accumulated_inputs: Default::default(),
            #[cfg(feature = "persistence")]
            flags: crate::sync::atomic::AtomicU8::new(0),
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

    /// Gives the slots of the edges back to the pools, for revisions that are not made into a memo.
    pub(crate) fn give_back(&mut self, pools: &crate::reading::Pools<Db>) {
        self.revisions.give_back(pools);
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
    /// origin does not have room for the word of one, it is where it always was, in an allocation of the origin. A pool of extras that has
    /// no slot to give is `Full`, and the slots of the edges are given back: the revisions are nobody's.
    #[inline(always)]
    pub(crate) fn publish(
        self,
        publishing: crate::reading::Publishing<'_, Db>,
    ) -> Result<QueryRevisions<Db>, crate::wishing_tree::Full> {
        let Self {
            mut revisions,
            extra,
        } = self;
        let pools = publishing.pools;
        if let Some(extra) = extra.0
            && let Err(full) = revisions.origin_and_extra.put_extra(extra, publishing)
        {
            revisions.give_back(pools);
            return Err(full);
        }
        Ok(revisions)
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
    pub(crate) fn cycle_heads(&self) -> &CycleHeads<Db> {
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

    /// Sets the `CycleHeads` for this query.
    #[inline(always)]
    pub(crate) fn set_cycle_heads(
        &mut self,
        cycle_heads: CycleHeads<Db>,
        iteration: IterationStamp,
    ) {
        let extra = self.extra_mut();
        extra.cycle_heads = cycle_heads;
        extra.iteration = iteration;
    }

    /// Make these revisions provisional while preserving the initializer's dependencies.
    #[inline(always)]
    pub(crate) fn into_fixpoint_initial(
        mut self,
        query: HeadKey<Db>,
        iteration: IterationStamp,
    ) -> Self {
        let extra = self.extra_mut();
        extra.cycle_heads.insert(query);
        extra.iteration = iteration;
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
    ) -> Result<(), crate::wishing_tree::Full> {
        let origin =
            OriginAndExtra::derived_with(keys.map(QueryEdge::input), false, reading.pools())?;
        self.revisions
            .origin_and_extra
            .replace(origin, reading.pools());
        Ok(())
    }

    /// Say the memo read `keys` and nothing else: what a kept result is installed reading (see `crate::variants`). A pool that has no
    /// slot for the list is `Full`, and the memo is as it was.
    #[cfg(feature = "persistence")]
    pub(crate) fn set_reads(
        &mut self,
        keys: impl ExactSizeIterator<Item = DatabaseKeyIndex>,
        reading: crate::reading::Reading<'_, Db>,
    ) -> Result<(), crate::wishing_tree::Full> {
        let origin =
            OriginAndExtra::derived_with(keys.map(QueryEdge::input), false, reading.pools())?;
        self.extra = QueryRevisionsExtra(None);
        self.revisions
            .origin_and_extra
            .replace(origin, reading.pools());
        Ok(())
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

    #[inline(always)]
    pub(crate) fn changed_at(&self) -> Revision {
        self.revisions.changed_at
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
    /// borrows are needed, which is what a storage that is running queries has. A pool that has no slot to give is `Full`, and the slots
    /// that were dealt are given back.
    pub(crate) fn attach(
        self,
        pools: &crate::reading::Pools<Db>,
    ) -> Result<QueryRevisions<Db>, crate::wishing_tree::Full> {
        let mut origin = match self.origin {
            DetachedOrigin::Assigned(key) => OriginAndExtra::assigned(key),
            DetachedOrigin::Derived { untracked, edges } => {
                OriginAndExtra::derived_with(edges.iter().copied(), untracked, pools)?
            }
        };
        if let Some(extra) = self.extra.0
            && let Err(full) =
                pools.publishing_once(|publishing| origin.put_extra(extra, publishing))
        {
            origin.give_back(pools);
            return Err(full);
        }
        Ok(QueryRevisions {
            changed_at: self.changed_at,
            durability: self.durability,
            origin_and_extra: origin,
            #[cfg(feature = "accumulator")]
            accumulated_inputs: AtomicInputAccumulatedValues::new(self.accumulated_inputs),
            flags: crate::sync::atomic::AtomicU8::new(self.flags),
        })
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
/// The tag determines how `payload` and `metadata` are read:
///
/// | Origin                       | `payload`                              | `metadata`            |
/// |------------------------------|----------------------------------------|-----------------------|
/// | Assigned                     | Assigning query's [`Id`]               | [`IngredientIndex`]   |
/// | Assigned, with extra data    | The word of a slot of the assigned pool | none                  |
/// | Derived, no edges            | none                                   | none                  |
/// | Derived, no edges, extra     | The word of a slot of the extras       | none                  |
/// | Derived, edges in the pools  | The word of the extras, if it has some | The word of the list  |
///
/// Every field is a plain value that every bit pattern is a value of: the tag is an enum of exactly the origins there are, and what a word
/// names is looked up in the pools it is of, where one that names nothing reads as nothing. Nothing is an allocation of the origin, so the
/// origin owns nothing but words, which the pools own the slots of: the slots are given back where the origin is retired or replaced
/// ([`Self::give_back`]).
#[repr(Rust, packed)]
pub(crate) struct OriginAndExtra<Db: Database> {
    tag: OriginAndExtraTag,
    payload: Id,
    metadata: u32,
    _db: PhantomData<fn() -> Db>,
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

/// The origin keeps the word of its key and extra data, if it is an assigned origin whose extra data is a slot of the pool of assigned extras.
impl<Db: Database>
    crate::wishing_tree::Keeps<
        crate::wishing_tree::Once<crate::reading::AssignedExtra<Db>>,
        crate::reading::AssignedExtras,
        { crate::reading::EXTRAS },
        1,
    > for OriginAndExtra<Db>
{
    fn kept(&self) -> Option<crate::reading::AssignedWord<Db>> {
        match self.decode() {
            Decoded::AssignedEx(word) => Some(word),
            _ => None,
        }
    }

    fn forget(&mut self) {
        self.forget_assigned();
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

/// What an [`OriginAndExtra`] is, read as its tag says.
enum Decoded<Db: Database> {
    /// An assigned origin with no extra data: the key is the payload and the metadata.
    Direct(Id),
    /// An assigned origin whose key and extra data are the slot of the pool of assigned extras that the word names.
    AssignedEx(crate::reading::AssignedWord<Db>),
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
    /// A derived origin of no edges and no extra data.
    Empty { untracked: bool },
}

impl<Db: Database> OriginAndExtra<Db> {
    pub(crate) const fn assigned(key: DatabaseKeyIndex) -> Self {
        Self {
            tag: OriginAndExtraTag::Assigned,
            payload: key.key_index(),
            metadata: key.ingredient_index().as_u32(),
            _db: PhantomData,
        }
    }

    /// An assigned origin whose key and extra data are the slot that `word` names.
    const fn assigned_with_word(word: crate::reading::AssignedWord<Db>) -> Self {
        Self {
            tag: OriginAndExtraTag::AssignedEx,
            payload: Id::holding(word.bits()),
            metadata: 0,
            _db: PhantomData,
        }
    }

    /// An assigned origin of `key` with the extra data in a slot of the pool of assigned extras that `lane` deals.
    fn assigned_in(
        key: DatabaseKeyIndex,
        extra: QueryRevisionsExtraInner<Db>,
        pools: &crate::reading::Pools<Db>,
        lane: &mut crate::reading::AssignedLane<Db>,
    ) -> Result<Self, crate::wishing_tree::Full> {
        let word = lane
            .grant(&pools.assigned)?
            .place(crate::reading::AssignedExtra { key, extra })
            .into_word();
        Ok(Self::assigned_with_word(word))
    }

    /// A derived origin with its edges in the pools: a list of a slot if they fit one, and a long one if they do not. A pool that has no slot
    /// to give is [`Full`](crate::wishing_tree::Full), and the edges are kept nowhere.
    ///
    /// The edges are written to the slot of packed edges first, and if one of them is not packable the list is written again, from what
    /// was written and what is left, to the slot of wide ones (so the edges are walked once, and nothing is allocated on either path).
    #[inline]
    pub(crate) fn derived_in<I>(
        mut edges: I,
        untracked: bool,
        pools: &crate::reading::Lists,
        lanes: &mut crate::reading::Lanes,
    ) -> Result<Self, crate::wishing_tree::Full>
    where
        I: ExactSizeIterator<Item = QueryEdge>,
    {
        let kind = Self::kind_of(untracked);
        let length = edges.len();
        if length == 0 {
            return Ok(Self::without_edges(kind));
        }
        if length > crate::reading::LIST {
            return Self::long_in(edges, kind, pools, lanes);
        }
        let grant = lanes.packed.grant(&pools.packed)?;
        let mut unpacked = None;
        let packed = grant.fill(edges.by_ref().map_while(|edge| {
            let packed = PackedQueryEdge::new(edge);
            if packed.is_none() {
                unpacked = Some(edge);
            }
            packed
        }));
        let Some(unpacked) = unpacked else {
            return Ok(Self::pooled(
                kind,
                QueryEdgeLayout::Packed,
                false,
                packed.into_word().bits(),
                None,
            ));
        };
        let grant = match lanes.wide.grant(&pools.wide) {
            Ok(grant) => grant,
            Err(full) => {
                lanes.packed.retire(&pools.packed, packed);
                return Err(full);
            }
        };
        let before = pools.packed.items(&packed).map(PackedQueryEdge::edge);
        let wide = grant.fill(before.chain([unpacked]).chain(edges));
        lanes.packed.retire(&pools.packed, packed);
        Ok(Self::pooled(
            kind,
            QueryEdgeLayout::Wide,
            false,
            wide.into_word().bits(),
            None,
        ))
    }

    /// A derived origin with its edges in the pools, with the slots of lanes that are made for it and given back after: for what is not a
    /// thread running queries (a restore, a layer, a kept result that is installed).
    #[cfg(feature = "persistence")]
    pub(crate) fn derived_with<I>(
        edges: I,
        untracked: bool,
        pools: &crate::reading::Pools<Db>,
    ) -> Result<Self, crate::wishing_tree::Full>
    where
        I: ExactSizeIterator<Item = QueryEdge>,
    {
        let mut lanes = crate::reading::Lanes::default();
        let origin = Self::derived_in(edges, untracked, pools, &mut lanes);
        lanes.release(pools);
        origin
    }

    /// A derived origin of no edges and no extra data, which holds nothing.
    const fn without_edges(kind: DerivedOriginKind) -> Self {
        Self {
            tag: OriginAndExtraTag::empty(kind),
            payload: Id::holding(0),
            metadata: 0,
            _db: PhantomData,
        }
    }

    /// An origin of a list of more edges than a slot holds, which is made as one boxed slice of cells and is the value of a slot of the
    /// pools of long lists.
    #[cold]
    #[inline(never)]
    fn long_in<I>(
        mut edges: I,
        kind: DerivedOriginKind,
        pools: &crate::reading::Lists,
        lanes: &mut crate::reading::Lanes,
    ) -> Result<Self, crate::wishing_tree::Full>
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
            let word = lanes
                .long_packed
                .grant(&pools.long_packed)?
                .place(packed.into_boxed_slice())
                .into_word();
            return Ok(Self::pooled(
                kind,
                QueryEdgeLayout::Packed,
                true,
                word.bits(),
                None,
            ));
        };
        let wide: Vec<edge_cells::WideCell> = packed
            .iter()
            .map(|cell| edge_cells::WideCell::new(PackedQueryEdge::edge(cell.load())))
            .chain([edge_cells::WideCell::new(unpacked)])
            .chain(edges.map(edge_cells::WideCell::new))
            .collect();
        let word = lanes
            .long_wide
            .grant(&pools.long_wide)?
            .place(wide.into_boxed_slice())
            .into_word();
        Ok(Self::pooled(
            kind,
            QueryEdgeLayout::Wide,
            true,
            word.bits(),
            None,
        ))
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
            payload: Id::holding(extra.map_or(0, crate::reading::ExtraWord::bits)),
            metadata: word,
            _db: PhantomData,
        }
    }

    /// A derived origin of no edges whose extra data is the slot that `extra` names.
    fn empty_with_extra(kind: DerivedOriginKind, extra: crate::reading::ExtraWord<Db>) -> Self {
        Self {
            tag: OriginAndExtraTag::empty_with_slot_extra(kind),
            payload: Id::holding(extra.bits()),
            metadata: 0,
            _db: PhantomData,
        }
    }

    /// What the tag says the origin is, and the words that it holds.
    #[inline(always)]
    fn decode(&self) -> Decoded<Db> {
        let tag = self.tag.origin();
        match tag.kind() {
            QueryOriginKind::Assigned => {
                if self.tag.slot_extra() {
                    Decoded::AssignedEx(crate::reading::AssignedWord::<Db>::from_bits(
                        self.payload.index(),
                    ))
                } else {
                    Decoded::Direct(self.payload)
                }
            }
            QueryOriginKind::Derived | QueryOriginKind::DerivedUntracked => {
                let untracked = matches!(tag.kind(), QueryOriginKind::DerivedUntracked);
                if self.tag.in_pool() {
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
                            self.payload.index(),
                        ))
                    } else {
                        None
                    };
                    Decoded::Pooled {
                        edges,
                        untracked,
                        extra,
                    }
                } else if self.tag.slot_extra() {
                    Decoded::EmptyEx {
                        untracked,
                        extra: crate::reading::ExtraWord::<Db>::from_bits(self.payload.index()),
                    }
                } else {
                    Decoded::Empty { untracked }
                }
            }
        }
    }

    /// The extra data of the origin: a slot of one of the pools of extras that `reading` reads.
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
            Decoded::Direct(_) | Decoded::Empty { .. } => None,
            Decoded::AssignedEx(word) => reading
                .pools()
                .assigned
                .get_at(word)
                .map(|assigned| &assigned.extra),
            Decoded::Pooled { extra, .. } => reading.pools().extras.get_at(extra?),
            Decoded::EmptyEx { extra, .. } => reading.pools().extras.get_at(extra),
        }
    }

    /// Puts `replacement` in the place of this origin, giving back the slot of the list this one held.
    fn replace(&mut self, replacement: Self, pools: &crate::reading::Pools<Db>) {
        self.give_back(pools);
        *self = replacement;
    }

    /// Puts the extra data of revisions that are published in a slot of a pool of extras that the word in the payload names: of the pool of
    /// extras for a derived origin, and of the pool of assigned extras (which holds the key besides) for an assigned one. The slot is dealt
    /// to this thread by its lanes. The slot is dealt before the extra data the origin has already is given back, so that a pool that has
    /// none to give (`Full`) leaves the origin as it was.
    fn put_extra(
        &mut self,
        extra: QueryRevisionsExtraInner<Db>,
        publishing: crate::reading::Publishing<'_, Db>,
    ) -> Result<(), crate::wishing_tree::Full> {
        let crate::reading::Publishing { pools, lanes } = publishing;
        let held = match self.decode() {
            Decoded::Direct(id) => {
                let key = DatabaseKeyIndex::new(IngredientIndex::from_stored(self.metadata), id);
                Self::assigned_in(key, extra, pools, &mut lanes.assigned)?
            }
            Decoded::AssignedEx(word) => {
                let Some(key) = pools.assigned.get_at(word).map(|assigned| assigned.key) else {
                    return Ok(());
                };
                let grant = lanes.assigned.grant(&pools.assigned)?;
                pools.assigned.bury_from(self);
                let word = grant
                    .place(crate::reading::AssignedExtra { key, extra })
                    .into_word();
                Self::assigned_with_word(word)
            }
            Decoded::Pooled {
                edges,
                untracked,
                extra: old,
            } => {
                let grant = lanes.extras.grant(&pools.extras)?;
                if old.is_some() {
                    pools.extras.bury_from(self);
                }
                let word = grant.place(extra).into_word();
                let (layout, long, list) = edges.parts();
                Self::pooled(Self::kind_of(untracked), layout, long, list, Some(word))
            }
            Decoded::Empty { untracked } => {
                let word = lanes.extras.grant(&pools.extras)?.place(extra).into_word();
                Self::empty_with_extra(Self::kind_of(untracked), word)
            }
            Decoded::EmptyEx { untracked, .. } => {
                let grant = lanes.extras.grant(&pools.extras)?;
                pools.extras.bury_from(self);
                let word = grant.place(extra).into_word();
                Self::empty_with_extra(Self::kind_of(untracked), word)
            }
        };
        // What the origin held is held by the new one: the list is named by it, and an origin of no edges holds nothing.
        *self = held;
        Ok(())
    }

    /// Takes the extra data out of an origin that is to be made again: it is copied (the memo is read through a shared reference to the
    /// pools, so the value cannot be moved out) and its slot is buried.
    #[cfg(feature = "persistence")]
    fn take_extra(&mut self, reading: crate::reading::Reading<'_, Db>) -> QueryRevisionsExtra<Db> {
        let pools = reading.pools();
        let copy = match self.decode() {
            Decoded::Pooled {
                extra: Some(word), ..
            }
            | Decoded::EmptyEx { extra: word, .. } => {
                let copy = pools
                    .extras
                    .get_at(word)
                    .map(QueryRevisionsExtraInner::duplicate);
                pools.extras.bury_from(self);
                copy
            }
            Decoded::AssignedEx(word) => {
                let copy = pools
                    .assigned
                    .get_at(word)
                    .map(|assigned| assigned.extra.duplicate());
                pools.assigned.bury_from(self);
                copy
            }
            Decoded::Direct(_) | Decoded::Pooled { extra: None, .. } | Decoded::Empty { .. } => {
                None
            }
        };
        QueryRevisionsExtra(copy)
    }

    #[cfg(not(feature = "persistence"))]
    fn clear_edges(&mut self, pools: &crate::reading::Pools<Db>) {
        // Avoid writing the origin again when there are no edges to remove.
        if matches!(
            self.decode(),
            Decoded::Empty { .. } | Decoded::EmptyEx { .. }
        ) {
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
            match self.decode() {
                Decoded::AssignedEx(_) => pools.assigned.bury_from(self),
                _ => pools.extras.bury_from(self),
            }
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
        // The word is the pools' to take, which the caller does.
        *self = held;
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
        *self = held;
    }

    /// An assigned origin whose key and extra data are a slot of the pool of assigned extras holds it no more. The key was in the slot, so
    /// what is left is an origin that holds nothing (the one of no edges): the caller that gives the slot back is retiring or replacing
    /// the origin, and one that means to keep it makes it again from the key it read.
    fn forget_assigned(&mut self) {
        if !matches!(self.decode(), Decoded::AssignedEx(_)) {
            return;
        }
        // The word is the pool's to take, which the caller does.
        *self = Self::without_edges(DerivedOriginKind::Derived);
    }

    const fn kind_of(untracked: bool) -> DerivedOriginKind {
        if untracked {
            DerivedOriginKind::DerivedUntracked
        } else {
            DerivedOriginKind::Derived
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
        self.origin_decoded(reading)
    }

    /// The origin that is not a list of a slot, which is decoded from the tag: kept out of line, so that the read of a list of a slot is
    /// what is inlined into the verification.
    #[cold]
    #[inline(never)]
    fn origin_decoded<'a>(
        &'a self,
        reading: crate::reading::Reading<'a, Db>,
    ) -> QueryOriginRef<'a> {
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
            Decoded::Empty { untracked } | Decoded::EmptyEx { untracked, .. } => {
                if untracked {
                    QueryOriginRef::DerivedUntracked(QueryEdges::packed(&[]))
                } else {
                    QueryOriginRef::Derived(QueryEdges::packed(&[]))
                }
            }
            Decoded::Direct(index) => {
                QueryOriginRef::Assigned(DatabaseKeyIndex::new(ingredient, index))
            }
            // A word that names no slot reads as an origin of no edges, as one that names no list does.
            Decoded::AssignedEx(word) => reading.pools().assigned.get_at(word).map_or(
                QueryOriginRef::Derived(QueryEdges::packed(&[])),
                |assigned| QueryOriginRef::Assigned(assigned.key),
            ),
        }
    }

    #[cfg(any(test, feature = "salsa_unstable"))]
    fn allocation_size(&self, reading: crate::reading::Reading<'_, Db>) -> usize {
        let memory = if let Decoded::Pooled { edges, .. } = self.decode() {
            // The cells of the list are what the allocation of the list was: they are the memo's to count. The cells a slot has beyond them
            // and the tables of the pools are not any one memo's.
            match self.tag.origin().layout() {
                QueryEdgeLayout::Packed => {
                    std::mem::size_of::<edge_cells::PackedCell>()
                        * edges.read(reading.pools()).len()
                }
                QueryEdgeLayout::Wide => {
                    std::mem::size_of::<edge_cells::WideCell>() * edges.read(reading.pools()).len()
                }
            }
        } else {
            0
        };
        // The extra data of a slot is a value of its own, which the memo counts as it counted the header of the allocation it was in.
        let memory = match self.decode() {
            Decoded::AssignedEx(_) => {
                memory + std::mem::size_of::<crate::reading::AssignedExtra<Db>>()
            }
            Decoded::EmptyEx { .. } | Decoded::Pooled { extra: Some(_), .. } => {
                memory + std::mem::size_of::<QueryRevisionsExtraInner<Db>>()
            }
            Decoded::Direct(_) | Decoded::Empty { .. } | Decoded::Pooled { extra: None, .. } => {
                memory
            }
        };

        #[cfg(feature = "salsa_unstable")]
        if let Some(extra) = self.extra(reading) {
            return memory + extra.allocation_size();
        }

        memory
    }
}

impl<Db: Database> std::fmt::Debug for OriginAndExtra<Db> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // What is printed has no pools to read a list in them from: for such a list it says how long it is.
        let ingredient = IngredientIndex::from_stored(self.metadata);
        match self.decode() {
            Decoded::Pooled { edges, .. } => {
                let (long, len) = match edges {
                    PooledEdges::Packed(word) => (false, Some(word.len())),
                    PooledEdges::Wide(word) => (false, Some(word.len())),
                    PooledEdges::LongPacked(_) | PooledEdges::LongWide(_) => (true, None),
                };
                f.debug_struct(if long { "InPoolLong" } else { "InPool" })
                    .field("edges", &len)
                    .finish()
            }
            Decoded::AssignedEx(_) => f.debug_struct("AssignedInPool").finish(),
            Decoded::Direct(index) => {
                QueryOriginRef::Assigned(DatabaseKeyIndex::new(ingredient, index)).fmt(f)
            }
            Decoded::Empty { untracked } | Decoded::EmptyEx { untracked, .. } => {
                if untracked {
                    QueryOriginRef::DerivedUntracked(QueryEdges::packed(&[])).fmt(f)
                } else {
                    QueryOriginRef::Derived(QueryEdges::packed(&[])).fmt(f)
                }
            }
        }
    }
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
/// discriminants are the origin's byte: the kind in the low bits, and the bits above them that say where the edges and the extra data are.
#[derive(Clone, Copy)]
#[repr(u8)]
enum OriginAndExtraTag {
    Assigned = QueryOriginTag::Assigned as u8,
    AssignedEx = QueryOriginTag::Assigned as u8 | SLOT_EXTRA,
    DerivedEmpty = QueryOriginTag::Derived as u8,
    DerivedUntrackedEmpty = QueryOriginTag::DerivedUntracked as u8,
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
    /// Whether the edges are in the pools.
    const fn in_pool(self) -> bool {
        self as u8 & IN_POOL != 0
    }

    /// Whether there is extra data, which is a slot of a pool: the one bit of the byte that says so, and what the readers of the extra data
    /// (every verification reads them) test before they decode anything.
    #[inline(always)]
    const fn has_extra(self) -> bool {
        self as u8 & SLOT_EXTRA != 0
    }

    /// Whether the extra data is a slot of a pool of extras.
    #[inline(always)]
    const fn slot_extra(self) -> bool {
        self.has_extra()
    }

    /// A derived origin of no edges and no extra data.
    const fn empty(kind: DerivedOriginKind) -> Self {
        match kind {
            DerivedOriginKind::Derived => Self::DerivedEmpty,
            DerivedOriginKind::DerivedUntracked => Self::DerivedUntrackedEmpty,
        }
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
            Self::Assigned | Self::AssignedEx => QueryOriginTag::Assigned,
            Self::DerivedEmpty
            | Self::DerivedPooled
            | Self::DerivedLong
            | Self::DerivedEmptyEx
            | Self::DerivedPooledEx
            | Self::DerivedLongEx => QueryOriginTag::Derived,
            Self::DerivedWidePooled
            | Self::DerivedWideLong
            | Self::DerivedWidePooledEx
            | Self::DerivedWideLongEx => QueryOriginTag::DerivedWide,
            Self::DerivedUntrackedEmpty
            | Self::DerivedUntrackedPooled
            | Self::DerivedUntrackedLong
            | Self::DerivedUntrackedEmptyEx
            | Self::DerivedUntrackedPooledEx
            | Self::DerivedUntrackedLongEx => QueryOriginTag::DerivedUntracked,
            Self::DerivedUntrackedWidePooled
            | Self::DerivedUntrackedWideLong
            | Self::DerivedUntrackedWidePooledEx
            | Self::DerivedUntrackedWideLongEx => QueryOriginTag::DerivedUntrackedWide,
        }
    }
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

/// A query that runs, and the frame that it runs in: the guard owns the frame from the query's start to its end, and lends it, exclusively, to
/// what the query runs (see [`Self::local`]). The frames of the queries that asked for this one are lent to it by the chain, to be looked at.
///
/// The frame goes with the guard: a query that ends without completing (an error, a panic unwinding through it) drops it, and there is
/// nothing on the thread that has to be undone. A query that completes gives its frame, clean, to the thread to start another with.
///
/// The guard says in its type whether the query has run: a `Fresh` guard is a frame that nothing has read in, which is seeded from what
/// an earlier run of the query left, and is the only one that can be; [`Fresh::start`](ActiveQueryGuard::start) spends it into the
/// `Running` guard that the query runs on, which reads and is not seeded. So a frame cannot be seeded after it has read.
pub(crate) struct ActiveQueryGuard<
    'me,
    Db: Database,
    S = Running,
    N = crate::round::Beneath<'me, Db>,
> {
    /// The state the frame runs on, held for as long as the frame is: the body is lent it, and gets it back when it ends.
    local: &'me mut DbLocal<Db>,
    /// The frame of the query that asked for this one, and the chain above it, if a query asked.
    link: Option<Link<'me, Db>>,
    /// The frame of this query.
    frame: Box<Frame<Db>>,
    /// What the query stands as to the round it runs under.
    round: N,
    /// The task that the query runs as.
    task: crate::task::Task,
    pub(crate) database_key_index: DatabaseKeyIndex<crate::zalsa::Function>,
    state: PhantomData<fn() -> S>,
}

/// A frame that nothing has read in: what a query that is starting has, and which can be seeded.
pub(crate) struct Fresh;

/// A frame that the query runs on, which reads and is not seeded.
pub(crate) struct Running;

impl<'me, Db: Database, N: crate::round::Standing<'me, Db>> ActiveQueryGuard<'me, Db, Fresh, N> {
    /// Initialize the tracked struct ids with the values from the prior execution.
    pub(crate) fn seed_tracked_struct_ids(&mut self, tracked_struct_ids: &[(Identity, Id)]) {
        if tracked_struct_ids.is_empty() {
            return;
        }

        self.frame
            .query
            .tracked_struct_ids_mut()
            .seed(tracked_struct_ids);
    }

    /// Starts the frame from what the previous iteration of the query left: its outputs, so that the tracked structs it owns stay
    /// alive if this iteration does not make them again, and its revision metadata.
    pub(crate) fn seed_iteration(
        &mut self,
        previous: &QueryRevisions<Db>,
        reading: crate::reading::Reading<'_, Db>,
    ) {
        let durability = previous.durability;
        let changed_at = previous.changed_at;
        let edges = previous.origin(reading).edges();
        let untracked_read = previous.is_derived_untracked();

        let tracked_ids = previous.tracked_struct_ids(reading);

        self.frame
            .query
            .seed_iteration(durability, changed_at, edges, untracked_read, tracked_ids);
    }

    /// Done seeding: the query runs on the guard that is given back, which is not seeded.
    #[inline(always)]
    pub(crate) fn start(self) -> ActiveQueryGuard<'me, Db, Running, N> {
        let Self {
            local,
            link,
            frame,
            round,
            task,
            database_key_index,
            state: _,
        } = self;
        ActiveQueryGuard {
            local,
            link,
            frame,
            round,
            task,
            database_key_index,
            state: PhantomData,
        }
    }
}

impl<'me, Db: Database, N: crate::round::Standing<'me, Db>> ActiveQueryGuard<'me, Db, Running, N> {
    /// The state of the frame, lent for as long as this is borrowed: what the query that runs in it is given to run on.
    #[inline(always)]
    pub(crate) fn local(&mut self) -> Local<'_, 'me, Db, N, Runs, &mut Frame<Db>> {
        Local {
            local: &mut *self.local,
            top: std::mem::ManuallyDrop::new(&mut *self.frame),
            below: self.link.as_ref(),
            round: self.round,
            walk: PhantomData,
            task: self.task,
            _round: PhantomData,
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn set_ownership(&mut self, ownership: Box<crate::ownership::MemoOwnership>) {
        self.frame.query.ownership = Some(ownership);
    }

    /// Record a read of the previous result before passing it to a cycle callback.
    pub(crate) fn report_previous_result_read(&mut self, previous: &QueryRevisions<Db>) {
        self.frame.query.add_previous_result_read(previous)
    }

    #[inline]
    pub(crate) fn has_cycle_heads(&self) -> bool {
        self.frame.waiting.reach.caught().is_some()
    }

    /// What the query is of the cycles that it has read, if it has read any: not the heads, which stay in the frame.
    pub(crate) fn caught(&self) -> Option<crate::round::Caught<Db>> {
        self.frame.waiting.reach.caught()
    }

    /// What the query has read of what rounds hold, and the heads that it depends on for it: which says whether what it made is final,
    /// whether it is a head, and what drives it if it is not.
    pub(crate) fn take_reach(&mut self) -> crate::round::Reach<Db> {
        std::mem::take(&mut self.frame.waiting.reach)
    }

    /// The sets to flatten the dependencies of a cycle's head in, which the state keeps for the next: they are given back by [`DetachedQuery::complete`].
    pub(crate) fn take_flatten_scratch(&mut self) -> FlattenScratch {
        std::mem::take(&mut self.local.flatten)
    }

    pub(crate) fn detach(mut self) -> DetachedQuery<'me, Db, N> {
        let input_outputs = self.frame.query.detach_input_outputs();
        DetachedQuery {
            guard: self,
            input_outputs,
        }
    }

    /// Pops the query, which has successfully completed execution. Returns the [`CompletedQuery`] which summarizes the other queries
    /// that were accessed during this query's execution; the frame is given, clean, to the thread to start another query with.
    #[inline]
    pub(crate) fn pop<'p>(
        self,
        iteration: IterationStamp,
        pools: &'p crate::reading::Pools<Db>,
    ) -> Result<CompletedQuery<'p, Db>, crate::Stopped> {
        let Self { local, frame, .. } = self;
        let (completed, spare) = frame.complete(iteration, (pools, &mut local.core.lanes));
        local.spare.push(spare);
        completed.map_err(|full| local.exhausted(full))
    }
}

pub(crate) struct DetachedQuery<'me, Db: Database, N = crate::round::Beneath<'me, Db>> {
    guard: ActiveQueryGuard<'me, Db, Running, N>,
    input_outputs: DetachedInputOutputs,
}

impl<'me, Db: Database, N: crate::round::Standing<'me, Db>> DetachedQuery<'me, Db, N> {
    pub(crate) fn input_outputs(&self) -> &[QueryEdge] {
        self.input_outputs.input_outputs()
    }

    /// Pops the frame and builds the completed query from what `scratch` has flattened to, written to the slots of the pools of lists that this thread has been
    /// dealt. The sets are emptied and kept by the state for the next.
    pub(crate) fn complete<'p>(
        self,
        iteration: IterationStamp,
        force_extra: bool,
        mut scratch: FlattenScratch,
        pools: &'p crate::reading::Pools<Db>,
    ) -> Result<CompletedQuery<'p, Db>, crate::wishing_tree::Full> {
        let Self {
            guard: ActiveQueryGuard { local, frame, .. },
            input_outputs,
        } = self;
        let (completion, spare) = frame.complete_detached(iteration, input_outputs, force_extra);
        local.spare.push(spare);
        scratch.seen.clear();
        let completed = completion.finish(&mut scratch.flattened, (pools, &mut local.core.lanes));
        local.flatten = scratch;
        completed
    }
}

#[cfg(feature = "persistence")]
pub(crate) mod persistence {
    #[cfg(test)]
    use super::QueryOriginRef;
    use super::{QueryEdge, QueryEdges, QueryRevisions, QueryRevisionsExtra};
    use crate::{Database, DatabaseKeyIndex};
    use crate::{Durability, Revision};

    impl super::DetachedOrigin {
        /// The origin of a saved one, which owns its edges. Only the references a saved origin has to sets that the state saved are given an
        /// edge each, and only after each has been validated.
        fn from_saved(
            origin: PersistentQueryOrigin,
            table: Option<crate::flatten::SavedSets>,
        ) -> Result<Self, crate::DependencyRestoreError> {
            Ok(match origin {
                PersistentQueryOrigin::Assigned(key) => Self::Assigned(key),
                PersistentQueryOrigin::Derived(edges) => {
                    QueryEdge::check_saved(&edges)?;
                    Self::Derived {
                        untracked: false,
                        edges: edges.iter().copied().collect(),
                    }
                }
                PersistentQueryOrigin::DerivedUntracked(edges) => {
                    QueryEdge::check_saved(&edges)?;
                    Self::Derived {
                        untracked: true,
                        edges: edges.iter().copied().collect(),
                    }
                }
                PersistentQueryOrigin::SharedDerived(sets, edges) => {
                    QueryEdge::check_saved(&edges)?;
                    Self::Derived {
                        untracked: false,
                        edges: crate::flatten::refer_to_saved(table, &sets, &edges)?.collect(),
                    }
                }
                PersistentQueryOrigin::SharedDerivedUntracked(sets, edges) => {
                    QueryEdge::check_saved(&edges)?;
                    Self::Derived {
                        untracked: true,
                        edges: crate::flatten::refer_to_saved(table, &sets, &edges)?.collect(),
                    }
                }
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
            Ok(QueryEdge::of_saved(key.key_index(), key.ingredient_index()))
        }
    }

    impl QueryEdge {
        /// The edge a state says is this id of this ingredient, as it says it: not an edge until [`QueryEdge::check_saved`] has said that it
        /// is one. A state holds the edges of the values that it is read into (`PersistentQueryOrigin`, the universe of a table of sets),
        /// and it is when each of those is made into the value that it is the edges are checked.
        fn of_saved(id: crate::Id, ingredient: crate::IngredientIndex) -> Self {
            QueryEdge {
                index: id.index_word(),
                generation: id.generation(),
                ingredient,
            }
        }

        /// Whether the edge says it is a reference to a set: the edges of a state are edges, and a set is saved as its number.
        fn is_saved_set(self) -> bool {
            self.ingredient.with_tag(false).as_u32() == crate::IngredientIndex::MAX_INDEX - 1
        }

        /// That none of the edges that a state says is a set, which a state does not save as an edge.
        pub(crate) fn check_saved(
            edges: &[QueryEdge],
        ) -> Result<(), crate::DependencyRestoreError> {
            if edges.iter().any(|edge| edge.is_saved_set()) {
                return Err(crate::DependencyRestoreError::EncodedSetEdge);
            }
            Ok(())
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
                        edges.push(QueryEdge::of_saved(id, ingredient));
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
        // Saved as it always was, which is as final: only what is final is saved.
        verified_final: bool,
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
        cycle_heads: &'a crate::cycle::CycleHeads<Db>,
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
                verified_final: true,
            }
        }
    }

    /// The revisions as a state has them, which refer to the sets of the table of the ingredient by their numbers in it: not the revisions of a
    /// memo until [`SavedRevisions::resolve`] has found each of them in the table it is given.
    #[derive(serde::Deserialize)]
    #[serde(bound = "")]
    pub(crate) struct SavedRevisions<Db: Database> {
        changed_at: Revision,
        durability: crate::durability::SavedDurability,
        #[serde(rename = "origin")]
        origin: PersistentQueryOrigin,
        #[allow(dead_code)]
        verified_final: bool,
        extra: QueryRevisionsExtra<Db>,
        #[cfg(feature = "accumulator")]
        #[serde(default)]
        accumulated_inputs: bool,
        #[cfg(feature = "accumulator")]
        #[serde(default)]
        contributors: Option<std::sync::Arc<[QueryEdge]>>,
        #[cfg(feature = "accumulator")]
        #[serde(default)]
        contribution_snapshot: Option<crate::function::contribution_snapshot::SavedSnapshot<Db>>,
    }

    /// Revisions are restored detached: what is saved has no pool to be in, so they own what they hold until they are attached to the pools
    /// of the storage that they are installed in.
    impl<Db: Database> SavedRevisions<Db> {
        /// The detached revisions, with each reference to a set found in `sets`, the table that the ingredient of the memo installed.
        pub(crate) fn resolve(
            self,
            sets: Option<crate::flatten::SavedSets>,
        ) -> crate::restore::Restored<super::DetachedRevisions<Db>> {
            let revisions = self;
            #[cfg(feature = "accumulator")]
            let mut revisions = revisions;

            #[cfg(feature = "accumulator")]
            if let Some(snapshot) = revisions.contribution_snapshot {
                let snapshot = std::sync::Arc::new(snapshot.restore()?);
                revisions
                    .extra
                    .0
                    .get_or_insert_with(super::QueryRevisionsExtraInner::empty)
                    .contribution_snapshot = Some(snapshot);
            }

            #[cfg(feature = "accumulator")]
            if let Some(contributors) = revisions.contributors {
                QueryEdge::check_saved(&contributors)?;
                if let Some(index) = contributors.iter().position(|edge| {
                    edge.is_summary() || edge.kind() != super::QueryEdgeKind::Input
                }) {
                    return Err(
                        crate::DependencyRestoreError::InvalidContributorEdge { index }.into(),
                    );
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
                durability: revisions.durability.restore()?,
                flags: accumulator_state_flag,
                #[cfg(feature = "accumulator")]
                accumulated_inputs: if revisions.accumulated_inputs
                    || has_contributors
                    || has_snapshot
                {
                    crate::accumulator::accumulated_map::InputAccumulatedValues::Any
                } else {
                    crate::accumulator::accumulated_map::InputAccumulatedValues::Empty
                },
                origin: super::DetachedOrigin::from_saved(revisions.origin, sets)?,
                extra: revisions.extra,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    type TestDb = crate::DatabaseImpl<crate::storage_layout::Empty>;

    use std::mem::size_of;

    use super::{OriginAndExtraTag, QueryEdgeLayout, QueryOriginKind, SLOT_EXTRA};

    #[cfg(feature = "persistence")]
    use super::QueryEdgeKind;
    use super::QueryRevisionsExtraInner;
    #[cfg(feature = "persistence")]
    use super::persistence::PersistentQueryOrigin;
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
                extra: (Option<()>, Vec<()>, &'a crate::cycle::CycleHeads<TestDb>),
            }
            let old = OldRevisions {
                changed_at: crate::Revision::start(),
                durability: crate::Durability::LOW,
                origin: PersistentQueryOrigin::derived_untracked([]),
                verified_final: true,
                extra: (None, vec![], crate::cycle::CycleHeads::EMPTY),
            };
            let bytes = rmp_serde::to_vec(&old).unwrap();
            let restored =
                rmp_serde::from_slice::<super::persistence::SavedRevisions<TestDb>>(&bytes)
                    .unwrap()
                    .resolve(None)
                    .unwrap();
            let pools = crate::reading::Pools::<TestDb>::default();
            let restored = restored.attach(&pools).unwrap();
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
    fn layer_invalidation_is_set_and_cleared() {
        use std::sync::atomic::Ordering::Relaxed;

        let revisions = super::QueryRevisions::<TestDb>::empty();
        assert!(!revisions.out_of_date(Relaxed));
        revisions.set_out_of_date(true, Relaxed);
        assert!(revisions.out_of_date(Relaxed));
        revisions.set_out_of_date(false, Relaxed);
        assert!(!revisions.out_of_date(Relaxed));
    }

    #[test]
    #[cfg(not(shuttle))]
    fn active_query_ignores_popped_frames() {
        let mut state = super::DbLocal::<TestDb>::new();
        use crate::task::Holds as _;
        let tasks = crate::task::Tasks::default();
        let lease = tasks.lease();
        let mut local = super::Local::of(&mut state, lease.task());
        let mut outer = local.push_query(function_key(1, 0, 0)).start();
        let outer_key = outer.database_key_index.erase();
        let mut running = outer.local();
        let mut inner = running.push_query(function_key(2, 0, 0)).start();
        assert_eq!(
            inner.local().active_query().unwrap().0,
            inner.database_key_index.erase()
        );

        drop(inner);
        assert_eq!(running.active_query().unwrap().0, outer_key);
        drop(outer);
        assert!(local.active_query().is_none());
    }

    #[test]
    fn query_origin_packs_edges_that_fit() {
        let input = QueryEdge::input(key(231, 10_842_122, 41));
        let other_input = QueryEdge::input(key(232, 10_842_123, 42));
        let pools = crate::reading::Pools::<TestDb>::default();
        let origin = made(&pools, [input, other_input].into_iter(), false);
        let QueryOriginRef::Derived(edges) = origin.origin(pools.reading()) else {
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
            origin.origin(pools.reading()).inputs().collect::<Vec<_>>(),
            vec![input.key(), other_input.key()]
        );
        assert_eq!(
            origin.origin(pools.reading()).outputs().collect::<Vec<_>>(),
            vec![]
        );
    }

    #[test]
    fn query_origin_spills_all_edges_if_it_contains_an_output() {
        let input = QueryEdge::input(key(231, 10_842_122, 41));
        let output = QueryEdge::output(key(232, 10_842_123, 42));
        let pools = crate::reading::Pools::<TestDb>::default();
        let origin = made(&pools, [input, output].into_iter(), false);
        let QueryOriginRef::Derived(edges) = origin.origin(pools.reading()) else {
            panic!("expected derived origin");
        };

        assert!(!edges.is_packed());
        assert_eq!(edges.allocation_size(), 2 * size_of::<QueryEdge>());
        assert_eq!(edges.iter().collect::<Vec<_>>(), vec![input, output]);
        assert_eq!(
            origin.origin(pools.reading()).inputs().collect::<Vec<_>>(),
            vec![input.key()]
        );
        assert_eq!(
            origin.origin(pools.reading()).outputs().collect::<Vec<_>>(),
            vec![output.key()]
        );
    }

    /// The origin of `edges` as the pools of a storage make it, and what it reads back as: whether it is in a pool, the edges, and the
    /// outputs.
    fn pooled_origin(edges: &[QueryEdge]) -> (bool, Vec<QueryEdge>, Vec<DatabaseKeyIndex>) {
        let pools = crate::reading::Pools::<TestDb>::default();
        let mut lanes = crate::reading::Lanes::default();
        let origin =
            OriginAndExtra::<TestDb>::derived_in(edges.iter().copied(), false, &pools, &mut lanes)
                .unwrap();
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
            OriginAndExtra::<TestDb>::derived_in(edges.iter().copied(), false, pools, lanes)
                .unwrap();
        assert!(origin.tag.in_pool());
        origin
    }

    /// An origin of `edges` made in `pools`, with lanes of its own that are given back.
    fn made(
        pools: &crate::reading::Pools<TestDb>,
        edges: impl ExactSizeIterator<Item = QueryEdge>,
        untracked: bool,
    ) -> OriginAndExtra<TestDb> {
        let mut lanes = crate::reading::Lanes::default();
        let origin =
            OriginAndExtra::<TestDb>::derived_in(edges, untracked, pools, &mut lanes).unwrap();
        lanes.release(pools);
        origin
    }

    #[test]
    fn a_pooled_origin_that_is_given_back_is_given_once() {
        let pools = crate::reading::Pools::<TestDb>::default();
        let mut lanes = crate::reading::Lanes::default();
        let input = QueryEdge::input(key(231, 10_842_122, 41));
        let mut origin = pooled_in(&pools, &mut lanes, &[input, input]);
        origin.give_back(&pools);
        origin.give_back(&pools);
        assert!(!origin.tag.in_pool());
        let QueryOriginRef::Derived(edges) = origin.origin(pools.reading()) else {
            panic!("expected derived origin");
        };
        assert_eq!(edges.len(), 0);
    }

    #[test]
    fn a_slot_that_was_given_back_is_dealt_again() {
        let mut pools = crate::reading::Pools::<TestDb>::default();
        let mut lanes = crate::reading::Lanes::default();
        let input = QueryEdge::input(key(231, 10_842_122, 41));
        let mut first = pooled_in(&pools, &mut lanes, &[input]);
        let slot = first.metadata;
        first.give_back(&pools);
        // The slot went to the lane, which gave it to the pool when it was released: it is the reserve after the sweep, and a lane that is
        // out of slots takes what is there.
        lanes.release(&pools);
        pools.sweep();
        // It is one of the slots the lane is dealt (which one is the order of the reserve), and it is dealt once.
        let dealt: Vec<_> = (0..16)
            .map(|_| pooled_in(&pools, &mut lanes, &[input]).metadata & 0x0FFF_FFFF)
            .collect();
        assert_eq!(
            dealt
                .iter()
                .filter(|&&dealt| dealt == slot & 0x0FFF_FFFF)
                .count(),
            1
        );
    }

    /// Revisions of `origin`, with an extra whose iteration is not the first if `extra` is.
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
            flags: crate::sync::atomic::AtomicU8::new(0),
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
            .is_some_and(|extra| !extra.iteration.is_default());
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
            )
            .unwrap();
            if with_extra {
                let mut lanes = crate::reading::ExtraLanes::default();
                origin
                    .put_extra(
                        converged_extra(),
                        crate::reading::Publishing {
                            pools: &pools,
                            lanes: &mut lanes,
                        },
                    )
                    .unwrap();
            }
            let revisions = revisions_of(origin);
            assert_eq!(
                read_revisions(&revisions, &pools),
                (edges.clone(), with_extra, true)
            );

            let detached = revisions.into_detached(&pools);
            // Everything is given back: a pool that holds nothing of it, read from nothing.
            let alone = crate::reading::Pools::<TestDb>::default();
            let mut attached = detached.attach(&alone).unwrap();
            assert_eq!(read_revisions(&attached, &alone), (edges, with_extra, true));
            #[cfg(feature = "accumulator")]
            assert!(attached.accumulated_inputs.load().is_any());
            assert_eq!(attached.flags.load(std::sync::atomic::Ordering::Relaxed), 0);
            attached.give_back(&alone);
            lanes.release(&pools);
        }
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
                let mut lanes = crate::reading::ExtraLanes::default();
                origin
                    .put_extra(
                        converged_extra(),
                        crate::reading::Publishing {
                            pools: &pools,
                            lanes: &mut lanes,
                        },
                    )
                    .unwrap();
            }
            let detached = revisions_of(origin).into_detached(&pools);
            let alone = crate::reading::Pools::<TestDb>::default();
            let mut attached = detached.attach(&alone).unwrap();
            let QueryOriginRef::Assigned(key) = attached.origin_and_extra.origin(alone.reading())
            else {
                panic!("expected an assigned origin");
            };
            assert_eq!(key, assigning);
            assert_eq!(
                attached
                    .origin_and_extra
                    .extra(alone.reading())
                    .is_some_and(|extra| !extra.iteration.is_default()),
                with_extra
            );
            attached.give_back(&alone);
        }
    }

    /// The extra data of revisions that are not at the first iteration, as a value.
    fn converged_extra() -> QueryRevisionsExtraInner<TestDb> {
        let mut extra = QueryRevisionsExtraInner::empty();
        extra.iteration = crate::cycle::IterationStamp::default()
            .increment_iteration()
            .unwrap();
        extra
    }

    #[test]
    fn an_extra_put_on_a_pooled_origin_is_a_slot_of_the_pool_of_extras_and_both_are_given_back() {
        let pools = crate::reading::Pools::<TestDb>::default();
        let mut lanes = crate::reading::Lanes::default();
        let mut extra_lanes = crate::reading::ExtraLanes::default();
        let input = QueryEdge::input(key(231, 10_842_122, 41));
        let mut origin = pooled_in(&pools, &mut lanes, &[input, input]);
        origin
            .put_extra(
                converged_extra(),
                crate::reading::Publishing {
                    pools: &pools,
                    lanes: &mut extra_lanes,
                },
            )
            .unwrap();
        // The edges and the extra data are both in the pools: nothing of the origin is an allocation.
        assert!(origin.tag.in_pool());
        assert!(origin.tag.slot_extra());
        assert!(
            !origin
                .extra(pools.reading())
                .unwrap()
                .iteration
                .is_default()
        );
        let QueryOriginRef::Derived(edges) = origin.origin(pools.reading()) else {
            panic!("expected derived origin");
        };
        assert_eq!(edges.iter().collect::<Vec<_>>(), vec![input, input]);
        origin.give_back(&pools);
    }

    #[test]
    fn an_extra_put_on_an_origin_of_no_edges_is_a_slot_of_the_pool_of_extras() {
        let pools = crate::reading::Pools::<TestDb>::default();
        let mut lanes = crate::reading::ExtraLanes::default();
        let mut origin = made(&pools, std::iter::empty(), false);
        origin
            .put_extra(
                converged_extra(),
                crate::reading::Publishing {
                    pools: &pools,
                    lanes: &mut lanes,
                },
            )
            .unwrap();
        assert!(!origin.tag.in_pool());
        assert!(origin.tag.slot_extra());
        assert!(
            !origin
                .extra(pools.reading())
                .unwrap()
                .iteration
                .is_default()
        );
        assert_eq!(origin.origin(pools.reading()).edges().iter().count(), 0);
        origin.give_back(&pools);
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

    /// The origin tag is read from the low bits of the byte by a table: for every tag that an origin can have it is what the variant says,
    /// and each has a byte of its own.
    #[test]
    fn the_origin_tag_read_from_the_bits_is_the_one_of_every_variant() {
        use OriginAndExtraTag as T;
        let mut seen = std::collections::BTreeSet::new();
        for tag in [
            T::Assigned,
            T::AssignedEx,
            T::DerivedEmpty,
            T::DerivedUntrackedEmpty,
            T::DerivedEmptyEx,
            T::DerivedUntrackedEmptyEx,
            T::DerivedPooled,
            T::DerivedWidePooled,
            T::DerivedUntrackedPooled,
            T::DerivedUntrackedWidePooled,
            T::DerivedLong,
            T::DerivedWideLong,
            T::DerivedUntrackedLong,
            T::DerivedUntrackedWideLong,
            T::DerivedPooledEx,
            T::DerivedWidePooledEx,
            T::DerivedUntrackedPooledEx,
            T::DerivedUntrackedWidePooledEx,
            T::DerivedLongEx,
            T::DerivedWideLongEx,
            T::DerivedUntrackedLongEx,
            T::DerivedUntrackedWideLongEx,
        ] {
            assert!(seen.insert(tag as u8), "each origin is its own byte");
            assert_eq!(tag.has_extra(), tag as u8 & SLOT_EXTRA != 0);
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
        assert_eq!(seen.len(), 22, "there are twenty-two origins");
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
    }

    /// A long list is a value that is dropped: it is buried when its origin gives it back, is not lost, and is dropped by the sweep, after
    /// which its slot is dealt again.
    #[test]
    fn a_long_list_that_is_given_back_is_buried_and_dropped_by_the_sweep() {
        let mut pools = crate::reading::Pools::<TestDb>::default();
        let mut lanes = crate::reading::Lanes::default();
        let input = QueryEdge::input(key(231, 10_842_122, 41));
        let edges = vec![input; 20];
        let mut origin = pooled_in(&pools, &mut lanes, &edges);
        let slot = origin.metadata;
        origin.give_back(&pools);
        assert!(!origin.tag.in_pool());
        pools.sweep();
        lanes.release(&pools);
        let again = pooled_in(&pools, &mut lanes, &edges);
        let dealt = again.metadata;
        assert_eq!(dealt, slot);
    }

    #[test]
    fn query_origin_packs_largest_supported_generation() {
        let input = QueryEdge::input(key(231, 10_842_122, PackedQueryEdge::GENERATION_MASK));
        let pools = crate::reading::Pools::<TestDb>::default();
        let origin = made(&pools, [input].into_iter(), false);
        let QueryOriginRef::Derived(edges) = origin.origin(pools.reading()) else {
            panic!("expected derived origin");
        };

        assert!(edges.is_packed());
        assert_eq!(edges.iter().collect::<Vec<_>>(), vec![input]);
    }

    #[test]
    fn query_origin_spills_all_edges_if_generation_does_not_fit() {
        let packed = QueryEdge::input(key(231, 10_842_122, 41));
        let wide = QueryEdge::input(key(232, 10_842_123, PackedQueryEdge::GENERATION_MASK + 1));
        let pools = crate::reading::Pools::<TestDb>::default();
        let origin = made(&pools, [packed, wide].into_iter(), false);
        let QueryOriginRef::Derived(edges) = origin.origin(pools.reading()) else {
            panic!("expected derived origin");
        };

        assert!(!edges.is_packed());
        assert_eq!(edges.allocation_size(), 2 * size_of::<QueryEdge>());
        assert_eq!(edges.iter().collect::<Vec<_>>(), vec![packed, wide]);
    }

    #[test]
    fn query_origin_spills_if_ingredient_does_not_fit() {
        let wide = QueryEdge::input(key(PackedQueryEdge::INGREDIENT_MASK + 1, 10_842_122, 41));
        let pools = crate::reading::Pools::<TestDb>::default();
        let origin = made(&pools, [wide].into_iter(), false);
        let QueryOriginRef::Derived(edges) = origin.origin(pools.reading()) else {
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
            let pools = crate::reading::Pools::<TestDb>::default();
            let mut origin = made(&pools, [edge].into_iter(), true);

            origin.clear_edges(&pools);

            let QueryOriginRef::DerivedUntracked(edges) = origin.origin(pools.reading()) else {
                panic!("expected untracked derived origin");
            };
            assert!(edges.is_packed());
            assert!(edges.iter().next().is_none());
        }
    }

    /// The edges and the extra data of a derived origin are both slots of the pools, and the origin counts the cells of the one and the
    /// value of the other.
    #[cfg(not(shuttle))]
    #[test]
    fn a_derived_origin_with_extra_has_its_edges_and_its_extra_in_the_pools() {
        let input = QueryEdge::input(key(231, 10_842_122, 41));
        let other_input = QueryEdge::input(key(232, 10_842_123, 42));
        let pools = crate::reading::Pools::<TestDb>::default();
        let mut origin = made(&pools, [input, other_input].into_iter(), false);
        pools
            .publishing_once(|publishing| origin.put_extra(converged_extra(), publishing))
            .unwrap();

        assert_eq!(
            origin.allocation_size(pools.reading()),
            2 * size_of::<super::edge_cells::PackedCell>()
                + size_of::<QueryRevisionsExtraInner<TestDb>>()
        );
        assert!(
            !origin
                .extra(pools.reading())
                .unwrap()
                .iteration
                .is_default()
        );
        assert_eq!(
            origin
                .origin(pools.reading())
                .edges()
                .iter()
                .collect::<Vec<_>>(),
            vec![input, other_input]
        );
        origin.give_back(&pools);
    }

    #[cfg(not(shuttle))]
    #[test]
    fn a_wide_origin_with_extra_has_its_edges_and_its_extra_in_the_pools() {
        let input = QueryEdge::input(key(PackedQueryEdge::INGREDIENT_MASK + 1, 10_842_122, 41));
        let pools = crate::reading::Pools::<TestDb>::default();
        let mut origin = made(&pools, [input].into_iter(), false);
        pools
            .publishing_once(|publishing| origin.put_extra(converged_extra(), publishing))
            .unwrap();

        assert_eq!(
            origin
                .origin(pools.reading())
                .edges()
                .iter()
                .collect::<Vec<_>>(),
            vec![input]
        );
        assert_eq!(
            origin.allocation_size(pools.reading()),
            size_of::<super::edge_cells::WideCell>()
                + size_of::<QueryRevisionsExtraInner<TestDb>>()
        );
        origin.give_back(&pools);
    }

    /// An assigned origin with extra data is a slot of the pool of assigned extras, which holds its key beside the extra data: the origin
    /// has room for the word of it and not for the key.
    #[cfg(not(shuttle))]
    #[test]
    fn assigned_origin_with_extra_keeps_the_key() {
        let key = key(231, 10_842_122, 41);
        let pools = crate::reading::Pools::<TestDb>::default();
        let mut origin = OriginAndExtra::<TestDb>::assigned(key);
        pools
            .publishing_once(|publishing| origin.put_extra(converged_extra(), publishing))
            .unwrap();

        assert!(origin.tag.slot_extra());
        assert_eq!(
            origin.allocation_size(pools.reading()),
            size_of::<crate::reading::AssignedExtra<TestDb>>()
        );
        assert!(
            !origin
                .extra(pools.reading())
                .unwrap()
                .iteration
                .is_default()
        );
        let QueryOriginRef::Assigned(stored_key) = origin.origin(pools.reading()) else {
            panic!("expected assigned origin");
        };
        assert_eq!(stored_key, key);

        // Given back, the slot is dealt again to the next one, and none is lost.
        origin.give_back(&pools);
        let mut again = OriginAndExtra::<TestDb>::assigned(key);
        pools
            .publishing_once(|publishing| again.put_extra(converged_extra(), publishing))
            .unwrap();
        assert!(!again.extra(pools.reading()).unwrap().iteration.is_default());
        again.give_back(&pools);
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
}
