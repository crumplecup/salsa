pub(crate) use maybe_changed_after::VerifyResult;
pub(crate) use memo::Found;
pub(crate) use memo::MemoHeader;
pub(crate) use memo::MemoRef;
#[cfg(feature = "persistence")]
pub(crate) use memo::Shown;
#[cfg(feature = "persistence")]
pub(crate) use sync::ClaimGuard;
pub(crate) use sync::{Custody, HandleClaims, Reentrancy, SyncTable, start_again};

use crate::Database;
#[cfg(feature = "persistence")]
use crate::zalsa::ZalsaDatabase;
use std::any::Any;
use std::fmt;
#[cfg(all(feature = "accumulator", feature = "persistence"))]
use std::sync::OnceLock;
#[cfg(feature = "persistence")]
use std::sync::atomic::Ordering;

use crate::cycle::CycleRecoveryStrategy;
#[cfg(feature = "persistence")]
use crate::flatten::EdgeFlattener;
#[cfg(feature = "persistence")]
use crate::function::delete::DeletedEntries;
#[cfg(feature = "persistence")]
use crate::function::delete::Headed as _;
use crate::hash::{FxHashSet, FxIndexSet};
use crate::ingredient::Ingredient;
use crate::ingredient_cache::Bound;
use crate::key::DatabaseKeyIndex;
use crate::plumbing;
use crate::salsa_struct::SalsaStructInDb;
use crate::table::Table;
use crate::table::memo::TypedSlot;
use crate::zalsa::{IngredientIndex, JarKind, Zalsa};
use crate::zalsa_local::QueryEdge;
use crate::{Id, Revision};

#[cfg(feature = "accumulator")]
mod accumulated;
#[cfg(all(feature = "accumulator", feature = "persistence"))]
pub(crate) mod accumulator_graph;
mod anchored;
mod backdate;
mod claim;
pub(crate) mod custody;
pub(crate) use claim::{Carried, Claim, MayPublish, MayPut, Published};
pub(crate) use fetched::{Current, Fetched, Head, Old, Settled, Told};
#[cfg(all(feature = "accumulator", feature = "persistence"))]
pub(crate) mod contribution_snapshot;
mod cycle_strategy;
pub(crate) mod delete;
mod diff_outputs;
mod eviction;
mod execute;
mod fetch;
pub(crate) mod fetched;
#[cfg(feature = "persistence")]
mod keep;
#[cfg(feature = "persistence")]
mod layer_slots;
#[cfg(feature = "persistence")]
mod layers;
mod lesson;
pub(crate) mod maybe_changed_after;
mod memo;
#[cfg(feature = "persistence")]
pub(crate) mod outputs;
#[cfg(feature = "persistence")]
mod replaced;
#[cfg(feature = "persistence")]
mod restore;
#[cfg(feature = "persistence")]
pub(crate) mod scalar_reads;
mod specify;
mod sync;

#[cfg(feature = "salsa_unstable")]
pub use eviction::Sieve;
pub use eviction::{EvictionPolicy, HasCapacity, Limits, Lru, NoopEviction};

pub use cycle_strategy::{CycleStrategy, NoRecovery, Recovers, Recovery};

pub type Memo<C> = memo::Memo<C>;
pub type Valued<C> = memo::Valued<C>;

/// What finds the input of a query from the id of the slot of its key.
type InputOf<'db, C> = fn(
    &'db Zalsa<<C as Configuration>::DbView>,
    Id<<C as Configuration>::StructShape>,
) -> <C as Configuration>::Input<'db>;

/// What a query of the configuration `C` stands as to the round it runs under.
pub(crate) type StandingOf<'r, C> = <<C as Configuration>::Role as crate::session::Role>::Standing<
    'r,
    <C as Configuration>::DbView,
>;

/// What a query of the configuration `C` holds of the frame that it runs in.
pub(crate) type FrameOf<'q, C> =
    <<C as Configuration>::Role as crate::session::Role>::Frame<'q, <C as Configuration>::DbView>;

/// What a query is run with: the fetch that runs it has found the slot of its key, so a body that wants its key as a proof is given it
/// as one, and does not look for it again.
pub struct Run<'db, 'q, C: Configuration> {
    db: &'db C::DbView,
    zalsa: &'db Zalsa<C::DbView>,
    zalsa_local: crate::zalsa_local::Local<
        'q,
        'q,
        C::DbView,
        StandingOf<'q, C>,
        crate::zalsa_local::Runs,
        FrameOf<'q, C>,
    >,
    running: DatabaseKeyIndex,
    guard: crate::table::column::SlotGuard<'db, C::StructShape>,
    /// What finds the input from the key: it is the configuration's, which this one cannot name (it is not known here that the database
    /// has the jar of the function).
    input_of: InputOf<'db, C>,
    /// What is read is read for the run, and the run is within the borrow of the storage: said once, here, so that whatever is given a run
    /// knows it without being told.
    _outlives: std::marker::PhantomData<&'q &'db ()>,
}

impl<'db, 'q, C: Inputs> Run<'db, 'q, C> {
    #[inline(always)]
    pub(crate) fn new(
        db: &'db C::DbView,
        zalsa: &'db Zalsa<C::DbView>,
        zalsa_local: crate::zalsa_local::Local<
            'q,
            'q,
            C::DbView,
            StandingOf<'q, C>,
            crate::zalsa_local::Runs,
            FrameOf<'q, C>,
        >,
        running: DatabaseKeyIndex,
        guard: crate::table::column::SlotGuard<'db, C::StructShape>,
    ) -> Self {
        Self {
            db,
            zalsa,
            zalsa_local,
            running,
            guard,
            input_of: C::id_to_input,
            _outlives: std::marker::PhantomData,
        }
    }
}

impl<'db, 'q, C: Configuration> Run<'db, 'q, C> {
    /// The body of a query that has no key, run as the running query.
    #[inline(always)]
    pub fn in_query_keyless<F, R>(
        self,
        body: impl for<'b> FnOnce(crate::session::Queries<'db, 'b, '_, C::DbView, F, C::Role>) -> R,
    ) -> R {
        crate::session::run_query_keyless(self.db, self.zalsa, self.zalsa_local, self.running, body)
    }

    /// The input, as a body that takes the plain door has it.
    #[inline(always)]
    pub fn input(&self) -> C::Input<'db> {
        (self.input_of)(self.zalsa, self.running.key_index().of_guard(&self.guard))
    }

    /// The database, as a body that takes the plain door has it.
    #[inline(always)]
    pub fn db(&self) -> &'db C::DbView {
        self.db
    }

    /// The body, run as the running query: its [`Query`](crate::Query) is the proof that one is running, and its key is
    /// [`Branded`](crate::Branded) with the query's identity, found in this storage (it is the slot the fetch holds).
    #[inline(always)]
    pub fn in_query<F, R>(
        self,
        body: impl for<'b> FnOnce(
            crate::session::Queries<'db, 'b, '_, C::DbView, F, C::Role>,
            crate::session::Branded<'db, 'b, C::SalsaStruct<'db>>,
        ) -> R,
    ) -> R {
        crate::session::run_query::<C::DbView, C::SalsaStruct<'db>, F, C::Role, R>(
            self.db,
            self.zalsa,
            self.zalsa_local,
            self.running,
            self.guard,
            body,
        )
    }
}

/// A configuration whose input can be had from the id that a query is keyed by: what finds the struct that interns the arguments of
/// the function is in the database's own jar of the function, which a configuration alone does not say the database has.
pub trait Inputs: Configuration {
    /// Convert from the id used internally to the value that execute is expecting.
    /// This is a no-op if the input to the function is a salsa struct.
    fn id_to_input(zalsa: &Zalsa<Self::DbView>, key: Id<Self::StructShape>) -> Self::Input<'_>;

    /// The tag of the slot `id` names, if it is a slot of the struct of this function in this storage: the one place a number from a
    /// table of keys becomes the tag of a slot, so that nothing after it looks the slot up again. The slot is not read: a key of a
    /// struct that is gone names a slot all the same, and what is in it now is for [`Self::open`] to say.
    #[inline]
    fn tag_if_of(zalsa: &Zalsa<Self::DbView>, id: Id) -> Option<Id<Self::StructShape>> {
        zalsa.tag_if_a::<Self::SalsaStruct<'_>>(id)
    }

    /// The guard of the slot of the struct `tag` names, for a caller that holds a handle of the struct (see
    /// [`InDb::guard`](crate::salsa_struct::InDb::guard)): where the struct that interns the arguments of the function has its slots is
    /// in the jar of the function, and so it is said here, where the jar is.
    fn guard_of_live(
        zalsa: &Zalsa<Self::DbView>,
        tag: Id<Self::StructShape>,
    ) -> crate::table::column::SlotGuard<'_, Self::StructShape>;

    /// Where this query is in the database: a constant of the type of the database and of the query, so what is made of a key of this
    /// query (a memo put in a round) says which ingredient it is of without a number that someone has to check.
    fn slot() -> crate::storage_layout::SlotOf<Self::DbView>;

    /// Where a round keeps the memos of this query, which the database's jars say.
    fn unfinished(cells: &crate::round::Cells<Self::DbView>) -> &crate::round::Made<Self>;

    /// [`Self::unfinished`], to take from.
    fn unfinished_mut(
        cells: &mut crate::round::Cells<Self::DbView>,
    ) -> &mut crate::round::Made<Self>;

    /// What a thread was dealt of the pool of this query's memos, to publish to: a constant place in what the thread holds, as the jars
    /// say.
    fn lane_mut(
        lanes: &mut <<Self::DbView as crate::storage_layout::HasJars>::Jars as crate::storage_layout::Jars<Self::DbView>>::Lane,
    ) -> &mut crate::table::column::MemoLane<Memo<Self>>;

    /// The ingredient of this query in the jars of the database, to change: what holds the jars exclusively holds its column so.
    fn ingredient_in_mut(
        jars: &mut <Self::DbView as crate::storage_layout::HasJars>::Jars,
    ) -> &mut IngredientImpl<Self>;

    /// The guard of the slot of the struct `tag` names, or why it names none now (see [`InDb::open`](crate::salsa_struct::InDb::open)).
    fn open(
        zalsa: &Zalsa<Self::DbView>,
        tag: Id<Self::StructShape>,
    ) -> Result<crate::table::column::SlotGuard<'_, Self::StructShape>, crate::Gone>;
}

/// Configuration for a Salsa function ingredient.
pub trait Configuration: Any + Sized {
    const DEBUG_NAME: &'static str;
    const LOCATION: crate::ingredient::Location;
    const PERSIST: bool;

    /// The database that this function is associated with.
    type DbView: crate::Database;

    /// The "salsa struct type" that this function is associated with.
    /// This can be just `salsa::Id` for functions that intern their arguments
    /// and are not clearly associated with any one salsa struct.
    type SalsaStruct<'db>: SalsaStructInDb<Shape = Self::StructShape>;

    /// The shape of the slots of the salsa struct (see [`SalsaStructInDb::Shape`]), which the column of the memos and the
    /// guards that read it are of.
    type StructShape: crate::table::column::Shape;

    /// The input to the function
    type Input<'db>: Send + Sync;

    /// The value computed by the function.
    type Output: Send + Sync + 'static;

    /// The eviction policy for this function's memoized values.
    type Eviction: EvictionPolicy;

    /// How this function is in a cycle: [`NoRecovery`] if it cannot recover from being a participant in one, and [`Recovers`] of its
    /// [`Recovery`] if it can.
    type Cycle: CycleStrategy<Self>;

    /// What a query of this function is to the round it runs under: [`Owns`](crate::Owns) if it recovers from cycles, and
    /// [`Member`](crate::Member) if it does not. Said once, here, where the strategy is, and what the two have to agree on is checked by
    /// the strategy's own impls.
    type Role: crate::session::Running;

    /// What [`Self::Cycle`] is, as a value.
    const CYCLE_STRATEGY: CycleRecoveryStrategy = <Self::Cycle as CycleStrategy<Self>>::STRATEGY;

    /// Invokes after a new result `new_value` has been computed for which an older memoized value
    /// existed `old_value`, or in fixpoint iteration. Returns true if the new value is equal to
    /// the older one.
    ///
    /// This invokes user code in form of the `Eq` impl.
    fn values_equal(old_value: &Self::Output, new_value: &Self::Output) -> bool;

    /// Returns the size of any heap allocations in the output value, in bytes.
    fn heap_size(_value: &Self::Output) -> Option<usize> {
        None
    }

    /// Invoked when we need to compute the value for the given key, either because we've never
    /// computed it before or because the old one relied on inputs that have changed.
    ///
    /// This invokes the function the user wrote, with what the fetch that is running it has: the database, the key, and the guard of
    /// the key's slot (see [`Run`]).
    fn execute<'db, 'q>(run: Run<'db, 'q, Self>) -> Result<Self::Output, crate::Stopped>;

    /// Serialize the output type using `serde`.
    ///
    /// Panics if the value is not persistable, i.e. `Configuration::PERSIST` is `false`.
    ///
    /// `rows` is where the value names parts as rows (see [`crate::rows`]).
    fn serialize<S>(
        value: &Self::Output,
        rows: &plumbing::RowWriter<'_>,
        serializer: S,
    ) -> Result<S::Ok, S::Error>
    where
        S: plumbing::serde::Serializer;

    /// Says each slot of the database that the output holds.
    fn held<H: plumbing::Holds>(value: &Self::Output, holds: &mut H);

    /// Deserialize the output type using `serde`.
    ///
    /// Panics if the value is not persistable, i.e. `Configuration::PERSIST` is `false`.
    ///
    /// `rows` is where the rows that the value names are found.
    fn deserialize<'de, D>(
        rows: &plumbing::RowReader<'_>,
        deserializer: D,
    ) -> Result<Self::Output, D::Error>
    where
        D: plumbing::serde::Deserializer<'de>;
}

/// What a memo says of itself that bulk certification needs (see [`crate::certify`]): read from the memo, with nothing run and
/// nothing marked.
#[cfg(feature = "persistence")]
pub(crate) struct CertifyView<'db, Db: crate::Database> {
    /// The revision the memo was last verified in.
    pub(crate) verified_at: Revision,
    /// The revision its value last changed in.
    pub(crate) changed_at: Revision,
    /// What it read, when it was derived by a query whose every input was tracked and that is no part of a cycle: only such a memo
    /// can be shown unchanged by what it read.
    pub(crate) edges: Option<crate::zalsa_local::QueryEdges<'db>>,
    /// Why there are no edges, when there are none.
    pub(crate) unshown: Option<crate::certify::Unshown>,
    /// Whether no input of the memo's durability has changed since it was verified: valid as a shallow verification finds it, with
    /// nothing read and nothing to mark. Not said of a memo that is provisional or in a cycle.
    pub(crate) valid_by_durability: bool,
    memo: MemoRef<'db, Db>,
}

#[cfg(feature = "persistence")]
impl<'db, Db: crate::Database> CertifyView<'db, Db> {
    pub(crate) fn new(memo: MemoRef<'db, Db>, zalsa: &'db Zalsa<Db>) -> Self {
        let header = memo.header();
        // A memo that is provisional, or was part of a cycle, is not shown unchanged by what it read.
        let settled = header.revisions.cycle_heads(zalsa.reading()).is_empty();
        let out_of_date = header.revisions.out_of_date(Ordering::Acquire);
        let (edges, unshown) = match header.origin(zalsa.reading()) {
            _ if out_of_date => (None, Some(crate::certify::Unshown::OutOfDate)),
            crate::zalsa_local::QueryOriginRef::Derived(edges) if settled => (Some(edges), None),
            _ if !settled => (None, Some(crate::certify::Unshown::Provisional)),
            crate::zalsa_local::QueryOriginRef::Assigned(_) => {
                (None, Some(crate::certify::Unshown::Specified))
            }
            _ => (None, Some(crate::certify::Unshown::Untracked)),
        };
        let verified_at = header.verified_at.load();
        Self {
            verified_at,
            changed_at: header.revisions.changed_at,
            edges,
            unshown,
            valid_by_durability: settled
                && !out_of_date
                && zalsa.last_changed_revision(header.revisions.durability) <= verified_at,
            memo,
        }
    }

    #[cfg(feature = "accumulator")]
    pub(crate) fn accumulated(
        &self,
        reading: crate::reading::Reading<'_, Db>,
    ) -> crate::accumulator::accumulated_map::InputAccumulatedValues {
        use crate::accumulator::accumulated_map::InputAccumulatedValues;
        let revisions = &self.memo.header().revisions;
        if revisions.accumulated(reading).is_some() {
            InputAccumulatedValues::Any
        } else {
            revisions.accumulated_inputs.load()
        }
    }

    /// The memo this is the view of.
    pub(crate) fn memo_header(&self) -> &'db MemoHeader<Db> {
        self.memo.header()
    }

    /// Say that the memo is valid in the current revision, as a shallow verification does: verified now, and what it output validated.
    pub(crate) fn mark(
        certified: crate::certify::Certified<'_, 'db, Db>,
        zalsa: &Zalsa<Db>,
        key: DatabaseKeyIndex,
        #[cfg(feature = "accumulator")]
        inputs: crate::accumulator::accumulated_map::InputAccumulatedValues,
    ) {
        let header = certified.view().memo_header();
        // Publish the accumulator summary before marking the memo verified, just
        // as ordinary deep verification does.
        #[cfg(feature = "accumulator")]
        header
            .revisions
            .update_accumulated_inputs(zalsa, key, inputs);
        MemoHeader::stamp(certified, zalsa, key)
            .header()
            .mark_outputs_as_verified(zalsa, key);
    }
}

/// The snapshots that the contributions read in a revision borrow from.
#[cfg(all(feature = "accumulator", feature = "persistence"))]
type ContributionReads<Db> =
    OnceLock<Box<boxcar::Vec<std::sync::Arc<contribution_snapshot::ContributionSnapshot<Db>>>>>;

/// The results that a save writes, of each key.
#[cfg(feature = "persistence")]
type KeptResults<'a, Db, M> = Vec<(Id, Vec<save::KeptRef<'a, Db, M>>)>;

/// The kept results of each key.
#[cfg(feature = "persistence")]
type KeptVariants<C> = crate::hash::FxHashMap<
    layers::Slot,
    Vec<crate::variants::Kept<<C as Configuration>::DbView, delete::Retained<memo::Memo<C>>>>,
>;

/// Function ingredients are the "workhorse" of salsa.
///
/// They are used for tracked functions, for the "value" fields of tracked structs, and for the fields of input structs.
/// The function ingredient is fairly complex and so its code is spread across multiple modules, typically one per method.
/// The main entry points are:
///
/// * the `fetch` method, which is invoked when the function is called by the user's code;
///   it will return a memoized value if one exists, or execute the function otherwise.
/// * the `specify` method, which can only be used when the key is an entity created by the active query.
///   It sets the value of the function imperatively, so that when later fetches occur, they'll return this value.
/// * the `store` method, which can only be invoked with an `&mut` reference, and is to set input fields.
// Put `eviction` first to avoid padding before highly aligned policies like SIEVE.
// A memo hit reads the `OnceLock` state in `view_caster`, `index`, and `memo_ingredient_indices`.
// With `sync_table` before `view_caster`, those reads fit on one cache line for
// 64-byte-aligned ingredients on x86-64, even with a supertype's two-word memo index map.
#[repr(C)]
pub struct IngredientImpl<C: Configuration> {
    /// Eviction policy - type determined by Configuration.
    /// Used to find memos to throw out when we have too many memoized values.
    eviction: C::Eviction,

    sync_table: SyncTable,

    /// The indices of the ingredients of the structs this function is over.
    struct_indices: Box<[IngredientIndex]>,

    /// A downcaster to `C::DbView`.
    ///
    /// # Safety
    ///
    /// The supplied database must be the same as the database used to construct the [`Views`]
    /// instances that this downcaster was derived from.

    /// The ingredient index we were assigned in the database.
    /// Used to construct `DatabaseKeyIndex` values.
    ///
    /// Typed: this is the index of a function ingredient, and this is where one is made (see
    /// [`IngredientIndex::of_function_made_with`]).
    index: IngredientIndex<crate::zalsa::Function>,

    /// The memos of this query, as the type they are: found by the position of the slot of the struct they are of, in the pool of the
    /// column. A memo that a newer one displaced stays there, buried, until the column is swept. Boxed: the ingredients of a storage are
    /// built by value, and what the column holds for its pages is too much of that.
    column: Box<crate::table::column::Column<Memo<C>, C::StructShape>>,

    /// The capacity the eviction policy was built with, for a save that keeps it. Kept out of the group above, so
    /// that a persistence build reads the same cache line a build without it does on a memo hit.
    #[cfg(feature = "persistence")]
    eviction_capacity: usize,

    /// When `fetch` and friends execute, they return a reference to the
    /// value stored in the memo. Its lifetime is tied to the `&self`
    /// reference we start with. This means that whenever we remove something
    /// from the column with an `&self` reference, there *could* be references to its
    /// internals still in use. Therefore the slot of the memo is buried, and the
    /// memo is *actually* freed when the column is swept, which takes `&mut self`.
    ///
    /// What is not a slot of the column: the allocations that nothing borrows, which await the pools, and the memos that a layer being
    /// recorded took out of their slots.
    #[cfg(feature = "persistence")]
    deleted_entries: DeletedEntries<memo::Memo<C>>,

    /// Set when a memo is inserted, replaced, dropped or spilled (see `generation`).
    touched: crate::generation::Touched,

    /// The first of the sets a restore gave this ingredient's memos, among all those restored, and how many
    /// there were: what a save that keeps the chunks of the last state numbers its sets from (see `chunks`).
    #[cfg(feature = "persistence")]
    restored_sets: Option<crate::flatten::SavedSets>,

    /// The kept results of each key, with what each read.
    #[cfg(feature = "persistence")]
    variants: std::sync::Mutex<KeptVariants<C>>,

    /// The state of the memo layers that does not depend on the query's types.
    #[cfg(feature = "persistence")]
    layers: layers::Layers<C::DbView>,

    /// The results that the sets of memos this query made for a layer took out of their slots to be kept, which are kept by the next
    /// [`Ingredient::drain_kept`]. Each set holds it, so what is in it is a memo of this query without being recovered as one.
    #[cfg(feature = "persistence")]
    kept_inbox: std::sync::Arc<layer_slots::Inbox<C>>,
    /// The sets of memos that a layer being made has taken out of their slots, until the layer takes them (see `Ingredient::take_slots`).
    #[cfg(feature = "persistence")]
    staged_slots: std::sync::Mutex<Vec<layer_slots::MemoSlots<C>>>,

    /// Keep borrowed diagnostic payloads alive through this revision, even if
    /// their retained variant is adopted or replaced after the read.
    #[cfg(all(feature = "accumulator", feature = "persistence"))]
    contribution_reads: ContributionReads<C::DbView>,
}

impl<C> IngredientImpl<C>
where
    C: Configuration,
{
    pub fn new<D, W: crate::storage_layout::Wires<D>>(
        wiring: &W,
        index: IngredientIndex,
        eviction_capacity: usize,
    ) -> Self {
        let function_index = IngredientIndex::of_function_made_with(index);
        let mut struct_indices = Vec::new();
        wiring.each(&mut |wired| struct_indices.push(wired.index()));
        let struct_indices: Box<[IngredientIndex]> = struct_indices.into();
        let column = Box::new(crate::table::column::Column::new(
            struct_indices.iter().copied(),
        ));
        wiring.each(&mut |wired| wired.register_column(function_index));
        Self {
            index: function_index,
            struct_indices,
            column,
            eviction: C::Eviction::new(eviction_capacity),
            #[cfg(feature = "persistence")]
            eviction_capacity,
            #[cfg(feature = "persistence")]
            deleted_entries: Default::default(),
            touched: Default::default(),
            #[cfg(feature = "persistence")]
            restored_sets: None,
            #[cfg(feature = "persistence")]
            variants: Default::default(),
            #[cfg(feature = "persistence")]
            layers: Default::default(),
            #[cfg(feature = "persistence")]
            kept_inbox: Default::default(),
            #[cfg(feature = "persistence")]
            staged_slots: Default::default(),
            #[cfg(all(feature = "accumulator", feature = "persistence"))]
            contribution_reads: OnceLock::new(),
            sync_table: SyncTable::new(function_index),
        }
    }
}

impl<C> IngredientImpl<C>
where
    C: Inputs,
{
    /// Starts a run of `id` from the identities of its held structs that are still there, before
    /// those of its old memo, which stand where both have one.
    #[cfg(feature = "persistence")]
    #[inline]
    fn seed_held(
        &self,
        zalsa: &Zalsa<C::DbView>,
        id: layers::Slot,
        active_query: &mut crate::zalsa_local::ActiveQueryGuard<
            '_,
            C::DbView,
            crate::zalsa_local::Fresh,
        >,
    ) {
        if self
            .layers
            .has_held
            .load(std::sync::atomic::Ordering::Acquire)
        {
            self.layers.seed_held_of_key(zalsa, id, active_query);
        }
    }

    /// Of the structs a run of `id` did not make again, those to delete: none while a flip is recorded, which holds them, and not the held ones after.
    #[cfg(feature = "persistence")]
    #[inline]
    fn delete_of_stale(
        &self,
        zalsa: &Zalsa<C::DbView>,
        id: layers::Slot,
        stale: &mut Vec<(crate::tracked_struct::Identity, Id)>,
    ) {
        if stale.is_empty()
            || !(self
                .layers
                .recording
                .load(std::sync::atomic::Ordering::Acquire)
                || self
                    .layers
                    .has_held
                    .load(std::sync::atomic::Ordering::Acquire))
        {
            return;
        }
        self.layers.hold_stale(&self.touched, zalsa, id, stale);
    }

    /// Keep `memo` as a result of `id` that read `read`, in place of one kept that read the same.
    #[cfg(feature = "persistence")]
    #[cold]
    fn keep_variant(
        &self,
        id: layers::Slot,
        read: crate::variants::Read<C::DbView>,
        memo: delete::Retained<memo::Memo<C>>,
        reading: crate::reading::Reading<'_, C::DbView>,
    ) {
        let mut variants = self
            .variants
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let of_key = variants.entry(id).or_default();
        // To replace the one that reads the same, what each reads is wanted.
        #[cfg(feature = "persistence")]
        self.decode_kept(id, of_key, reading);
        let mut given = self
            .layers
            .cold
            .given_back
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let saved = given
            .get(&id)
            .is_some_and(|(held, _)| *held == read)
            .then(|| given.remove(&id).map(|(_, saved)| saved))
            .flatten();
        self.deleted_entries
            .retire_matching_variants(self.column.pool(), of_key, &read);
        of_key.push(crate::variants::Kept {
            held: Some((read, memo)),
            saved,
            idle_since: None,
            used: true,
        });
        // What is saved of this ingredient is not what the state it was restored from holds.
        self.touched.touch();
        self.layers
            .has_variants
            .store(true, std::sync::atomic::Ordering::Release);
    }

    /// The keys of the structs this function is over that are live: what a memo of this function may be of.
    fn struct_entries<'z>(
        &'z self,
        zalsa: &'z Zalsa<C::DbView>,
    ) -> impl Iterator<Item = DatabaseKeyIndex> + 'z {
        self.struct_indices
            .iter()
            .flat_map(move |index| zalsa.ingredient_at(*index).entry_keys())
    }

    #[inline]
    pub fn database_key_index<K>(&self, key: Id<K>) -> DatabaseKeyIndex {
        DatabaseKeyIndex::new(self.index.erase(), key.erase())
    }

    /// The key of this function's query for `key`, as the key of a function: its type says so.
    #[inline]
    pub(crate) fn function_key<K: crate::table::column::Shape>(
        &self,
        key: Id<K>,
    ) -> DatabaseKeyIndex<crate::zalsa::Function> {
        DatabaseKeyIndex::of_function(self.index, key.many())
    }

    /// Set eviction capacity. Only available when eviction policy supports it.
    pub fn set_capacity(&mut self, capacity: usize)
    where
        C::Eviction: HasCapacity,
    {
        self.eviction.set_capacity(capacity);
        #[cfg(feature = "persistence")]
        {
            self.eviction_capacity = capacity;
        }
    }
}

impl<C: Inputs> crate::table::memo::HasColumn<Memo<C>> for IngredientImpl<C> {
    type Shape = C::StructShape;
    type Db = C::DbView;

    #[inline(always)]
    fn column(&self) -> &crate::table::column::Column<Memo<C>, C::StructShape> {
        &self.column
    }

    #[cfg(feature = "persistence")]
    #[inline(always)]
    fn column_mut(&mut self) -> &mut crate::table::column::Column<Memo<C>, C::StructShape> {
        &mut self.column
    }

    #[inline(always)]
    fn guard_of_live<'z>(
        &self,
        zalsa: &'z Zalsa<C::DbView>,
        tag: Id<C::StructShape>,
    ) -> crate::table::column::SlotGuard<'z, C::StructShape> {
        C::guard_of_live(zalsa, tag)
    }

    #[inline(always)]
    fn open<'z>(
        &self,
        zalsa: &'z Zalsa<C::DbView>,
        tag: Id<C::StructShape>,
    ) -> Result<crate::table::column::SlotGuard<'z, C::StructShape>, crate::Gone> {
        C::open(zalsa, tag)
    }
}

impl<'db, C: Inputs> Bound<'db, IngredientImpl<C>, C::DbView> {
    /// Where a memo that a newer one replaced goes, when a layer is recorded or a kept result waits for its memo: to the
    /// layer being recorded, to the kept results when the layer that is in force read it, and otherwise to be freed.
    #[cfg(feature = "persistence")]
    #[cold]
    #[inline(never)]
    fn retain_replaced_in_layers(
        self,
        id: layers::Slot,
        replaced: Option<delete::Retained<memo::Memo<C>>>,
        reading: crate::reading::Reading<'_, C::DbView>,
    ) {
        let this = self.ingredient();
        let pool = this.column.pool();
        let recording = self
            .layers
            .recording
            .load(std::sync::atomic::Ordering::Acquire);
        let Some(old_value) = replaced else {
            if recording {
                this.layers.note_created(id);
            }
            return;
        };
        let makes_structs = recording
            && old_value
                .get(pool)
                .is_some_and(|old| old.header.tracked_output_ids(reading).next().is_some());
        // Each branch consumes the memo once; no copied slot and flag
        // can accidentally give it to two retention paths.
        if let Some(read) = this.layers.take_pending_read(id) {
            self.keep_variant(id, read, old_value, reading);
        } else if recording {
            this.deleted_entries
                .record_or_retire(pool, id.erase(), old_value, makes_structs);
        } else {
            this.deleted_entries.retire(pool, old_value);
        }
    }
    /// Publishes a memo in the table of `key`.
    ///
    /// Publishing is the same for every query but for the type of the memo, which only makes its
    /// allocation: see `publish_memo`.
    #[cfg(feature = "persistence")]
    #[inline]
    fn insert_memo_at(
        self,
        key: DatabaseKeyIndex<crate::zalsa::Function>,
        memo: memo::Memo<C>,
        slot: &TypedSlot<'db, Memo<C>, C::StructShape>,
        right: MayPublish,
        lane: &mut crate::table::column::MemoLane<Memo<C>>,
    ) -> Result<Current<'db, C>, crate::wishing_tree::Full> {
        let zalsa = self.zalsa();
        let this = self.ingredient();
        let (new, replaced) = memo::publish_typed::<C>(
            zalsa,
            slot,
            memo,
            key.erase(),
            memo::Retention {
                touched: &this.touched,
                layers: &this.layers,
            },
            right,
            lane,
        )?;
        if let memo::Replaced::ToLayers(replaced) = replaced {
            self.retain_replaced_in_layers(key.slot().erase(), replaced, zalsa.reading());
        }
        Ok(new)
    }

    #[cfg(not(feature = "persistence"))]
    fn insert_memo(
        self,
        id: Id<crate::table::column::Many>,
        memo: memo::Memo<C>,
        slot: &TypedSlot<'db, Memo<C>, C::StructShape>,
        right: MayPublish,
        lane: &mut crate::table::column::MemoLane<Memo<C>>,
    ) -> Result<Current<'db, C>, crate::wishing_tree::Full> {
        // The displaced memo is buried when the guard is dropped, and dropped when the column is swept.
        let (memo, _displaced) =
            self.insert_memo_into_table_for(id.erase(), Box::new(memo), slot, right, lane)?;
        Ok(memo)
    }
}

impl<C: Inputs> IngredientImpl<C> {
    /// The memo of this query for `input`, as what it is: the column that holds it is this ingredient's own, so nothing says it
    /// again and nothing has to be checked to use it as a `Memo<C>`.
    pub(crate) fn memo_of<'db>(
        &'db self,
        zalsa: &'db Zalsa<C::DbView>,
        tag: Id<C::StructShape>,
    ) -> Option<&'db Memo<C>> {
        self.get_memo_from_table_for(zalsa, tag)
    }

    /// [`Self::memo_of`] for a key read back as a number.
    #[cfg(feature = "persistence")]
    pub(crate) fn memo_of_erased<'db>(
        &'db self,
        zalsa: &'db Zalsa<C::DbView>,
        input: Id,
    ) -> Option<&'db Memo<C>> {
        self.get_memo_for_erased(zalsa, input)
    }

    /// As [`Self::memo_of`], while `inspection` excludes writes to this ingredient's storage.
    #[cfg(feature = "persistence")]
    pub(crate) fn inspected_memo_of<'db, K: crate::table::column::Shape>(
        &'db self,
        inspection: crate::zalsa::IngredientInspection<'db, C::DbView>,
        input: Id<K>,
    ) -> Option<&'db Memo<C>> {
        // The inspection borrows this storage's exclusive guard for `'db`, so no query can execute, and no slot or memo can
        // be replaced, reused or freed for that lifetime.
        let guard = Table::inspected_guard(&inspection, input);
        self.column.get_checked(&guard)
    }

    /// The memo of this query at `input`, if `input` is a slot that the query is of in the inspected storage. The inspection is
    /// this ingredient's own, so the memo is read as the `Memo<C>` it is.
    #[cfg(feature = "persistence")]
    pub(crate) fn memo_at<'db>(
        &'db self,
        inspection: crate::zalsa::IngredientInspection<'db, C::DbView>,
        input: Id,
    ) -> Option<&'db Memo<C>> {
        let slot = inspection.memo_slot_of(self.database_key_index(input))?;
        self.inspected_memo_of(inspection, slot)
    }

    /// The memos that made tracked structs and were replaced while recording: those whose run since made the same structs, of kinds whose
    /// fields are put back, are given to be put back with them, and the key of any other is given to be made out of date at each swap.
    #[cfg(feature = "persistence")]
    fn judge_replaced_struct_makers(
        &self,
        access: crate::zalsa::OwnReclamation<'_, '_, C::DbView>,
    ) -> Vec<crate::ingredient::MakerVerdict> {
        use crate::ingredient::MakerVerdict;
        let access = access.access();
        let pool = self.column.pool();
        let of = replaced::Of {
            name: C::DEBUG_NAME,
            index: self.index.erase(),
            layers: &self.layers,
            touched: &self.touched,
        };
        let mut seen = rustc_hash::FxHashSet::default();
        self.deleted_entries.judge_stale(|id, kept| {
            // The first memo replaced for a key is the one that was there before.
            if !seen.insert(id) {
                return MakerVerdict::Later;
            }
            match kept.get(pool) {
                Some(kept) if replaced::put_back(access, &of, id, kept.header()) => {
                    MakerVerdict::PutBack
                }
                _ => MakerVerdict::Stale,
            }
        })
    }

    /// The memos that made tracked structs and were replaced, as the verdicts say: the later ones are freed, those that are put back are
    /// given to `slots`, and the keys of the others, which are freed with the next sweep, are given back.
    #[cfg(feature = "persistence")]
    fn take_replaced_struct_makers(
        &mut self,
        reading: crate::reading::Reading<'_, C::DbView>,
        created: &crate::hash::FxHashSet<Id>,
        verdicts: Vec<crate::ingredient::MakerVerdict>,
        slots: &mut layer_slots::MemoSlots<C>,
    ) -> Vec<Id> {
        use crate::ingredient::MakerVerdict;
        let pools = reading.pools();
        let mut stale = Vec::new();
        for (at, (id, kept)) in self
            .deleted_entries
            .take_recorded_stale()
            .into_iter()
            .enumerate()
        {
            match verdicts.get(at).copied().unwrap_or(MakerVerdict::Stale) {
                MakerVerdict::Later => kept.release(&mut self.column, pools),
                MakerVerdict::PutBack => {
                    if let Some(mut boxed) = kept.reclaim(&mut self.column, pools)
                        && !created.contains(&id)
                    {
                        slots.put(id, Some(boxed.detach(pools)));
                    }
                }
                MakerVerdict::Stale => {
                    // Freed with the next revision, as a replaced memo is: a reference to it may be out.
                    self.deleted_entries.retire_logged(self.column.pool(), kept);
                    stale.push(id);
                }
            }
        }
        stale
    }
}

impl<C> Ingredient<C::DbView> for IngredientImpl<C>
where
    C: Inputs,
{
    #[cfg(feature = "persistence")]
    type Kept = ();

    type Accumulated = ();

    type Unfinished = crate::round::Made<C>;

    type Lane = crate::table::column::MemoLane<Memo<C>>;

    fn release_lane(&self, lane: &mut Self::Lane) {
        self.column.release(lane);
    }

    type Key = C::StructShape;

    fn owner_of_key(&self, _zalsa: &Zalsa<C::DbView>, key: Id<Self::Key>) -> IngredientIndex {
        // The leaf that the key is of is its arm, and the structs of the query are in the order of the leaves: no table is asked.
        <C::StructShape as crate::table::column::Shape>::owner(&self.struct_indices, key)
            // A tag that this storage made has a leaf of the query's struct. One that has none names no struct of it, and the query is
            // its own owner then, which reads nothing of the slot.
            .unwrap_or(self.index.erase())
    }

    #[cfg(feature = "persistence")]
    type Slots = Vec<layer_slots::MemoSlots<C>>;

    #[cfg(feature = "persistence")]
    fn take_kept_fields(&self) {}

    #[cfg(feature = "persistence")]
    fn take_slots(&self) -> Self::Slots {
        std::mem::take(
            &mut *self
                .staged_slots
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    #[cfg(feature = "persistence")]
    fn collect_minimum_serialized_edges(
        &self,
        reader: &crate::zalsa::MemoReader<'_, C::DbView>,
        edge: QueryEdge,
        serialized_edges: &mut FxIndexSet<QueryEdge>,
        flattener: &mut crate::flatten::EdgeFlattener,
    ) -> bool {
        self.collect_edges(reader, edge, serialized_edges, flattener);
        true
    }

    fn flatten_cycle_head_dependencies(
        &self,
        zalsa: &Zalsa<C::DbView>,
        round: Option<&crate::round::Round<'_, C::DbView>>,
        id: Id<Self::Key>,
        flattened_input_outputs: &mut FxIndexSet<QueryEdge>,
        seen: &mut FxHashSet<DatabaseKeyIndex>,
    ) -> bool {
        self.flatten_cycle_head(zalsa, round, id, flattened_input_outputs, seen);
        true
    }

    #[cfg(feature = "persistence")]
    fn fingerprint<W: crate::zalsa_local::Walks, T: crate::zalsa_local::Top<C::DbView>>(
        &self,
        db: &C::DbView,
        mut zalsa_local: crate::zalsa_local::Walking<'_, '_, C::DbView, W, T>,
        input: Id<Self::Key>,
    ) -> Option<u64> {
        let typed = input;
        let input = input.erase();
        let zalsa = db.zalsa();
        zalsa.memo_key_input(self.database_key_index(input))?;
        if !C::PERSIST {
            return None;
        }
        // Shared dependency sets are unordered: a query can be compared before
        // the interned argument edge that originally validated its memo slot.
        // Validate here so both capture and later variant matching are safe.
        if !zalsa
            .ingredient_at(self.owner_of_key(zalsa, typed))
            .key_is_there(input)
        {
            return None;
        }
        // What is compared with may never have been asked for in this process, which is what sets a query up: set up here, if its view is registered, and told nothing of
        // if not.
        let view = db;
        let bound = Bound::of_own(db, self);
        // An empty slot (a flip's result that the swap took out) is filled from what was kept for it, if that matches: what a result read is the same whether or not
        // something else has asked for it first.
        Self::give_back_into_empty_slot(bound, view, zalsa_local.reborrow(), typed.many());
        // Up to date first: verified, or run. Not fetched as a reader would fetch it: the one comparing holds its claim, and a fetch that runs a query which reads it
        // back is a cycle. A slot that is still empty has nothing to run from and is taken as changed.
        Self::maybe_changed_after(bound, view, zalsa_local, input, zalsa.current_revision());
        let memo = self.get_memo_from_table_for(zalsa, typed)?;
        // What could not be brought up to date (a capture runs nothing) holds no value to tell of.
        if !memo.header.is_verified_at(zalsa.current_revision()) {
            return None;
        }
        // A value that is still the bytes it was restored as is told by them: a restored memo nothing has read is not decoded to be compared.
        if let Some(bytes) = memo.encoded(zalsa.spill()) {
            return Some(crate::variants::of_bytes(&bytes));
        }
        let value = memo.value(zalsa)?;
        {
            // Compared as bytes: what is written is written in full, with no table of rows.
            let rows = crate::rows::RowWriter::new(None);
            crate::variants::of_serialized(|serializer| C::serialize(value, &rows, serializer))
        }
    }

    fn location(&self) -> &'static crate::ingredient::Location {
        &C::LOCATION
    }

    fn ingredient_index(&self) -> IngredientIndex {
        self.index.erase()
    }

    fn maybe_changed_after<W: crate::zalsa_local::Walks, T: crate::zalsa_local::Top<C::DbView>>(
        &self,
        db: &C::DbView,
        zalsa_local: crate::zalsa_local::Walking<'_, '_, C::DbView, W, T>,
        input: Id<Self::Key>,
        revision: Revision,
    ) -> VerifyResult {
        Self::maybe_changed_after(
            Bound::of_own(db, self),
            db,
            zalsa_local,
            input.erase(),
            revision,
        )
    }

    fn is_function(&self) -> bool {
        true
    }

    #[cfg(all(feature = "accumulator", feature = "persistence"))]
    fn accumulator_summary_changed(&self) {
        self.touched.touch();
    }

    fn memo<'db>(
        &'db self,
        zalsa: &'db Zalsa<C::DbView>,
        input: Id<Self::Key>,
    ) -> Option<MemoRef<'db, C::DbView>> {
        self.memo_of(zalsa, input).map(MemoRef::of)
    }

    fn absorb(
        &self,
        _zalsa: crate::ingredient::OwnZalsa<'_, C::DbView>,
        from: &mut crate::round::Cells<C::DbView>,
        from_lap: crate::round::Lap,
        into: &crate::round::Round<'_, C::DbView>,
    ) {
        into.absorb::<C>(from, from_lap);
    }

    fn settle<T: crate::zalsa_local::Top<C::DbView>>(
        &self,
        zalsa: crate::ingredient::OwnZalsa<'_, C::DbView>,
        published: &mut Published<'_, '_, C::DbView, T>,
    ) {
        maybe_changed_after::settle_unfinished::<C, _>(
            crate::ingredient_cache::Bound::of_own(zalsa, self),
            published,
        );
    }

    fn memo_in<'db>(
        &'db self,
        zalsa: &'db Zalsa<C::DbView>,
        round: Option<&'db crate::round::Round<'db, C::DbView>>,
        input: Id<Self::Key>,
    ) -> Option<Found<'db, C::DbView>> {
        round
            .and_then(|round| round.chain().find_map(|round| round.newest::<C>(input)))
            .map(|held| Found::Unsettled(MemoRef::held(held.unsettled().header())))
            .or_else(|| self.memo(zalsa, input).map(Found::Settled))
    }

    /// A query that specified the value for `output_key` was found green, so the value is valid in the current revision. A query that
    /// specified it in one revision and does not in the next leaves the (now stale) memo: its `verified_at` has not changed, so it is
    /// dirty if it is read, and there is nothing to remove.
    #[cfg(all(feature = "accumulator", feature = "persistence"))]
    #[allow(private_interfaces)]
    fn accumulated_revisions<'db, T: crate::zalsa_local::Top<C::DbView>>(
        &'db self,
        db: &'db C::DbView,
        zalsa_local: crate::zalsa_local::Asking<'_, 'db, C::DbView, T>,
        key_index: Id<Self::Key>,
    ) -> Result<Option<&'db crate::zalsa_local::QueryRevisions<C::DbView>>, crate::Stopped> {
        let view = db;
        let mut zalsa_local = zalsa_local;
        // What is looked at of the memo is what the frame is told of it, whether the query depends on it or not.
        let told = Self::refresh_accumulated_memo(
            Bound::of_own(db, self),
            view,
            zalsa_local.reborrow(),
            key_index,
        )?
        .learn(&mut zalsa_local, db.zalsa().reading());
        Ok(Some(&told.header().revisions))
    }

    fn mark_validated_output(
        &self,
        zalsa: &Zalsa<C::DbView>,
        executor: DatabaseKeyIndex,
        output_key: Id,
    ) {
        let database_key_index = self.database_key_index(output_key);
        let memo_slot = self.memo_slot(zalsa, output_key).ok();
        specify::validate_specified_value(
            zalsa,
            executor,
            database_key_index,
            memo_slot.and_then(|slot| slot.get()).map(MemoRef::of),
        );
    }

    #[cfg(feature = "persistence")]
    fn inspected_memo<'db>(
        &'db self,
        inspection: crate::zalsa::IngredientInspection<'db, C::DbView>,
        input: Id<Self::Key>,
    ) -> Option<MemoRef<'db, C::DbView>> {
        self.inspected_memo_of(inspection, input).map(MemoRef::of)
    }

    #[cfg(feature = "persistence")]
    fn sync_table(&self) -> Option<&SyncTable> {
        Some(&self.sync_table)
    }

    fn recovers_from_cycles(&self) -> bool {
        !matches!(C::CYCLE_STRATEGY, CycleRecoveryStrategy::Panic)
    }

    fn enter<'db, T: crate::zalsa_local::Top<C::DbView>>(
        &'db self,
        db: &'db C::DbView,
        mut zalsa_local: crate::zalsa_local::Asking<'_, 'db, C::DbView, T>,
        key: Id<Self::Key>,
    ) -> Result<(), crate::Stopped> {
        let depth = zalsa_local.claims().depth();
        let bound = Bound::of_own(db, self);
        // What the run came to is not a read of the query that entered it, and the facts that it made are the frame's: how each head it
        // depends on completed is what the frame is told by the run that it started.
        bound
            .refresh_memo_cold::<true, _>(db, zalsa_local.reborrow(), key, depth)?
            .learn(&mut zalsa_local, bound.zalsa().reading());
        Ok(())
    }

    fn claim_word<'db>(
        &'db self,
        zalsa: &'db Zalsa<C::DbView>,
        key: Id<Self::Key>,
    ) -> Option<&'db crate::sync::atomic::AtomicU64> {
        // A struct that is gone is not computing anything.
        Some(self.memo_slot_at(zalsa, key).ok()?.claim_cell().word())
    }

    #[cfg(feature = "persistence")]
    fn take_memo_outputs(
        &self,
        guard: &mut crate::table::column::SlotGuardMut<'_>,
        reading: crate::reading::Reading<'_, C::DbView>,
    ) -> Option<crate::table::column::StaleOutputs> {
        // The memo is buried here, and gives back the slots it holds when the column is swept, as it does if what is done with it unwinds.
        let dead = self.column.take(guard)?;
        let buried = delete::BuryOnDrop::new(self.column.pool(), dead);
        Some(buried.memo()?.header.stale_outputs(reading))
    }

    fn discard_memo(
        &self,
        zalsa: &Zalsa<C::DbView>,
        guard: &mut crate::table::column::SlotGuardMut<'_>,
        executor: Option<Id>,
    ) {
        // The memo is buried at the end, and gives back the slots it holds when the column is swept, as it does if what is done with it
        // unwinds.
        let Some(dead) = self.column.take(guard) else {
            return;
        };
        let buried = delete::BuryOnDrop::new(self.column.pool(), dead);
        if let Some(id) = executor {
            let executor = DatabaseKeyIndex::new(self.index.erase(), id);
            zalsa.event(|| crate::Event::new(crate::EventKind::DidDiscard { key: executor }));
            if let Some(memo) = buried.memo() {
                memo.header.remove_outputs(zalsa, executor);
            }
        }
    }

    #[cfg(feature = "salsa_unstable")]
    fn memo_memory_usage(
        &self,
        guard: &crate::table::column::SlotGuard<'_, crate::table::column::Erased>,
        reading: crate::reading::Reading<'_, C::DbView>,
    ) -> Option<crate::database::MemoInfo> {
        use crate::table::memo::Memo as _;
        Some(self.column.get_checked(guard)?.memory_usage(reading))
    }

    #[cfg(feature = "persistence")]
    fn start_recording_replaced_memos(&self) {
        self.deleted_entries.start_recording();
        self.layers
            .recording
            .store(true, std::sync::atomic::Ordering::Release);
    }

    #[cfg(feature = "persistence")]
    fn stop_recording_replaced_memos(&mut self, reading: crate::reading::Reading<'_, C::DbView>) {
        // What was kept is freed now.
        let pools = reading.pools();
        let column = &mut self.column;
        self.deleted_entries
            .stop_recording(|memo| memo.release(column, pools));
        self.layers
            .recording
            .store(false, std::sync::atomic::Ordering::Release);
    }

    #[cfg(feature = "persistence")]
    fn judge_replaced_makers(
        &self,
        access: crate::zalsa::OwnReclamation<'_, '_, C::DbView>,
    ) -> Vec<crate::ingredient::MakerVerdict> {
        self.judge_replaced_struct_makers(access)
    }

    #[cfg(feature = "persistence")]
    fn layer_slots(
        &mut self,
        reading: crate::reading::Reading<'_, C::DbView>,
        created: &crate::hash::FxHashSet<Id<Self::Key>>,
        emptied: Vec<Id<Self::Key>>,
        verdicts: Vec<crate::ingredient::MakerVerdict>,
    ) -> Vec<Id<Self::Key>> {
        let emptied: Vec<Id> = emptied.into_iter().map(Id::erase).collect();
        let created: crate::hash::FxHashSet<Id> = created.iter().map(|id| id.erase()).collect();
        self.layers
            .recording
            .store(false, std::sync::atomic::Ordering::Release);
        let pools = reading.pools();
        let mut slots = layer_slots::MemoSlots::new(self.index.erase(), self.kept_inbox.clone());
        // What the memos were before the flip, for a key that had one then: the first memo replaced for a key is the one that was there before,
        // and the later ones are the flipped state's own steps. A key that got its memo during the flip had none.
        let mut seen = rustc_hash::FxHashSet::default();
        for (id, kept) in self.deleted_entries.take_recorded() {
            let boxed = kept.reclaim(&mut self.column, pools);
            // Not an entry of the layer, it is dropped, which gives its slots back.
            if seen.insert(id)
                && !created.contains(&id)
                && let Some(mut boxed) = boxed
            {
                slots.put(id, Some(boxed.detach(pools)));
            }
        }
        for id in emptied {
            slots.put(id, None);
        }
        let stale = self.take_replaced_struct_makers(reading, &created, verdicts, &mut slots);
        if crate::zalsa::MemoSlotSet::len(&slots) > 0 {
            self.staged_slots
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(slots);
        }
        stale.into_iter().map(Id::of_kind).collect()
    }

    #[cfg(feature = "persistence")]
    fn empty_slots(&self, ids: Vec<Id<Self::Key>>) {
        let ids: Vec<Id> = ids.into_iter().map(Id::erase).collect();
        let mut slots = layer_slots::MemoSlots::new(self.index.erase(), self.kept_inbox.clone());
        for id in ids {
            slots.put(id, None);
        }
        self.staged_slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(slots);
    }

    #[cfg(feature = "persistence")]
    fn take_created_memo_keys(&self) -> Vec<Id<Self::Key>> {
        let result: Vec<layers::Slot> = {
            let mut ids = std::mem::take(
                &mut *self
                    .layers
                    .cold
                    .recorded_created
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            );
            ids.sort_unstable();
            ids.dedup();
            ids
        };
        result.into_iter().map(|id| id.erase().of_kind()).collect()
    }

    fn reset_for_new_revision(
        &mut self,
        table: &mut Table,
        pools: &mut crate::reading::Pools<C::DbView>,
        limits: &Limits,
    ) {
        self.reset(table, pools, limits);
    }

    #[cfg(feature = "persistence")]
    fn touch_memos(&self) {
        self.touched.touch();
    }

    #[cfg(feature = "persistence")]
    fn invalidate_memo(&mut self, access: crate::zalsa::OwnMemo<'_, C::DbView>) {
        access.with_memo(&mut self.column, |memo| memo.header.invalidate());
        self.touched.touch();
    }

    fn debug_name(&self) -> &'static str {
        C::DEBUG_NAME
    }

    fn jar_kind(&self) -> JarKind {
        JarKind::TrackedFn
    }

    fn class(&self) -> crate::leaf::Class {
        crate::leaf::Class::Query
    }

    #[cfg(all(feature = "accumulator", feature = "persistence"))]
    fn accumulated_in<'db, T: crate::zalsa_local::Top<C::DbView>>(
        &'db self,
        db: &'db C::DbView,
        zalsa_local: crate::zalsa_local::Asking<'_, 'db, C::DbView, T>,
        key_index: Id<Self::Key>,
    ) -> crate::accumulator::accumulated_map::ReadAccumulated<'db, C::DbView> {
        let view = db;
        Bound::of_own(db, self).accumulated_map(view, zalsa_local, key_index, db.zalsa().reading())
    }

    #[cfg(feature = "accumulator")]
    fn accumulated<'db, T: crate::zalsa_local::Top<C::DbView>>(
        &'db self,
        db: &'db C::DbView,
        zalsa_local: crate::zalsa_local::Asking<'_, 'db, C::DbView, T>,
        key_index: Id<Self::Key>,
    ) -> crate::accumulator::accumulated_map::ReadAccumulated<'db, C::DbView> {
        let bound = Bound::of_own(db, self);
        bound.accumulated_map(db, zalsa_local, key_index, bound.zalsa().reading())
    }

    fn is_persistable(&self) -> bool {
        C::PERSIST
    }

    #[cfg(feature = "persistence")]
    fn values_in_memory(
        &self,
        inspection: crate::zalsa::IngredientInspection<'_, C::DbView>,
        inputs: Option<&FxHashSet<Id>>,
    ) -> u64 {
        let mut held = 0;
        for id in inspection.keys_matching(self.index, inputs) {
            if let Some(memo) = self.memo_at(inspection, id) {
                held += u64::from(memo.in_memory());
            }
        }
        held
    }

    #[cfg(feature = "persistence")]
    fn drop_value_in_memory(
        &mut self,
        access: crate::zalsa::OwnMemo<'_, C::DbView>,
        include_persisted: bool,
    ) -> bool {
        if C::PERSIST && !include_persisted {
            return false;
        }
        let reading = access.reading();
        access
            .with_memo(&mut self.column, |memo| {
                let held = memo.in_memory();
                if held {
                    memo.drop_in_memory_value(reading);
                }
                held
            })
            .unwrap_or(false)
    }

    #[cfg(feature = "persistence")]
    fn drain_deferred_memos(&mut self, pools: &mut crate::reading::Pools<C::DbView>) -> usize {
        self.sweep_deleted(pools)
    }

    #[cfg(feature = "persistence")]
    fn retire_owned_value(
        &mut self,
        access: crate::zalsa::OwnMemo<'_, C::DbView>,
        #[cfg(feature = "persistence")] batch: Option<
            &mut crate::spill::SpillBatch<'_, <C::DbView as crate::storage_layout::HasJars>::Spill>,
        >,
        report: &mut crate::OwnerRetirementReport,
    ) -> Result<(), crate::ownership::RetireError> {
        self.touched.touch();
        #[cfg(feature = "persistence")]
        let key = access.key();
        let reading = access.reading();
        access
            .with_owned_memo(&mut self.column, |memo, owner_index| {
                let Some(ownership) = memo.header.revisions.ownership(reading) else {
                    return Ok(());
                };
                if !ownership.eligible(owner_index, report) {
                    report.protected += 1;
                    return Ok(());
                }
                if !memo.has_ram_payload() {
                    ownership.detach();
                    return Ok(());
                }
                if !memo.header.can_evict_value(reading) {
                    report.retained += 1;
                    report.refused += 1;
                    return Ok(());
                }
                // Persisted payloads stay resident until the transaction flushes.
                #[cfg(feature = "persistence")]
                if C::PERSIST {
                    report.retained += 1;
                    let Some(batch) = batch else {
                        report.spill_unavailable += 1;
                        return Ok(());
                    };
                    match memo.prepare_spill(key, batch, reading) {
                        Ok(true) => {}
                        Ok(false) => report.spill_failed += 1,
                        Err(error) => {
                            report.spill_failed += 1;
                            return Err(error);
                        }
                    }
                    return Ok(());
                }
                #[cfg(not(feature = "persistence"))]
                let _ = storage;
                memo.drop_in_memory_value(reading);
                report.released += 1;
                Ok(())
            })
            .unwrap_or(Ok(()))
    }

    fn should_serialize(&self, zalsa: &Zalsa<C::DbView>) -> bool {
        if !C::PERSIST {
            #[cfg(all(feature = "persistence", feature = "accumulator"))]
            if zalsa.has_accumulators() {
                if self
                    .layers
                    .has_variants
                    .load(std::sync::atomic::Ordering::Acquire)
                {
                    return true;
                }
                return self.struct_entries(zalsa).any(|entry| {
                    self.get_memo_for_erased(zalsa, entry.key_index())
                        .is_some_and(|memo| {
                            self.should_serialize_contributions(zalsa, entry.key_index(), memo)
                        })
                });
            }
            return false;
        }
        #[cfg(feature = "persistence")]
        if self
            .layers
            .has_variants
            .load(std::sync::atomic::Ordering::Acquire)
            || self
                .layers
                .has_held
                .load(std::sync::atomic::Ordering::Acquire)
        {
            return true;
        }

        // We only serialize the query if there are any memos associated with it.
        for entry in self.struct_entries(zalsa) {
            let memo = self.get_memo_for_erased(zalsa, entry.key_index());

            if memo.is_some_and(|memo| memo.should_serialize()) {
                return true;
            }
        }

        false
    }

    #[cfg(feature = "persistence")]
    fn serialize<'db, S: serde::Serializer>(
        &'db self,
        inspection: crate::zalsa::IngredientInspection<'db, C::DbView>,
        form: crate::blob::Form,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serde::Serialize::serialize(
            &persistence::SerializeIngredient {
                inspection,
                form,
                ingredient: self,
                errors: None,
            },
            serializer,
        )
    }

    #[cfg(feature = "persistence")]
    fn serialize_with_errors<'db, S: serde::Serializer>(
        &'db self,
        inspection: crate::zalsa::IngredientInspection<'db, C::DbView>,
        form: crate::blob::Form,
        errors: &'db crate::save::SaveContext,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serde::Serialize::serialize(
            &persistence::SerializeIngredient {
                inspection,
                form,
                ingredient: self,
                errors: Some(errors),
            },
            serializer,
        )
    }

    #[cfg(feature = "persistence")]
    fn deserialize<'de, D: serde::Deserializer<'de>>(
        &mut self,
        zalsa: crate::zalsa::Decoding<'_, C::DbView>,
        deserializer: D,
    ) -> Result<crate::restore::Restored, D::Error> {
        let form = zalsa.frame().form();
        let deserialize = persistence::DeserializeIngredient {
            zalsa,
            ingredient: self,
            form,
        };

        serde::de::DeserializeSeed::deserialize(deserialize, deserializer)
    }

    #[cfg(feature = "persistence")]
    #[cfg(feature = "persistence")]
    fn take_pending_variants(&self) -> Vec<(Id<Self::Key>, crate::variants::Read<C::DbView>)> {
        let result: Vec<(layers::Slot, _)> = {
            let mut pending = self
                .layers
                .cold
                .pending_variants
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            self.layers
                .has_pending_variants
                .store(false, std::sync::atomic::Ordering::Release);
            std::mem::take(&mut *pending).into_iter().collect()
        };
        result
            .into_iter()
            .map(|(id, v)| (id.erase().of_kind(), v))
            .collect()
    }

    #[cfg(feature = "persistence")]
    fn drain_kept(&self, reading: crate::reading::Reading<'_, C::DbView>) {
        let taken = std::mem::take(
            &mut *self
                .kept_inbox
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        for (id, read, memo) in taken {
            // A kept result that the pools have no room for (`Full`) is dropped: it is reused by nothing, and the query runs.
            let Ok(memo) = memo.attach(reading.pools()) else {
                continue;
            };
            self.keep_variant(id, read, delete::Retained::Owned(memo.into_box()), reading);
        }
    }

    #[cfg(feature = "persistence")]
    fn age_kept(&self, now: u64) -> u64 {
        let mut kept = self
            .variants
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut marked = 0;
        for result in kept.values_mut().flatten() {
            if !std::mem::take(&mut result.used) && result.idle_since.is_none() {
                result.idle_since = Some(now);
                marked += 1;
            }
        }
        if marked > 0 {
            self.touched.touch();
        }
        marked
    }

    #[cfg(feature = "persistence")]
    fn kept_idle_since(&self, into: &mut Vec<Option<u64>>) {
        into.extend(
            self.variants
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .values()
                .flatten()
                .map(|result| result.idle_since),
        );
    }

    #[cfg(feature = "persistence")]
    fn keep_variants(
        &self,
        database: &C::DbView,
        zalsa_local: crate::zalsa_local::Survey<'_, '_, C::DbView>,
        pass: &crate::variants::KeepPass<C::DbView>,
    ) -> (u64, u64) {
        keep::keep_variants(self, database, zalsa_local, pass)
    }
}

impl<C> IngredientImpl<C>
where
    C: Inputs,
{
    #[cfg(feature = "persistence")]
    fn collect_edges(
        &self,
        reader: &crate::zalsa::MemoReader<'_, C::DbView>,
        edge: QueryEdge,
        serialized_edges: &mut FxIndexSet<QueryEdge>,
        flattener: &mut EdgeFlattener,
    ) {
        if let Some((set, closure)) = crate::flatten::leaves_of(reader, edge, flattener) {
            serialized_edges.extend(flattener.edges_of(&set));
            flattener.carried.merge(closure);
        }
    }

    fn flatten_cycle_head(
        &self,
        zalsa: &Zalsa<C::DbView>,
        round: Option<&crate::round::Round<'_, C::DbView>>,
        id: Id<C::StructShape>,
        flattened_input_outputs: &mut FxIndexSet<QueryEdge>,
        seen: &mut FxHashSet<DatabaseKeyIndex>,
    ) {
        flatten_cycle_head_dependencies(
            self,
            zalsa,
            round,
            self.database_key_index(id),
            C::CYCLE_STRATEGY,
            flattened_input_outputs,
            seen,
        );
    }
}

/// The pages of what a policy keeps of the slots of a query, in the page of its memos: the table says where a slot is, and the column of the
/// query has a page there or none.
pub(crate) struct ColumnPages<'a, M: crate::table::memo::Memo, Sh: crate::table::column::Shape> {
    table: &'a Table,
    column: &'a crate::table::column::Column<M, Sh>,
}

impl<M: crate::table::memo::Memo, Sh: crate::table::column::Shape> eviction::Pages
    for ColumnPages<'_, M, Sh>
{
    fn of(&self, slot: u32) -> Option<&crate::table::column::PageVisits> {
        #[cfg(feature = "salsa_unstable")]
        let visits = {
            let pos = self
                .table
                .pos_of(Id::clamped(slot).of_kind::<crate::table::column::Many>())?;
            self.column.visits_at(pos)
        };
        #[cfg(not(feature = "salsa_unstable"))]
        let visits = {
            let _ = (self.table, self.column, slot);
            None
        };
        visits
    }
}

impl<C> IngredientImpl<C>
where
    C: Inputs,
{
    fn reset(
        &mut self,
        table: &mut Table,
        pools: &mut crate::reading::Pools<C::DbView>,
        limits: &Limits,
    ) {
        let reading = pools.reading();
        #[cfg(all(feature = "accumulator", feature = "persistence"))]
        if let Some(reads) = self.contribution_reads.get_mut() {
            reads.clear();
        }
        let (mut nominated, mut dropped, mut no_value, mut refused) = (0_u64, 0_u64, 0_u64, 0_u64);
        let victims = self.eviction.evicted(
            &ColumnPages {
                table: &*table,
                column: &self.column,
            },
            limits,
        );
        for &evict in victims {
            // What was used is what this ingredient recorded, a slot of the table.
            let (_, mut guard) = table.ingredient_and_guard_mut(evict);
            nominated += 1;
            match Self::evict_value_from_memo_for(&mut self.column, &mut guard, reading) {
                memo::Eviction::Dropped => dropped += 1,
                memo::Eviction::NoValue => no_value += 1,
                memo::Eviction::Refused => refused += 1,
            }
        }
        if dropped > 0 {
            self.touched.touch();
        }
        if nominated > 0 {
            crate::tracing::diag!(DEBUG, target: "salsa::eviction",
                ingredient = limits.label_of(C::DEBUG_NAME),
                nominated,
                dropped,
                no_value,
                refused,
                "values evicted"
            );
        }

        self.sweep_deleted(pools);
    }

    /// Drops the memos that were buried, and the allocations that await the pools, each giving back what it holds in `pools`, and says how
    /// many there were. The column is exclusive, so no reader of what is dropped is alive; and a memo that was parked for a layer is
    /// taken out of its slot, so that it can be had as the allocation it was made as.
    fn sweep_deleted(&mut self, pools: &mut crate::reading::Pools<C::DbView>) -> usize {
        #[cfg(feature = "persistence")]
        self.settle_kept();
        #[allow(unused_mut)]
        let mut freed = self
            .column
            .sweep(|memo| <Memo<C> as delete::Retire>::retire(memo, pools));
        #[cfg(feature = "persistence")]
        {
            freed += self.deleted_entries.clear(pools);
        }
        freed
    }

    /// Takes each kept result that is parked in a slot of the column out of it, as the allocation it was made as, which is what a result
    /// is given back from. A slot that is not there holds nothing: the result is kept as what was saved of it, if anything was.
    #[cfg(feature = "persistence")]
    fn settle_kept(&mut self) {
        let variants = self
            .variants
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for kept in variants.values_mut().flatten() {
            if let Some((read, retained)) = kept.held.take()
                && let Some(memo) = retained.settled(&mut self.column)
            {
                kept.held = Some((read, delete::Retained::Owned(memo)));
            }
        }
    }
}

#[cfg(feature = "persistence")]
impl<C> crate::ingredient::PersistIngredient<C::DbView> for IngredientImpl<C>
where
    C: Inputs,
{
    fn unsaved_reads(
        &self,
        zalsa: &Zalsa<C::DbView>,
        input: Id,
    ) -> Option<Vec<crate::zalsa_local::QueryEdge>> {
        if C::PERSIST {
            return None;
        }
        let memo = self.get_memo_for_erased(zalsa, input)?;
        match memo.header.origin(zalsa.reading()) {
            crate::zalsa_local::QueryOriginRef::Derived(edges) => Some(edges.iter().collect()),
            _ => None,
        }
    }
    fn unchanged_since_restore(&self) -> bool {
        !self.touched.is_touched()
    }
    fn touched_by(&self) -> Option<String> {
        self.touched.touched_by()
    }
    fn mark_restored(&self) {
        self.touched.clear();
    }
    #[cfg(feature = "accumulator")]
    fn restored_accumulator_replays(
        &self,
        inspection: crate::zalsa::IngredientInspection<'_, C::DbView>,
    ) -> Vec<Id> {
        let zalsa = inspection.storage();
        if !zalsa.has_accumulators() || self.restored_sets.is_none_or(|sets| sets.count() == 0) {
            return Vec::new();
        }
        let mut replays = Vec::new();
        let mut graph = accumulator_graph::AccumulatorGraph::default();
        for id in inspection.keys(self.index) {
            let Some(memo) = inspection.get(self.database_key_index(id)) else {
                continue;
            };
            if memo
                .header()
                .revisions
                .contributors(zalsa.reading())
                .is_none()
                && !graph.restored_order_is_complete(zalsa, memo.header().origin(zalsa.reading()))
            {
                replays.push(id);
            }
        }
        if !replays.is_empty() {
            crate::tracing::diag!(DEBUG, target: "salsa::persistence", ingredient = C::DEBUG_NAME,
                accumulator_graph_replays = replays.len(),
                "restored memos require replay to recover contributor order");
        }
        replays
    }
    fn spill_persisted(
        &self,
        inspection: crate::zalsa::IngredientInspection<'_, C::DbView>,
        batch: &mut crate::spill::SpillBatch<
            '_,
            <C::DbView as crate::storage_layout::HasJars>::Spill,
        >,
        inputs: Option<&FxHashSet<Id>>,
    ) -> Result<(), crate::SpillWriteError> {
        self.touched.touch();
        {
            if !C::PERSIST {
                return Ok(());
            }
            let reading = inspection.reading();
            for id in inspection.keys_matching(self.index, inputs) {
                let key = self.database_key_index(id);
                if let Some(memo) = self.memo_at(inspection, id) {
                    memo.prepare_spill(key, batch, reading)?;
                }
            }
        }
        #[cfg(not(feature = "persistence"))]
        let _ = (inspection, batch, inputs);
        Ok(())
    }
    fn commit_spill(
        &mut self,
        access: crate::zalsa::OwnMemo<'_, C::DbView>,
        flushed: &mut crate::spill::FlushedSpills,
        counters: &crate::spill::SpillCounters,
    ) -> bool {
        {
            let key = access.key();
            let reading = access.reading();
            access
                .with_memo(&mut self.column, |memo| {
                    memo.commit_spill(key, flushed, counters, reading);
                    !memo.has_ram_payload()
                })
                .unwrap_or(false)
        }
        #[cfg(not(feature = "persistence"))]
        {
            let _ = (access, flushed, counters);
            false
        }
    }
    fn verify_persisted_by_closure<T: crate::zalsa_local::Top<C::DbView>>(
        &self,
        own: &C::DbView,
        mut zalsa_local: crate::zalsa_local::Asking<'_, '_, C::DbView, T>,
    ) {
        // Flattened value dependencies cannot update accumulator summaries. Use
        // native verification without running queries when accumulators are enabled.
        #[cfg(feature = "accumulator")]
        if own.zalsa().has_accumulators() {
            crate::tracing::diag!(DEBUG, target: "salsa::persistence", ingredient = C::DEBUG_NAME, strategy = "native_accumulators", "verification preserves the accumulator contributor graph");
            crate::ingredient::PersistIngredient::verify_persisted(
                self,
                own,
                zalsa_local.reborrow_reading(),
                0,
                1,
            );
            return;
        }
        persistence::verify_by_closure(self, own, zalsa_local);
    }
    fn verify_persisted<W: crate::zalsa_local::Walks, T: crate::zalsa_local::Top<C::DbView>>(
        &self,
        db: &C::DbView,
        mut zalsa_local: crate::zalsa_local::Walking<'_, '_, C::DbView, W, T>,
        part: usize,
        parts: usize,
    ) {
        let zalsa = db.zalsa();
        if !C::PERSIST {
            return;
        }
        let own = db;
        let started = std::time::Instant::now();
        let (mut memos, mut current, mut unchanged, mut changed) = (0u64, 0u64, 0u64, 0u64);
        for entry in self.struct_entries(zalsa) {
            let Some(memo) = self.get_memo_for_erased(zalsa, entry.key_index()) else {
                continue;
            };
            let verified_at = memo.header.verified_at.load();
            if !memo.should_serialize() {
                continue;
            }
            // A memo belongs to the part its key says, and not the part its place in a count says: verifying makes memos
            // (a query that runs makes the memos of what it asks), so the memos one part sees are not the ones another did,
            // and a count shifts: a memo that no part counted as its own was never verified.
            if usize::try_from(
                entry.key_index().as_bits() % u64::try_from(parts.max(1)).unwrap_or(1),
            )
            .unwrap_or(0)
                != part
            {
                continue;
            }
            memos += 1;
            if memo.header.is_verified_at(zalsa.current_revision()) {
                current += 1;
                continue;
            }
            // Verifying marks the memo verified now if nothing it depends on changed; if
            // something did, the query runs again and its memo is replaced.
            match Self::maybe_changed_after(
                Bound::of_own(own, self),
                db,
                zalsa_local.reborrow(),
                entry.key_index(),
                verified_at,
            ) {
                VerifyResult::Changed => changed += 1,
                VerifyResult::Unchanged { .. } => unchanged += 1,
            }
        }
        if memos > 0 {
            crate::tracing::diag!(DEBUG, target: "salsa::persistence",
                ingredient = C::DEBUG_NAME,
                part,
                parts,
                memos,
                already_current = current,
                unchanged_after_walking = unchanged,
                changed_and_run_again = if W::RUNS_QUERIES { changed } else { 0 },
                changed_and_left = if W::RUNS_QUERIES { 0 } else { changed },
                micros = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX),
                "verified the persisted memos before they are saved"
            );
        }
    }
    fn unverified_persisted(
        &self,
        zalsa: &Zalsa<C::DbView>,
        into: &mut Vec<crate::DatabaseKeyIndex>,
    ) {
        if !C::PERSIST {
            return;
        }
        let current = zalsa.current_revision();
        for entry in self.struct_entries(zalsa) {
            if self
                .get_memo_for_erased(zalsa, entry.key_index())
                .is_some_and(|memo| memo.should_serialize() && !memo.header.is_verified_at(current))
            {
                into.push(self.database_key_index(entry.key_index()));
            }
        }
    }
    fn verify_persisted_key(
        &self,
        db: &C::DbView,
        zalsa_local: crate::zalsa_local::Survey<'_, '_, C::DbView>,
        input: Id,
    ) {
        let zalsa = db.zalsa();
        let Some(input_ingredient) = zalsa.memo_key_input(self.database_key_index(input)) else {
            return;
        };
        if !zalsa
            .ingredient_at(input_ingredient)
            .prepare_memo_key(input)
        {
            return;
        }
        let Some(memo) = self.get_memo_for_erased(zalsa, input) else {
            return;
        };
        let verified_at = memo.header.verified_at.load();
        // What another's walk went through is current by now.
        if !memo.should_serialize() || memo.header.is_verified_at(zalsa.current_revision()) {
            return;
        }
        let own = db;
        Self::maybe_changed_after(
            Bound::of_own(own, self),
            db,
            zalsa_local,
            input,
            verified_at,
        );
    }
    fn all_verified_now(&self, zalsa: &Zalsa<C::DbView>) -> bool {
        if !C::PERSIST {
            return true;
        }
        let current = zalsa.current_revision();
        for entry in self.struct_entries(zalsa) {
            let memo = self.get_memo_for_erased(zalsa, entry.key_index());
            if let Some(memo) = memo
                && memo.should_serialize()
                && !memo.header.is_verified_at(current)
                // Nor is it one the last state's bytes still describe: not read since a write of a lower durability than its own,
                // which a verification would find nothing in either.
                && !memo.bytes_hold_at(zalsa)
            {
                // Said for the first, so that a save that cannot reuse the last state's encoding says which memo kept it from doing so, and how it stands.
                crate::tracing::diag!(DEBUG, target: "salsa::persistence",
                    ingredient = C::DEBUG_NAME,
                    key = entry.key_index().as_bits(),
                    verified_at = ?memo.header.verified_at.load(),
                    current = ?current,
                    requires_reexecution = memo.header.revisions.out_of_date(std::sync::atomic::Ordering::Acquire),
                    from_state = memo.is_from_state(),
                    "a persisted memo is not verified as of this revision, so the ingredient is encoded again"
                );
                return false;
            }
        }
        true
    }
    fn copy_restore_configuration(&self, target: &mut Self) {
        target.eviction = C::Eviction::new(self.eviction_capacity);
        target.eviction_capacity = self.eviction_capacity;
    }
}

#[cfg(all(feature = "persistence", feature = "accumulator"))]
impl<C: Inputs> IngredientImpl<C> {
    fn should_serialize_contributions(
        &self,
        zalsa: &Zalsa<C::DbView>,
        id: Id,
        memo: &Memo<C>,
    ) -> bool {
        (memo.header.revisions.accumulated(zalsa.reading()).is_some()
            || zalsa.cutoff_of(self.index.erase()).is_some()
            || memo
                .header
                .tracked_output_ids(zalsa.reading())
                .next()
                .is_some())
            && accumulator_graph::AccumulatorGraph::can_save_producer(
                zalsa,
                self.database_key_index(id),
                &memo.header,
            )
    }
}

fn flatten_cycle_head_dependencies<Db: Database>(
    ingredient: &impl crate::ingredient::Ingredient<Db>,
    zalsa: &Zalsa<Db>,
    round: Option<&crate::round::Round<'_, Db>>,
    database_key_index: DatabaseKeyIndex,
    cycle_recovery_strategy: CycleRecoveryStrategy,
    flattened_input_outputs: &mut FxIndexSet<QueryEdge>,
    seen: &mut FxHashSet<DatabaseKeyIndex>,
) {
    let Some(found) = ingredient.memo_in(zalsa, round, database_key_index.key_index().of_kind())
    else {
        return;
    };

    // Only flatten dependencies of what a round holds, because only those contain cyclic dependencies.
    let memo_header = match found {
        Found::Settled(_) => {
            flattened_input_outputs.insert(QueryEdge::input(database_key_index));
            return;
        }
        Found::Unsettled(memo) => memo.header(),
    };

    // There's nothing to do if we've visited this query before.
    if !seen.insert(database_key_index) {
        return;
    }

    let inputs = memo_header.origin(zalsa.reading()).inputs();

    match cycle_recovery_strategy {
        // Queries with cycle handling already flattened their own dependencies when completing
        // the query. Cycle participants commonly share most of those inputs, often in long
        // contiguous runs, so compare by ordered index to avoid a hash-table lookup for every
        // edge. On a mismatch, `insert_full` preserves insertion order and resynchronizes the
        // expected index.
        CycleRecoveryStrategy::FallbackImmediate | CycleRecoveryStrategy::Fixpoint => {
            let mut expected_index = 0;
            for input in inputs.map(QueryEdge::input) {
                if flattened_input_outputs.get_index(expected_index) == Some(&input) {
                    expected_index += 1;
                } else {
                    let (index, _) = flattened_input_outputs.insert_full(input);
                    expected_index = index + 1;
                }
            }
        }
        // For regular queries, recurse
        CycleRecoveryStrategy::Panic => {
            for input in inputs {
                let ingredient = zalsa.ingredient_at(input.ingredient_index());
                let flattened = ingredient.flatten_cycle_head_dependencies(
                    round,
                    input.key_index(),
                    flattened_input_outputs,
                    seen,
                );
                debug_assert!(
                    flattened,
                    "an edge to {ingredient:?} that nothing can depend on"
                );
            }
        }
    }
}

impl<C> std::fmt::Debug for IngredientImpl<C>
where
    C: Configuration,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(std::any::type_name::<Self>())
            .field("index", &self.index)
            .finish()
    }
}

#[cfg(feature = "persistence")]
mod save;
#[cfg(feature = "persistence")]
mod persistence {
    use super::{Configuration, IngredientImpl, Memo, MemoHeader, Shown};
    use crate::Database;
    use crate::flatten::{Dependency, EdgeFlattener, LeafSet, Runs};
    use crate::hash::FxHashMap;

    use crate::sync::Arc;
    use crate::zalsa::Zalsa;
    use crate::zalsa_local::persistence::PersistentQueryOrigin;
    use crate::zalsa_local::{QueryEdge, QueryOriginRef};

    use serde::de;
    use serde::ser::SerializeMap;

    /// The key of the entry of a memo: `ingredient:key`, both in decimal.
    ///
    /// Written by hand, not with `format!`, because it runs once for every memo saved.
    pub(super) fn entry_key(ingredient: u32, key: u64) -> String {
        fn push_decimal(out: &mut String, mut n: u64) {
            let mut digits = [0u8; 20];
            let mut at = digits.len();
            loop {
                at -= 1;
                digits[at] = b'0' + (n % 10) as u8;
                n /= 10;
                if n == 0 {
                    break;
                }
            }
            for &digit in &digits[at..] {
                out.push(char::from(digit));
            }
        }
        // Up to 10 digits, a colon, and up to 20 digits.
        let mut text = String::with_capacity(31);
        push_decimal(&mut text, u64::from(ingredient));
        text.push(':');
        push_decimal(&mut text, key);
        text
    }

    pub(super) struct SerializeIngredient<'db, C, Db: Database>
    where
        C: super::Inputs,
    {
        pub inspection: crate::zalsa::IngredientInspection<'db, Db>,
        /// The form the entries are saved in, which the state being saved says.
        pub form: crate::blob::Form,
        pub ingredient: &'db IngredientImpl<C>,
        pub errors: Option<&'db crate::save::SaveContext>,
    }

    /// What a memo's origin is saved as: the sets its non-persisted dependencies reach (each
    /// kept once, whoever refers to it) and the edges of its own.
    pub(super) enum Flat {
        Assigned(crate::key::DatabaseKeyIndex),
        Derived(Vec<LeafSet>, Box<[QueryEdge]>),
        DerivedUntracked(Vec<LeafSet>, Box<[QueryEdge]>),
    }

    /// The dependencies of a query, flattened down to the base inputs.
    pub(super) fn flat_of<Db: Database>(
        zalsa: &Zalsa<Db>,
        reader: &crate::zalsa::MemoReader<'_, Db>,
        header: &super::memo::MemoHeader<Db>,
        flattener: &mut EdgeFlattener,
    ) -> Flat {
        match header.origin(zalsa.reading()) {
            QueryOriginRef::Derived(edges) => {
                let (sets, own, _) = flatten_memo(reader, edges, flattener, true);
                Flat::Derived(sets, own)
            }
            QueryOriginRef::DerivedUntracked(edges) => {
                let (sets, own, _) = flatten_memo(reader, edges, flattener, true);
                Flat::DerivedUntracked(sets, own)
            }
            QueryOriginRef::Assigned(key) => {
                let dependency = zalsa.ingredient_at(key.ingredient_index());
                assert!(
                    dependency.is_persistable(),
                    "specified query `{}` must be persistable",
                    dependency.debug_name()
                );
                Flat::Assigned(key)
            }
        }
    }

    impl<C, Db: Database> serde::Serialize for SerializeIngredient<'_, C, Db>
    where
        C: super::Inputs<DbView = Db>,
    {
        fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
        where
            S: serde::Serializer,
        {
            let Self {
                ingredient,
                inspection,
                form,
                errors,
            } = self;
            let mut writer_of_entries = crate::blob::Writer::new(*form);
            // What the value of each memo is encoded into before its entry is written: the same buffer for each, so it is not grown from nothing for each.
            let mut scratch = Vec::new();
            let reader = crate::zalsa::MemoReader::snapshot(inspection);
            let zalsa = reader.storage();

            // The memos that are saved, as the key each is saved under.
            let memo_of = |entry: &crate::key::DatabaseKeyIndex| {
                ingredient
                    .get_memo_for_erased(zalsa, entry.key_index())
                    .filter(|memo| {
                        if C::PERSIST {
                            memo.should_serialize()
                        } else {
                            #[cfg(feature = "accumulator")]
                            {
                                ingredient.should_serialize_contributions(
                                    zalsa,
                                    entry.key_index(),
                                    memo,
                                )
                            }
                            #[cfg(not(feature = "accumulator"))]
                            {
                                false
                            }
                        }
                    })
            };
            let mut looking = super::save::Looking::new(
                &reader,
                C::DEBUG_NAME,
                ingredient.index.erase(),
                ingredient.restored_sets,
            );
            let mut met: Vec<&Memo<C>> = Vec::new();
            for entry in ingredient.struct_entries(zalsa) {
                let Some(memo) = memo_of(&entry) else {
                    continue;
                };
                looking.look(entry, &memo.header, memo.save_facts(zalsa));
                met.push(memo);
            }
            let super::save::Tabled {
                looked,
                table_taken,
                appended,
                table,
                set_edges,
                after_localize,
            } = looking.finish(zalsa.reading()).tabled(zalsa, C::DEBUG_NAME);
            let super::save::Looked {
                order,
                keys,
                clean,
                shares,
                mut flattener,
                started,
                before,
                plan,
                keeping,
                numbers,
                restored_count,
                added,
                made_seen,
                after_restored_sets,
                by_kind,
                own_edges,
                count,
                looking,
                accumulator_payload_replays,
                accumulator_graph_replays,
                counts,
                after_memos,
                not_kept: _,
                ordering,
            } = looked;
            let items: Vec<(String, &Memo<C>, bool)> = order
                .iter()
                .zip(keys)
                .zip(clean)
                .map(|((&entry, key), clean)| (key, met[entry], clean))
                .collect();
            // The table of sets is the last state's when no set is new: the sets it had, in the order it had them, are what its universe was made from. It is taken
            // with the chunk it is in, and not made and written again, when that chunk is the plan's first and the memos that share it hold.

            // The memos, and the list of edges and the sets they refer to.
            let mut kept = ingredient
                .variants
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let held = ingredient
                .layers
                .cold
                .held
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut map = serializer.serialize_map(Some(count + 2 + kept.len() + held.len()))?;
            // The list of edges the sets are positions in, then the sets.
            super::save::write_table(
                &mut map,
                &mut writer_of_entries,
                table.as_ref(),
                table_taken.as_ref(),
                appended.as_ref(),
                zalsa.save_shape().packing(),
            )?;
            let after_table = started.elapsed();
            // Second pass: each memo, with its origin as the sets are numbered, and for each run of
            // memos that is a chunk of the last state and as it was, the chunk and not the memos.
            // The rows the values of these memos may name parts as: the database's, which is saved after them.
            let rows = crate::rows::RowsIngredient::table_of(zalsa);
            let rows = (zalsa.save_shape().rows() == crate::save_shape::Rows::Made).then_some(rows);
            let steps = super::save::steps(
                plan.as_deref().filter(|_| keeping.is_some()),
                table_taken.as_ref(),
                &items
                    .iter()
                    .map(|item| (item.0.as_str(), item.2))
                    .collect::<Vec<_>>(),
            );
            // Flattening a memo that is written, making its origin, and encoding and writing the entry.
            let mut writer = super::save::Writer::new(numbers, made_seen, keeping);
            let mut writing = [std::time::Duration::ZERO; 3];
            let mut write = |map: &mut S::SerializeMap,
                             key: &str,
                             memo: &Memo<C>,
                             clean: bool|
             -> Result<(), S::Error> {
                let origin = writer.origin(zalsa, &reader, &mut flattener, &memo.header, clean);
                let lap = std::time::Instant::now();
                let replay =
                    memo.accumulator_replay_for_save(&reader, &mut flattener, zalsa.reading());
                let mapped = memo.with_origin(
                    origin,
                    memo.counts_as_current(zalsa),
                    replay.is_some(),
                    *errors,
                    zalsa,
                    rows.as_ref(),
                );
                #[cfg(feature = "accumulator")]
                let mapped = {
                    // A saved query keeps its ordered contributors only for what it reads through queries that are
                    // not saved: without one the snapshot would be made and dropped.
                    let contributors = (!C::PERSIST
                        || crate::function::accumulator_graph::reads_unsaved_query(
                            zalsa,
                            memo.header.revisions.accumulator_origin(zalsa.reading()),
                        ))
                    .then(|| {
                        flattener.accumulator_graph.snapshot_inputs(
                            &reader,
                            &memo.header,
                            zalsa.reading(),
                        )
                    })
                    .flatten()
                    .filter(|edges| {
                        !C::PERSIST
                            || edges.iter().any(|edge| {
                                !zalsa
                                    .ingredient_at(edge.key().ingredient_index())
                                    .is_persistable()
                            })
                    });
                    mapped.with_contributors(contributors)
                };
                writing[1] += lap.elapsed();
                let lap = std::time::Instant::now();
                let written = mapped.encode(&mut scratch).and_then(|encoded| {
                    writer_of_entries.entry(map, key, &encoded, |source| {
                        crate::save::encode_error(
                            *errors,
                            crate::SaveErrorKind::Memo {
                                query: C::DEBUG_NAME,
                            },
                            source,
                        )
                    })
                });
                writing[2] += lap.elapsed();
                written
            };
            for step in &steps.list {
                match *step {
                    super::save::Step::Write(at) => {
                        let (key, memo, clean) = &items[at];
                        write(&mut map, key, memo, *clean)?;
                    }
                    super::save::Step::Reuse(index) => {
                        map.serialize_entry(
                            &format!("{}{index}", crate::chunks::REUSED_PREFIX),
                            &(),
                        )?;
                    }
                }
            }
            writing[0] = writer.flattening;
            let (reused_chunks, reused_memos) = (steps.reused_chunks, steps.reused_memos);

            let after_written = started.elapsed();

            // The kept results (see `crate::variants`), an entry for each key and in the order of the keys, so that they are cut and taken from the last state as the
            // memos are. Each result is the bytes it has, and is encoded only when it has none.
            let pool = self.ingredient.column.pool();
            let mut results: crate::function::KeptResults<'_, C::DbView, Memo<C>> = kept
                .iter_mut()
                .map(|(&id, of_key)| {
                    let refs = of_key
                        .iter_mut()
                        .map(|result| super::save::KeptRef {
                            held: result
                                .held
                                .as_ref()
                                .and_then(|(read, memo)| Some((read, memo.get(pool)?))),
                            saved: &mut result.saved,
                            idle_since: result.idle_since,
                        })
                        .collect();
                    (id, refs)
                })
                .collect();
            let native_only_variants =
                super::save::write_kept(&mut map, *errors, C::DEBUG_NAME, zalsa, &mut results)?;
            drop(results);

            // The held structs (see `held`), an entry for each key in the order of the keys.
            super::save::write_held(&mut map, &held)?;
            let after_kept = started.elapsed();
            if count > 0 {
                let [clean_memos, not_clean_in_memory, not_clean_other] = counts;
                SaveReport {
                    ingredient: C::DEBUG_NAME,
                    memos: count,
                    accumulator_payload_replays,
                    accumulator_graph_replays,
                    native_only_variants,
                    restored_count,
                    added: added.len(),
                    table_taken: table_taken.is_some(),
                    set_edges,
                    own_edges,
                    before,
                    flattener: &flattener,
                    table: table.as_ref(),
                    reused_chunks,
                    reused_memos,
                    planned_chunks: plan.as_ref().map_or(0, |plan| plan.len() as u64),
                    keeping: keeping.is_some(),
                    clean_memos,
                    not_clean_in_memory,
                    not_clean_other,
                    by_kind: &by_kind,
                    started,
                    after_restored_sets,
                    after_memos,
                    after_localize,
                    after_table,
                    after_written,
                    after_kept,
                    looking,
                    ordering,
                    writing,
                }
                .say();
            }
            if shares {
                zalsa.return_save_flattener(flattener);
            }

            map.end()
        }
    }

    impl<C: super::Inputs> super::save::VariantMemo<C::DbView> for Memo<C> {
        fn encode(
            &self,
            zalsa: &Zalsa<C::DbView>,
            errors: Option<&crate::save::SaveContext>,
            read: &crate::variants::Read<C::DbView>,
            parts: super::save::VariantParts,
        ) -> Result<Vec<u8>, rmp_serde::encode::Error> {
            let super::save::VariantParts {
                said,
                edges,
                #[cfg(feature = "accumulator")]
                contributors,
                replays,
            } = parts;
            // A kept variant is decoded when its key is looked at, apart from the table: it is written in full.
            let memo = self.with_origin(
                PersistentQueryOrigin::shared_derived(Vec::new(), edges),
                self.counts_as_current(zalsa),
                replays,
                errors,
                zalsa,
                None,
            );
            #[cfg(feature = "accumulator")]
            let memo = memo.with_contributors(contributors);
            #[cfg(feature = "accumulator")]
            let memo = memo.with_contribution_snapshot(read.contribution_snapshot.clone());
            // Old variants use a two-element tuple. Append value guards
            // only for creators; revision stamps must not cross a restart.
            let mut scratch = Vec::new();
            let memo = memo.encode::<rmp_serde::encode::Error>(&mut scratch)?;
            match &read.outputs {
                Some(outputs) => rmp_serde::to_vec(&(said, memo, outputs.saved_fingerprints())),
                None => rmp_serde::to_vec(&(said, memo)),
            }
        }
    }

    /// What a save of the memos of one ingredient did, for the messages that say so: data only, so that saying it is not
    /// compiled for each query.
    struct SaveReport<'a> {
        ingredient: &'static str,
        memos: usize,
        accumulator_payload_replays: u64,
        accumulator_graph_replays: u64,
        native_only_variants: u64,
        restored_count: usize,
        added: usize,
        table_taken: bool,
        set_edges: u64,
        own_edges: u64,
        before: crate::flatten::FlattenStats,
        flattener: &'a EdgeFlattener,
        table: Option<&'a crate::flatten::LocalSets>,
        reused_chunks: u64,
        reused_memos: u64,
        planned_chunks: u64,
        keeping: bool,
        clean_memos: u64,
        not_clean_in_memory: u64,
        not_clean_other: u64,
        by_kind: &'a std::collections::BTreeMap<&'static str, u64>,
        started: std::time::Instant,
        after_restored_sets: std::time::Duration,
        after_memos: std::time::Duration,
        after_localize: std::time::Duration,
        after_table: std::time::Duration,
        after_written: std::time::Duration,
        after_kept: std::time::Duration,
        looking: [std::time::Duration; 2],
        ordering: std::time::Duration,
        writing: [std::time::Duration; 3],
    }

    impl SaveReport<'_> {
        #[cold]
        #[inline(never)]
        fn say(&self) {
            let &Self {
                ingredient,
                memos: count,
                accumulator_payload_replays,
                accumulator_graph_replays,
                native_only_variants,
                restored_count,
                added,
                table_taken,
                set_edges,
                own_edges,
                before,
                flattener,
                table,
                reused_chunks,
                reused_memos,
                planned_chunks,
                keeping,
                clean_memos,
                not_clean_in_memory,
                not_clean_other,
                by_kind,
                started,
                after_restored_sets,
                after_memos,
                after_localize,
                after_table,
                after_written,
                after_kept,
                looking,
                ordering,
                writing,
            } = self;
            let stats = flattener.stats();
            // Of what is written: none when the table is taken.
            let held_runs: u64 = table
                .iter()
                .flat_map(|(_, table)| table.iter())
                .map(|set| set.len() as u64)
                .sum();
            #[cfg(feature = "statistics")]
            crate::statistics::note_breadth(ingredient, flattener.breadth(12));
            #[cfg(feature = "statistics")]
            crate::statistics::note_save_phases(
                ingredient,
                format!(
                    "restored sets {}, flattening memos {} (flattening {}, replays {}, ordering them {}), localizing {} ({}), table {}, writing memos {} (flattening {}, origins {}, entries {}), kept {} ms",
                    after_restored_sets.as_millis(),
                    (after_memos - after_restored_sets).as_millis(),
                    looking[0].as_millis(),
                    looking[1].as_millis(),
                    ordering.as_millis(),
                    (after_localize - after_memos).as_millis(),
                    flattener.take_localize_micros(),
                    (after_table - after_localize).as_millis(),
                    (after_written - after_table).as_millis(),
                    writing[0].as_millis(),
                    writing[1].as_millis(),
                    writing[2].as_millis(),
                    (after_kept - after_written).as_millis(),
                ),
            );
            crate::tracing::diag!(INFO, target: "salsa::persistence",
                ingredient = ingredient,
                memos = count,
                // These memos must reconstruct native accumulator side outputs
                // on restore, even if their return values are unchanged.
                accumulator_payload_replays,
                accumulator_graph_replays,
                native_only_variants,
                sets = restored_count + added,
                table_taken,
                set_edges,
                set_runs = held_runs,
                own_edges,
                walked = stats.walked - before.walked,
                reused = stats.reused - before.reused,
                incomplete = stats.incomplete - before.incomplete,
                universe = table.as_ref().map_or(0, |(universe, _)| universe.len() as u64),
                distinct_sets = restored_count + added,
                held_runs,
                held_bytes = held_runs * 8,
                widest_set_runs = table.iter().flat_map(|(_, table)| table.iter()).map(|set| set.len() as u64).max().unwrap_or(0),
                kept_results = flattener.kept(),
                reused_chunks,
                reused_memos,
                planned_chunks,
                keeping,
                clean_memos,
                // Not as the state had them, and why: they ran again (the value is in memory, even when it is what it was), or
                // they are not what a restore made of them for another reason, such as having been spilled.
                not_clean_in_memory,
                not_clean_other,
                breadth = flattener.breadth(8),
                reads_themselves = flattener.direct(8),
                kinds = ?by_kind,
                micros_restored_sets = u64::try_from(after_restored_sets.as_micros()).unwrap_or(u64::MAX),
                micros_flattening_memos = u64::try_from((after_memos - after_restored_sets).as_micros()).unwrap_or(u64::MAX),
                micros_flattening = u64::try_from(looking[0].as_micros()).unwrap_or(u64::MAX),
                micros_replays = u64::try_from(looking[1].as_micros()).unwrap_or(u64::MAX),
                micros_ordering = u64::try_from(ordering.as_micros()).unwrap_or(u64::MAX),
                micros_writing_flattening = u64::try_from(writing[0].as_micros()).unwrap_or(u64::MAX),
                micros_writing_origins = u64::try_from(writing[1].as_micros()).unwrap_or(u64::MAX),
                micros_writing_entries = u64::try_from(writing[2].as_micros()).unwrap_or(u64::MAX),
                micros_localizing = u64::try_from((after_localize - after_memos).as_micros()).unwrap_or(u64::MAX),
                micros_table = u64::try_from((after_table - after_localize).as_micros()).unwrap_or(u64::MAX),
                micros_writing_memos = u64::try_from((after_written - after_table).as_micros()).unwrap_or(u64::MAX),
                micros_writing_kept = u64::try_from((after_kept - after_written).as_micros()).unwrap_or(u64::MAX),
                micros = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX),
                "flattened the dependencies of the persisted memos"
            );
        }
    }

    /// The origin a memo is saved with when it is as the last state had it: the sets it refers to are the positions in the table that
    /// the last state had, which its edges say, and the rest of its edges are the persisted ones it had (a watermark where the
    /// input rarely changes). `None` if an edge is something else, which a restored memo has not, and is flattened as any is.
    pub(super) fn kept_origin<Db: Database>(
        zalsa: &Zalsa<Db>,
        header: &super::memo::MemoHeader<Db>,
        saved: crate::flatten::SavedSets,
    ) -> Option<PersistentQueryOrigin> {
        let (edges, untracked) = match header.origin(zalsa.reading()) {
            QueryOriginRef::Derived(edges) => (edges, false),
            QueryOriginRef::DerivedUntracked(edges) => (edges, true),
            QueryOriginRef::Assigned(_) => return None,
        };
        let mut sets: Vec<u32> = Vec::new();
        let mut own: crate::hash::FxIndexSet<QueryEdge> = Default::default();
        for edge in edges {
            match edge.dependency() {
                Dependency::Watermark => {
                    own.insert(edge);
                }
                Dependency::Set(id) => {
                    let local = saved.local(id.number())?;
                    if !sets.contains(&local) {
                        sets.push(local);
                    }
                }
                Dependency::Read(edge) => {
                    let dependency = zalsa.ingredient_at(edge.key().ingredient_index());
                    if !dependency.is_persistable() {
                        return None;
                    }
                    own.insert(if dependency.watermarked(edge.key().key_index()) {
                        QueryEdge::watermark()
                    } else {
                        edge
                    });
                }
            }
        }
        let own: Box<[QueryEdge]> = own.into_iter().collect();
        Some(if untracked {
            PersistentQueryOrigin::shared_derived_untracked(sets, own)
        } else {
            PersistentQueryOrigin::shared_derived(sets, own)
        })
    }

    /// Flatten the dependency edges of one memo: the sets its non-persisted dependencies
    /// reach, and the edges of its own.
    ///
    /// The reader supplies protected memo access throughout the traversal.
    fn flatten_memo<Db: Database>(
        reader: &crate::zalsa::MemoReader<'_, Db>,
        edges: crate::zalsa_local::QueryEdges<'_>,
        flattener: &mut EdgeFlattener,
        _preserve_contributors: bool,
    ) -> (Vec<LeafSet>, Box<[QueryEdge]>, crate::flatten::Closure) {
        let zalsa = reader.storage();
        let mut sets: Vec<LeafSet> = Vec::new();
        let mut own = std::mem::take(&mut flattener.own);
        own.clear();
        let mut closure = crate::flatten::Closure::nothing();
        flattener.met_no_memo = false;
        flattener.carried = crate::flatten::Closure::nothing();

        for edge in edges {
            let edge = match edge.dependency() {
                // A memo restored and saved again still has its watermark.
                Dependency::Watermark => {
                    own.insert(edge);
                    continue;
                }
                // And the sets it refers to, which are saved as the sets they were.
                Dependency::Set(id) => {
                    // A set that this storage does not have is a read that cannot be seen.
                    let Some(shared) = zalsa.restored_set(id) else {
                        flattener.met_no_memo = true;
                        continue;
                    };
                    let set = flattener.restored_set(id, shared);
                    if !sets.iter().any(|known| Arc::ptr_eq(known, &set)) {
                        sets.push(set);
                    }
                    continue;
                }
                Dependency::Read(edge) => edge,
            };

            let dependency = zalsa.ingredient_at(edge.key().ingredient_index());

            if dependency.is_persistable() {
                // If the dependency will be serialized, we can serialize the edge directly (or
                // the watermark, for an input that rarely changes).
                own.insert(if dependency.watermarked(edge.key().key_index()) {
                    QueryEdge::watermark()
                } else {
                    edge
                });
            } else if dependency.is_function() {
                if let Some((set, below)) = crate::flatten::leaves_of(reader, edge, flattener) {
                    closure.merge(below);
                    if !sets.iter().any(|known| Arc::ptr_eq(known, &set)) {
                        sets.push(set);
                    }
                }
                // The shared sets validate values, but their order cannot serve
                // as a contributor graph. Keep ordered persisted boundaries of
                // transparent forwarding queries in the explicit edge lane.
                #[cfg(feature = "accumulator")]
                if _preserve_contributors
                    && zalsa.has_accumulators()
                    && edge.kind() == crate::zalsa_local::QueryEdgeKind::Input
                    && let Some(inputs) = flattener
                        .accumulator_graph
                        .transparent_inputs(reader, edge.key())
                {
                    own.extend(inputs.iter().copied());
                }
            } else {
                // Otherwise, serialize the minimum edges necessary to cover the dependency.
                if !dependency.collect_minimum_serialized_edges(reader, edge, &mut own, flattener) {
                    // Nothing makes an edge to what a query cannot read: what cannot be flattened is not trusted.
                    debug_assert!(
                        false,
                        "an edge to {dependency:?} that nothing can depend on"
                    );
                    closure.trusted = false;
                    continue;
                }
            }
        }

        closure.merge(std::mem::replace(
            &mut flattener.carried,
            crate::flatten::Closure::nothing(),
        ));
        if std::mem::take(&mut flattener.met_no_memo) {
            closure.trusted = false;
        }
        // Read, and then emptied: `drain(..)` of the set works out how to take out a part of its table, and this is all of it.
        let edges = own.iter().copied().collect();
        own.clear();
        flattener.own = own;
        (sets, edges, closure)
    }

    /// The proof that nothing a memo read changed after it was verified, as its sets and its own edges show: only the walk of the
    /// sets below makes one.
    struct Closed<'h, Db: Database>(&'h MemoHeader<Db>);

    impl<'h, Db: Database> Shown<'h, Db> for Closed<'h, Db> {
        fn header(self) -> &'h MemoHeader<Db> {
            self.0
        }
    }

    /// Verify the persisted memos of `ingredient` that what flattening them sees is enough to
    /// verify: none of the inputs in their sets, and none of the queries between, changed after
    /// they were verified, and what they read could all be seen. It is the walk the save does to
    /// flatten, once, in place of a walk through everything each memo reads for every memo.
    pub(super) fn verify_by_closure<
        C: super::Inputs<DbView = Db>,
        Db: Database,
        T: crate::zalsa_local::Top<Db>,
    >(
        ingredient: &IngredientImpl<C>,
        database: &Db,
        mut zalsa_local: crate::zalsa_local::Asking<'_, '_, Db, T>,
    ) {
        if !C::PERSIST {
            return;
        }
        let reader = crate::zalsa::MemoReader::current(database);
        let zalsa = reader.storage();
        let started = std::time::Instant::now();
        let current = zalsa.current_revision();
        let mut flattener = EdgeFlattener::default();
        flattener.owner = Some(ingredient.index.erase());
        // Whether each set has an edge that may have changed after a revision: found once for all
        // the memos that share the set.
        let mut unchanged: FxHashMap<(*const Runs, crate::Revision), bool> = FxHashMap::default();
        // And of the edges of the sets, which are in many.
        let mut known = crate::flatten::UnchangedSince::default();
        let (mut memos, mut by_closure) = (0u64, 0u64);
        let (mut walking, mut checking) = (std::time::Duration::ZERO, std::time::Duration::ZERO);
        for key in reader.keys(ingredient.index) {
            let Some(memo) = reader.get_of(ingredient, key) else {
                continue;
            };
            let verified_at = memo.header.verified_at.load();
            if !memo.should_serialize()
                || verified_at == current
                || memo
                    .header
                    .revisions
                    .out_of_date(std::sync::atomic::Ordering::Acquire)
            {
                continue;
            }
            memos += 1;
            let QueryOriginRef::Derived(edges) = memo.header.origin(zalsa.reading()) else {
                continue;
            };
            let lap = std::time::Instant::now();
            let (sets, own, closure) = flatten_memo(&reader, edges, &mut flattener, false);
            walking += lap.elapsed();
            if !closure.trusted || closure.changed > verified_at {
                continue;
            }
            let lap = std::time::Instant::now();
            if !own.iter().all(|edge| {
                crate::flatten::edge_unchanged(database, zalsa_local.reborrow(), *edge, verified_at)
            }) {
                continue;
            }
            let sets_unchanged = sets.iter().all(|set| {
                *unchanged
                    .entry((Arc::as_ptr(set), verified_at))
                    .or_insert_with(|| {
                        flattener.all_hold_since(set, verified_at, &mut known, |edge| {
                            crate::flatten::edge_unchanged(
                                database,
                                zalsa_local.reborrow(),
                                edge,
                                verified_at,
                            )
                        })
                    })
            });
            checking += lap.elapsed();
            if sets_unchanged {
                MemoHeader::stamp_silently(Closed(&memo.header), zalsa);
                by_closure += 1;
            }
        }
        if memos > 0 {
            #[cfg(feature = "statistics")]
            crate::statistics::note_save_phases(
                format!("{} certify", C::DEBUG_NAME),
                format!(
                    "{} ms: {memos} memos, {by_closure} verified by their sets; flattening {} ms, asking of their edges {} ms",
                    started.elapsed().as_millis(),
                    walking.as_millis(),
                    checking.as_millis(),
                ),
            );
            crate::tracing::diag!(INFO, target: "salsa::persistence",
                ingredient = C::DEBUG_NAME,
                memos,
                verified_from_the_flatten = by_closure,
                left_for_walking = memos - by_closure,
                micros = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX),
                "verified the persisted memos that flattening them was enough for"
            );
        }
    }

    /// The start of the key of an entry that holds the held structs of a key.
    pub(super) const HELD: &str = "held:";

    /// The start of the key of an entry that holds the kept results of a key.
    pub(super) const KEPT: &str = "kept:";

    /// A byte string read back.
    pub(super) struct FromBytes(pub(super) Vec<u8>);

    impl<'de> serde::Deserialize<'de> for FromBytes {
        fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct Bytes;
            impl<'de> de::Visitor<'de> for Bytes {
                type Value = FromBytes;

                fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                    formatter.write_str("a byte string")
                }

                fn visit_bytes<E: de::Error>(self, bytes: &[u8]) -> Result<FromBytes, E> {
                    Ok(FromBytes(bytes.to_vec()))
                }

                fn visit_byte_buf<E: de::Error>(self, bytes: Vec<u8>) -> Result<FromBytes, E> {
                    Ok(FromBytes(bytes))
                }

                fn visit_seq<M: de::SeqAccess<'de>>(
                    self,
                    mut seq: M,
                ) -> Result<Self::Value, M::Error> {
                    let mut bytes = Vec::new();
                    while let Some(byte) = seq.next_element()? {
                        bytes.push(byte);
                    }
                    Ok(FromBytes(bytes))
                }
            }
            deserializer.deserialize_bytes(Bytes)
        }
    }

    impl<C: super::Inputs> IngredientImpl<C> {
        /// Decode what of `results` is only as a state has it. One that cannot be decoded is dropped, and said: its query runs.
        #[cold]
        pub(super) fn decode_kept(
            &self,
            id: super::layers::Slot,
            results: &mut Vec<
                crate::variants::Kept<C::DbView, crate::function::delete::Retained<Memo<C>>>,
            >,
            reading: crate::reading::Reading<'_, C::DbView>,
        ) {
            results.retain_mut(|result| {
                if result.held.is_some() {
                    return true;
                }
                let Some(saved) = result.saved.as_deref() else {
                    return false;
                };
                match SavedVariant::<C>::decode(saved) {
                    Ok(SavedVariant {
                        said,
                        memo,
                        output_fingerprints,
                    }) => {
                        // A pool with no room for it (`Full`) keeps nothing: the memo is not kept, as one that is not read is not.
                        let Ok(memo) = memo.attach(reading.pools()) else {
                            return false;
                        };
                        let Some(read) = crate::function::keep::read_of_saved(
                            C::DEBUG_NAME,
                            self.database_key_index(id),
                            &memo.header,
                            said,
                            output_fingerprints,
                            reading,
                        ) else {
                            // Not kept: the memo is dropped, which gives its slots back.
                            return false;
                        };
                        result.held = Some((
                            read,
                            crate::function::delete::Retained::Owned(memo.into_box()),
                        ));
                        true
                    }
                    Err(error) => {
                        crate::tracing::diag!(WARN, target: "salsa::variants", query = C::DEBUG_NAME, %error, "a kept result in the state could not be decoded");
                        false
                    }
                }
            });
        }
    }

    /// What a kept result is saved as: what it read, its memo and, for one that made structs, the fingerprints of what it made. The third is not there in what was
    /// saved with only the first two.
    struct SavedVariant<C: Configuration> {
        said: Vec<(u32, u64, u64)>,
        memo: super::memo::DetachedMemo<C>,
        output_fingerprints: Option<Box<[u64]>>,
    }

    /// The number of elements of the MessagePack array that `bytes` begins with, and the bytes after its header.
    ///
    /// Read here and not by a visitor of the type, which would be compiled for each query by the deserializer it is given to.
    fn array_header(bytes: &[u8]) -> Option<(usize, &[u8])> {
        let (&marker, rest) = bytes.split_first()?;
        match marker {
            0x90..=0x9f => Some((usize::from(marker & 0x0f), rest)),
            0xdc => {
                let (len, rest) = rest.split_first_chunk::<2>()?;
                Some((usize::from(u16::from_be_bytes(*len)), rest))
            }
            0xdd => {
                let (len, rest) = rest.split_first_chunk::<4>()?;
                Some((usize::try_from(u32::from_be_bytes(*len)).ok()?, rest))
            }
            _ => None,
        }
    }

    impl<C: super::Inputs> SavedVariant<C> {
        /// Read a kept result as it is saved: an array of two or three elements, each read in turn.
        fn decode(saved: &[u8]) -> Result<Self, rmp_serde::decode::Error> {
            use serde::Deserialize as _;
            let Some((len @ (2 | 3), elements)) = array_header(saved) else {
                return Err(de::Error::custom(
                    "a kept result is an array of two or three elements",
                ));
            };
            let mut de = rmp_serde::Deserializer::from_read_ref(elements);
            let said = Vec::deserialize(&mut de)?;
            let memo = serde::de::DeserializeSeed::deserialize(
                super::memo::persistence::SavedMemo::<C>::new(crate::Revision::start(), None),
                &mut de,
            )?
            // A kept result that is refused is one that is not there: it is decoded when its key is looked at, and says only that it is not.
            .map_err(crate::restore::Refusal::into_error::<rmp_serde::decode::Error>)?;
            let output_fingerprints = if len == 3 {
                Option::deserialize(&mut de)?
            } else {
                None
            };
            Ok(Self {
                said,
                memo,
                output_fingerprints,
            })
        }
    }

    // Slice deserializers can lend a key; reader deserializers reuse their input buffers. The key is
    // kept borrowed when it can be and owned only when it cannot.
    //
    // It is put in the place the seed is given and not returned: a seed that returns nothing is not
    // allocated for by the type erasure the ingredients are restored through, once for each entry.
    struct IngredientKey<'a, 'de>(&'a mut std::borrow::Cow<'de, str>);

    impl<'de> de::DeserializeSeed<'de> for IngredientKey<'_, 'de> {
        type Value = ();

        fn deserialize<D>(self, deserializer: D) -> Result<(), D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            struct Key<'a, 'de>(&'a mut std::borrow::Cow<'de, str>);

            impl<'de> de::Visitor<'de> for Key<'_, 'de> {
                type Value = ();

                fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                    formatter.write_str("the key of an entry")
                }

                fn visit_borrowed_str<E: de::Error>(self, key: &'de str) -> Result<(), E> {
                    *self.0 = std::borrow::Cow::Borrowed(key);
                    Ok(())
                }

                fn visit_str<E: de::Error>(self, key: &str) -> Result<(), E> {
                    *self.0 = std::borrow::Cow::Owned(key.to_owned());
                    Ok(())
                }

                fn visit_string<E: de::Error>(self, key: String) -> Result<(), E> {
                    *self.0 = std::borrow::Cow::Owned(key);
                    Ok(())
                }
            }

            deserializer.deserialize_str(Key(self.0))
        }
    }

    pub struct DeserializeIngredient<'db, C>
    where
        C: super::Inputs,
    {
        pub zalsa: crate::zalsa::Decoding<'db, C::DbView>,
        pub ingredient: &'db mut IngredientImpl<C>,
        /// Whether the memos are saved as bytes of their own: set from the deserializer that reads them.
        pub form: crate::blob::Form,
    }

    impl<'de, C> de::DeserializeSeed<'de> for DeserializeIngredient<'_, C>
    where
        C: super::Inputs,
    {
        type Value = crate::restore::Restored;

        fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            deserializer.deserialize_map(self)
        }
    }

    impl<'de, C> de::Visitor<'de> for DeserializeIngredient<'_, C>
    where
        C: super::Inputs,
    {
        type Value = crate::restore::Restored;

        fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
            formatter.write_str("a map")
        }

        fn visit_map<M>(self, access: M) -> Result<Self::Value, M::Error>
        where
            M: de::MapAccess<'de>,
        {
            crate::restore::draining_map(access, |mut access| {
                let DeserializeIngredient {
                    zalsa,
                    ingredient,
                    form,
                } = self;

                let frame = zalsa.frame();
                let mut restoring = super::restore::Restoring::new(zalsa, form);
                let mut key = std::borrow::Cow::Borrowed("");
                while access.next_key_seed(IngredientKey(&mut key))?.is_some() {
                    match crate::restore::refused!(restoring.entry(
                        &ingredient.layers,
                        &mut access,
                        &key
                    )?) {
                        super::restore::Entry::Done => {}
                        super::restore::Entry::Kept(id, results) => {
                            let of_key = results
                                .into_iter()
                                .map(|(idle_since, result)| crate::variants::Kept {
                                    held: None,
                                    saved: Some(Arc::from(result)),
                                    idle_since,
                                    used: false,
                                })
                                .collect();
                            ingredient
                                .variants
                                .get_mut()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .insert(id, of_key);
                            ingredient
                                .layers
                                .has_variants
                                .store(true, std::sync::atomic::Ordering::Release);
                        }
                        super::restore::Entry::Memo => {
                            let memo = crate::restore::refused!(crate::blob::next_restored_seed(
                                &mut access,
                                form,
                                super::memo::persistence::SavedMemo::<C>::new(
                                    frame.saved_at(),
                                    restoring.sets(),
                                ),
                            )?);
                            let memo = crate::restore::refused!(
                                memo.attach(restoring.zalsa().reading().pools())
                                    .map_err(|_full| crate::restore::Refusal::from(
                                        crate::restore::RestoreStateError::PoolFull
                                    ))
                            );
                            let (ingredient_index, id) = super::restore::memo_key(&key)?;

                            #[cfg(feature = "accumulator")]
                            if let Some(snapshot) = memo
                                .header
                                .revisions
                                .contribution_snapshot(restoring.zalsa().reading())
                            {
                                crate::restore::refused!(
                                    snapshot
                                        .validate_root(ingredient.database_key_index(id))
                                        .map_err(crate::restore::Refusal::from)
                                );
                            }

                            crate::restore::refused!(
                                restoring
                                    .zalsa()
                                    .restore_memo(ingredient, ingredient_index, id, memo)
                                    .map_err(crate::restore::Refusal::from)
                            );
                        }
                    }
                }
                ingredient.restored_sets = crate::restore::refused!(restoring.finish());
                Ok(Ok(()))
            })
        }
    }
}

#[cfg(all(test, feature = "persistence"))]
mod entry_key_tests {
    use super::persistence::entry_key;

    #[test]
    fn entry_key_is_the_decimal_text_of_both_numbers() {
        for ingredient in [0, 1, 9, 10, 99, 100, 4_294_967_295] {
            for key in [0, 1, 9, 10, 4_294_967_296, u64::MAX - 1, u64::MAX] {
                assert_eq!(
                    entry_key(ingredient, key),
                    format!("{ingredient}:{key}"),
                    "ingredient {ingredient}, key {key}"
                );
            }
        }
    }
}
