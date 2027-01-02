use std::any::Any;
use std::fmt;

use crate::Database;
use crate::function::VerifyResult;
use crate::hash::{FxHashSet, FxIndexSet};
use crate::table::Table;
use crate::zalsa::{IngredientIndex, JarKind, Zalsa};
use crate::zalsa_local::QueryEdge;
use crate::{DatabaseKeyIndex, Id, Revision};

/// A "jar" is a group of ingredients that are added atomically.
///
/// Each type implementing jar can be added to the database at most once.
pub trait Jar<Db: Database>: Any {
    /// Where the struct that this jar is of has its ingredient, among the ingredients of the jar: the first, unless the jar makes an
    /// ingredient of its own struct after the one of its function.
    const STRUCT_AT: u32 = 0;

    /// The struct jars this jar is wired to: a tuple of `Box<S>` for each (the box only makes the tuple's types the struct jars' own), which
    /// the database's wiring has to have all of.
    type Deps;

    /// The ingredients of the jar, as the types they are.
    type Ingredients;

    /// Create the ingredients given the index of the first one.
    ///
    /// All subsequent ingredients are assigned contiguous indices.
    fn create_ingredients<W: crate::storage_layout::Wires<Self::Deps>>(
        first_index: IngredientIndex,
        wiring: &W,
    ) -> Self::Ingredients;
}

/// The jar of a tracked function: made only by the macro of tracked functions, so a door that wants a function (the registration of
/// ownership) takes `J: TrackedFnJar` and a jar of anything else is refused by the compiler, instead of by a check of the ingredient
/// at run time.
pub trait TrackedFnJar<Db: Database>: Jar<Db> {}

pub struct Location {
    pub file: &'static str,
    pub line: u32,
}

/// A storage that is the one an ingredient was found in ; only [`LinkedZalsa`] makes one.
#[doc(hidden)]
pub struct OwnZalsa<'a, Db: Database> {
    zalsa: &'a Zalsa<Db>,
}

impl<'a, Db: Database> Clone for OwnZalsa<'a, Db> {
    #[inline(always)]
    fn clone(&self) -> Self {
        *self
    }
}

impl<'a, Db: Database> Copy for OwnZalsa<'a, Db> {}

impl<'a, Db: Database> OwnZalsa<'a, Db> {
    /// The storage that an ingredient was found in: made only by [`crate::ingredient_at::IngredientAt`], which is what finds one.
    pub(crate) fn new(zalsa: &'a Zalsa<Db>) -> Self {
        Self { zalsa }
    }

    /// The storage.
    pub(crate) fn zalsa(self) -> &'a Zalsa<Db> {
        self.zalsa
    }
}

/// What every ingredient is that is persisted: with `persistence`, a [`PersistIngredient`]; without it, nothing more.
#[cfg(feature = "persistence")]
pub trait PersistBase<Db: Database>: PersistIngredient<Db> {}
#[cfg(feature = "persistence")]
impl<Db: Database, T: PersistIngredient<Db>> PersistBase<Db> for T {}

#[cfg(not(feature = "persistence"))]
pub trait PersistBase<Db: Database> {}
#[cfg(not(feature = "persistence"))]
impl<Db: Database, T> PersistBase<Db> for T {}

/// What is done with a memo that made tracked structs and was replaced while a layer was recorded, for the layer that ends.
#[cfg(feature = "persistence")]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MakerVerdict {
    /// A later replacement of a key that was replaced before: the first is the one that was there before, so this is freed.
    Later,
    /// What it made is what the run that replaced it made, so it is put back.
    PutBack,
    /// What it made is not, so it is freed with the next sweep, and the key is made out of date at each swap.
    Stale,
}

pub trait Ingredient<Db: Database>: PersistBase<Db> + Any + fmt::Debug + Send + Sync {
    /// What a layer holds of the fields of this ingredient's structs: `()` for an ingredient that has none to keep.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    type Kept: KeptFieldSet<Db> + Default;

    /// What a layer holds of the memos of this ingredient's query: `()` for an ingredient that is not a query.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    type Slots: crate::zalsa::MemoSlotSet<Db> + Default;

    /// What this ingredient contributes to the accumulated values of a memo: `()` for all but an accumulator.
    #[doc(hidden)]
    type Accumulated: crate::accumulated_cells::AccumulatedCells;

    /// Where a round of a cycle's iteration keeps what this ingredient's query has made and not settled: `()` for an ingredient
    /// that is not a query.
    #[doc(hidden)]
    type Unfinished: Default + 'static;

    /// What a thread has been dealt of this ingredient's pool, and keeps while it runs: `()` for an ingredient that has no pool that is dealt from.
    #[doc(hidden)]
    type Lane: Default + Send + 'static;

    /// Gives back what the thread was dealt of the pool, for a thread that is done.
    #[doc(hidden)]
    fn release_lane(&self, _lane: &mut Self::Lane) {}

    /// The kind of the ids that name what this ingredient is asked about (the slot of a struct, the key of a query, an entry): the
    /// operations that take an id take an `Id<Self::Key>`, so what they do with it needs no look at what it names. The one place that
    /// an id that came from an edge or a saved state is let in as this kind is [`crate::ingredient_at::IngredientAt`], which found
    /// the ingredient by the index that the id was made with.
    #[doc(hidden)]
    type Key: 'static;

    fn debug_name(&self) -> &'static str;
    fn location(&self) -> &'static Location;
    fn jar_kind(&self) -> JarKind;

    /// What the dependencies on this ingredient are: the class that a memo's edge to it is of, which is said by the ingredient and not
    /// found out again at each check. Every ingredient says.
    fn class(&self) -> crate::leaf::Class;

    /// Enumerate owned struct identities without extending their lifetime or exposing fields.
    /// The capability guarantees that slot identities cannot change during the scan.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    fn inspect_ids(
        &self,
        _inspection: crate::zalsa::IngredientInspection<'_, Db>,
    ) -> Vec<Id<Self::Key>> {
        Vec::new()
    }

    /// Whether `id` still names this slot's generation, without validating or reviving its key.
    #[doc(hidden)]
    #[cfg(feature = "persistence")]
    fn inspect_slot_matches(
        &self,
        _slots: crate::zalsa::SlotsStable<'_>,
        _id: Id<Self::Key>,
    ) -> bool {
        false
    }

    /// Whether this ingredient stores native accumulator values.
    #[cfg(feature = "persistence")]
    #[cfg(feature = "accumulator")]
    fn is_accumulator(&self) -> bool {
        false
    }

    /// Has the value for `input` in this ingredient changed after `revision`?
    ///
    /// `at` is the database with its storage, given to this ingredient by the lookup that found it in that storage and to no
    /// other ingredient, so the ingredient is of that storage, and sees the database as the view it was registered with by the
    /// cast it keeps from it.
    fn maybe_changed_after<W: crate::zalsa_local::Walks, T: crate::zalsa_local::Top<Db>>(
        &self,
        db: &Db,
        _zalsa_local: crate::zalsa_local::Walking<'_, '_, Db, W, T>,
        input: Id<Self::Key>,
        revision: Revision,
    ) -> VerifyResult;

    /// A number standing for what a dependency on `input` holds now, brought up to date first: the same for the same value in any process of one saved state, in which
    /// interned ids are never reused. `None` for what cannot be told so, and a result that depends on it is not given back by it (see [`crate::variants`]).
    #[doc(hidden)]
    #[cfg(feature = "persistence")]
    fn fingerprint<W: crate::zalsa_local::Walks, T: crate::zalsa_local::Top<Db>>(
        &self,
        _db: &Db,
        _zalsa_local: crate::zalsa_local::Walking<'_, '_, Db, W, T>,
        _input: Id<Self::Key>,
    ) -> Option<u64> {
        None
    }

    /// Whether this is the ingredient of a tracked struct, whose slots are another struct's once its own is gone: a handle to one is only good while it is that struct.
    /// Its [`Self::fingerprint`] says whether it is.
    #[doc(hidden)]
    fn is_tracked_struct(&self) -> bool {
        false
    }

    /// The keys of the live structs of this ingredient, for a struct ingredient; none for any other.
    fn entry_keys(&self, _zalsa: OwnZalsa<'_, Db>) -> Vec<DatabaseKeyIndex> {
        Vec::new()
    }
    /// The ingredient that owns the page of `key`, a key of this ingredient: the struct a field or a query is of, or this ingredient for the structs themselves
    /// (and for what no page holds). A key of a kind that is a slot of a table is made so, so this looks at nothing but the page: nothing is checked.
    #[doc(hidden)]
    fn owner_of_key(&self, _zalsa: &Zalsa<Db>, _key: Id<Self::Key>) -> IngredientIndex {
        self.ingredient_index()
    }

    #[cfg(feature = "persistence")]
    /// Whether the ids this ingredient is read by are slots of the table, as the ids of the fields of a struct are:
    /// not for a keyed dependency, whose keys stand for something outside the database.
    #[doc(hidden)]
    fn keys_are_slots(&self) -> bool {
        true
    }

    #[cfg(feature = "persistence")]
    /// Mark the struct of `id` as not made by the current run of its maker (see the tracked struct's `dormant`).
    #[doc(hidden)]
    fn set_dormant(&self, _zalsa: OwnZalsa<'_, Db>, _id: Id<Self::Key>) {}

    /// Whether the struct of `id` is marked so.
    #[doc(hidden)]
    fn is_dormant(&self, _zalsa: &Zalsa<Db>, _id: Id<Self::Key>) -> bool {
        false
    }

    #[cfg(feature = "persistence")]
    /// Whether a tracked field changed after `revision`, with query execution and
    /// slot reuse excluded by the inspection. A missing generation requires replay.
    #[doc(hidden)]
    fn struct_fields_changed_after(
        &self,
        _inspection: crate::zalsa::IngredientInspection<'_, Db>,
        _id: Id<Self::Key>,
        _revision: Revision,
    ) -> bool {
        false
    }

    /// Whether this is the ingredient of a tracked function: the ingredients that a query is the value of. What follows is what only such an
    /// ingredient does, and the others leave it as it is (a no-op, or `None`), as the compiler sees.
    #[doc(hidden)]
    fn is_function(&self) -> bool {
        false
    }

    #[cfg(all(feature = "accumulator", feature = "persistence"))]
    #[doc(hidden)]
    fn accumulator_summary_changed(&self) {}

    #[doc(hidden)]
    fn memo<'db>(
        &'db self,
        _zalsa: &'db Zalsa<Db>,
        _input: Id<Self::Key>,
    ) -> Option<crate::function::MemoRef<'db, Db>> {
        None
    }

    /// Puts what `from` holds of this ingredient in `into`: a round that ended without converging gives what it made to the round it ran
    /// under. Only a function has anything in a round.
    #[doc(hidden)]
    fn absorb(
        &self,
        _zalsa: OwnZalsa<'_, Db>,
        _from: &mut crate::round::Cells<Db>,
        _from_lap: crate::round::Lap,
        _into: &crate::round::Round<'_, Db>,
    ) {
    }

    /// Makes final and publishes what the round of a cycle that converged holds of this ingredient and its last round reached: the rest is
    /// dropped with the round. Only a function has anything in a round.
    #[doc(hidden)]
    fn settle<T: crate::zalsa_local::Top<Db>>(
        &self,
        _zalsa: OwnZalsa<'_, Db>,
        _published: &mut crate::function::Published<'_, '_, Db, T>,
    ) {
    }

    /// [`Self::memo`], as what runs under `round` sees it: the memo of `input` that an iteration of a cycle made and has not settled, the
    /// newest, in the innermost round that has one; and the one in the slot if no round has.
    #[doc(hidden)]
    fn memo_in<'db>(
        &'db self,
        zalsa: &'db Zalsa<Db>,
        _round: Option<&'db crate::round::Round<'db, Db>>,
        input: Id<Self::Key>,
    ) -> Option<crate::function::Found<'db, Db>> {
        self.memo(zalsa, input).map(crate::function::Found::Settled)
    }

    /// The value specified for `output_key` is valid in the current revision, as the query `executor` that specified it was found green.
    #[doc(hidden)]
    fn mark_validated_output(
        &self,
        _zalsa: &Zalsa<Db>,
        _executor: DatabaseKeyIndex,
        _output_key: Id,
    ) {
    }

    /// Refresh and borrow the revisions of the memo at `key_index` through its owning database, for the values that accumulated in it.
    #[cfg(all(feature = "accumulator", feature = "persistence"))]
    #[doc(hidden)]
    fn accumulated_revisions<'db, T: crate::zalsa_local::Top<Db>>(
        &'db self,
        _db: &'db Db,
        _zalsa_local: crate::zalsa_local::Asking<'_, 'db, Db, T>,
        _key_index: Id<Self::Key>,
    ) -> Result<Option<&'db crate::zalsa_local::QueryRevisions<Db>>, crate::Stopped> {
        Ok(None)
    }

    /// The memo for `input` while `inspection` excludes writes to this ingredient's storage.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    fn inspected_memo<'db>(
        &'db self,
        _inspection: crate::zalsa::IngredientInspection<'db, Db>,
        _input: Id<Self::Key>,
    ) -> Option<crate::function::MemoRef<'db, Db>> {
        None
    }

    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    fn sync_table(&self) -> Option<&crate::function::SyncTable> {
        None
    }

    /// The word that the claim of the query at `key` is had in, found by its slot: the key of a struct that is gone has none.
    #[doc(hidden)]
    fn claim_word<'db>(
        &'db self,
        _zalsa: &'db Zalsa<Db>,
        _key: Id<Self::Key>,
    ) -> Option<&'db crate::sync::atomic::AtomicU64> {
        None
    }

    /// Takes the memo of this query out of the slot that `guard` holds, and drops it as the type it is: what it made is what is given.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    fn take_memo_outputs(
        &self,
        _guard: &mut crate::table::column::SlotGuardMut<'_>,
        _reading: crate::reading::Reading<'_, Db>,
    ) -> Option<crate::table::column::StaleOutputs> {
        None
    }

    /// Takes the memo of this query out of the slot that `guard` holds, if there is one, and discards it: when `run` is not given, it is
    /// dropped; when it is, the discard is said, and what the memo made is removed, as the memo of `executor`, before it is dropped.
    #[doc(hidden)]
    fn discard_memo(
        &self,
        _zalsa: &Zalsa<Db>,
        _guard: &mut crate::table::column::SlotGuardMut<'_>,
        _executor: Option<Id>,
    ) {
    }

    /// The memory usage of the memo of this query in the slot that `guard` holds, if there is one.
    #[cfg(feature = "salsa_unstable")]
    #[doc(hidden)]
    fn memo_memory_usage(
        &self,
        _guard: &crate::table::column::SlotGuard<'_, crate::table::column::Erased>,
        _reading: crate::reading::Reading<'_, Db>,
    ) -> Option<crate::database::MemoInfo> {
        None
    }

    /// Start keeping the memos that running a query again replaces (see `Zalsa::record_memo_layer`).
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    fn start_recording_replaced_memos(&self) {}

    /// Stop keeping them, and free what was kept. The ingredient is borrowed exclusively, as is the storage it is in, so a memo that was
    /// parked in a slot, where a reader could have borrowed it, is taken out of it.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    fn stop_recording_replaced_memos(&mut self, _reading: crate::reading::Reading<'_, Db>) {}

    /// Which of the memos that made tracked structs, and were replaced while recording, are put back (see
    /// [`layer_slots`](Ingredient::layer_slots)): read from the storage the ingredient is in, as the memos of other queries are, which is
    /// why it is a step of its own, and the ingredient is not borrowed exclusively by it.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    fn judge_replaced_makers(
        &self,
        _access: crate::zalsa::OwnReclamation<'_, '_, Db>,
    ) -> Vec<MakerVerdict> {
        Vec::new()
    }

    /// The memos replaced while recording, as they were, the first of each key (recording stops), and those of the keys in `emptied`, as a set of
    /// the memos of this query, which [`take_slots`](Ingredient::take_slots) takes; and the keys of the memos that made tracked structs and
    /// cannot be put back. `verdicts` are what [`judge_replaced_makers`](Ingredient::judge_replaced_makers) said, and nothing recorded since.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    fn layer_slots(
        &mut self,
        _reading: crate::reading::Reading<'_, Db>,
        _created: &crate::hash::FxHashSet<Id<Self::Key>>,
        _emptied: Vec<Id<Self::Key>>,
        _verdicts: Vec<MakerVerdict>,
    ) -> Vec<Id<Self::Key>> {
        Vec::new()
    }

    /// A set of empty entries for the slots of `ids`, which [`take_slots`](Ingredient::take_slots) takes: swapping it puts what is in them
    /// in the set.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    fn empty_slots(&self, _ids: Vec<Id<Self::Key>>) {}

    /// The slots that the pinned links in the values just restored into this ingredient name, which take their pins once everything is
    /// restored. Nothing for an ingredient that has no fields that hold pins.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    fn take_restored_pins(&self) -> Vec<Id> {
        Vec::new()
    }

    /// Takes a pin on the slot `id` names, which a value that was restored holds. Nothing for an ingredient whose slots are not pinned.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    fn pin_restored(&self, id: Id) {
        let _ = id;
    }

    /// The keys that got a memo for the first time while recording.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    fn take_created_memo_keys(&self) -> Vec<Id<Self::Key>> {
        Vec::new()
    }

    /// Invoked when `stale_key` was made by `executor` in a previous revision, but is NOT made in the current one: a tracked struct clears out
    /// the stale value so others cannot read it, and says it did. Nothing else is deleted that way (what a query specifies stays, stale, until
    /// it is read again), so for every other ingredient this is a no-op that the compiler sees.
    #[doc(hidden)]
    fn delete_stale(
        &self,
        _zalsa: OwnZalsa<'_, Db>,
        _executor: DatabaseKeyIndex,
        _stale_key: Id,
    ) -> bool {
        false
    }

    /// Collects the minimum edges necessary to serialize a given dependency edge on this ingredient, without necessarily serializing the
    /// dependency edge itself: generally only the transitive input dependencies, as most other fine-grained dependencies are covered by the
    /// inputs. Any ingredient returned must be persistable. The reader supplies either exclusive snapshot access or checked revision access.
    ///
    /// Says whether it did: only an ingredient that a query can read (a function, an interned struct, a field, the keyed and row ingredients)
    /// does. An edge to another one is an edge that nothing makes, a defect of the state that was read, and what cannot be flattened is not
    /// trusted.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    fn collect_minimum_serialized_edges(
        &self,
        _reader: &crate::zalsa::MemoReader<'_, Db>,
        _edge: QueryEdge,
        _serialized_edges: &mut FxIndexSet<QueryEdge>,
        _flattener: &mut crate::flatten::EdgeFlattener,
    ) -> bool {
        false
    }

    /// Flattens the dependencies of a query with cycle handling that participates in a cycle: recursively walks the dependency graph of `id` and
    /// flattens input dependencies on provisional queries into `flattened_input_outputs`. Outputs aren't flattened because outputs are owned
    /// by the creating query and not the cycle head. Flattening is necessary because the memo's dependency graph only captures the
    /// dependencies from the last iteration, and it ensures the graph does not contain cycles.
    ///
    /// See `cycle_dependency_order_different_entry_queries` and `cycle_left_recursive_query`. Says whether it did, as above.
    #[doc(hidden)]
    fn flatten_cycle_head_dependencies(
        &self,
        _zalsa: &Zalsa<Db>,
        _round: Option<&crate::round::Round<'_, Db>>,
        _id: Id<Self::Key>,
        _flattened_input_outputs: &mut FxIndexSet<QueryEdge>,
        _seen: &mut FxHashSet<DatabaseKeyIndex>,
    ) -> bool {
        false
    }

    /// Returns the [`IngredientIndex`] of this ingredient.
    fn ingredient_index(&self) -> IngredientIndex;

    /// What is done to this ingredient when a new revision is about to start: the functions evict what they were told to, the others do nothing,
    /// and that is a no-op that the compiler sees, not an answer that is asked for.
    ///
    /// This moment is important because it means that we have an `&mut`-reference to the database, and hence any pre-existing
    /// `&`-references must have expired. Many ingredients, given an `&'db`-reference to the database, use unsafe code to return
    /// `&'db`-references to internal values. The backing memory for those values can only be freed once an `&mut`-reference to the
    /// database is created.
    #[doc(hidden)]
    fn reset_for_new_revision(
        &mut self,
        _table: &mut Table,
        _pools: &mut crate::reading::Pools<Db>,
        _limits: &crate::function::Limits,
    ) {
    }

    /// The columns of the queries that have memos in the slots of this ingredient, which its pages share: for an ingredient that owns pages of
    /// the table (the inputs, the interned and the tracked structs). The others (functions, fields, accumulators, the keyed and row ingredients)
    /// own none, and say `None`.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    fn owned_columns(&self) -> Option<&crate::table::column::StructColumns> {
        None
    }

    /// Pushes an empty page of this ingredient's slots, the next page of `table`, when a restore makes the pages that a saved state had. Says
    /// whether it did: an ingredient that owns no pages does not, and a saved state that says one of them owns a page is refused.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    fn push_empty_page(&self, _table: &crate::table::Table) -> bool {
        false
    }

    fn fmt_index(&self, index: Id<Self::Key>, fmt: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt_index(self.debug_name(), index, fmt)
    }
    /// Refresh and borrow accumulated values through their owning database ([`Linked::accumulated_in`]).
    #[cfg(all(feature = "accumulator", feature = "persistence"))]
    #[doc(hidden)]
    fn accumulated_in<'db, T: crate::zalsa_local::Top<Db>>(
        &'db self,
        db: &'db Db,
        zalsa_local: crate::zalsa_local::Asking<'_, 'db, Db, T>,
        key_index: Id<Self::Key>,
    ) -> crate::accumulator::accumulated_map::ReadAccumulated<'db, Db> {
        self.accumulated(db, zalsa_local, key_index)
    }

    /// What values were accumulated during the creation of the value at `key_index`
    /// (if any).
    /// Prefer [`Self::accumulated_in`] when a database borrow is available.
    ///
    /// The database comes with its storage, which only this crate makes, so it is not a database that
    /// can be of a type that this ingredient has no view of.
    #[cfg(feature = "accumulator")]
    fn accumulated<'db, T: crate::zalsa_local::Top<Db>>(
        &'db self,
        db: &'db Db,
        zalsa_local: crate::zalsa_local::Asking<'_, 'db, Db, T>,
        key_index: Id<Self::Key>,
    ) -> crate::accumulator::accumulated_map::ReadAccumulated<'db, Db> {
        let _ = (db, zalsa_local, key_index);
        Ok((
            None,
            crate::accumulator::accumulated_map::InputAccumulatedValues::Empty,
        ))
    }

    /// Returns memory usage information about any instances of the ingredient,
    /// if applicable.
    ///
    /// The inspection proves that the storage is exclusively borrowed: no query execution or
    /// mutation can overlap the traversal.
    #[cfg(feature = "salsa_unstable")]
    fn memory_usage(
        &self,
        _inspection: crate::zalsa::IngredientInspection<'_, Db>,
    ) -> Option<Vec<crate::database::SlotInfo>> {
        None
    }

    /// Whether a cycle can start from a query of this ingredient: it recovers from cycles.
    fn recovers_from_cycles(&self) -> bool {
        false
    }

    /// Computes the query at `key` if it has no current value, recording no read of it: it is to be entered before another. It runs
    /// under what the reader that enters it runs under (`zalsa_local`), which is the rounds of the cycles that are iterating below it.
    #[doc(hidden)]
    fn enter<'db, T: crate::zalsa_local::Top<Db>>(
        &'db self,
        _db: &'db Db,
        _zalsa_local: crate::zalsa_local::Asking<'_, 'db, Db, T>,
        _key: Id<Self::Key>,
    ) -> Result<(), crate::Stopped> {
        Ok(())
    }

    /// Whether this ingredient will be persisted with the database.
    fn is_persistable(&self) -> bool {
        false
    }

    /// How many slots of this ingredient exist (a tracked struct's deleted ones included), or `None` for what is
    /// not a struct. Counted from the table, so nothing is read or marked as read.
    #[cfg(feature = "persistence")]
    fn slot_count(&self, _zalsa: &Zalsa<Db>) -> Option<u64> {
        None
    }

    /// The ids of the structs of this ingredient that exist, or none for what is not a tracked struct. Read from the table:
    /// nothing is read of a struct or marked as read.
    #[cfg(feature = "persistence")]
    fn live_struct_ids(&self, _zalsa: OwnZalsa<'_, Db>) -> Vec<Id<Self::Key>> {
        Vec::new()
    }

    /// What became of `id`, an id of this ingredient. Only a tracked struct is ever deleted.
    fn existence(&self, _zalsa: &Zalsa<Db>, _id: Id<Self::Key>) -> crate::Existence {
        crate::Existence::Exists
    }

    /// How many of this ingredient's memos hold a computed or decoded value in memory.
    /// If `inputs` is present, visit only memos keyed directly by those IDs.
    /// The inspection capability excludes query execution and slot reuse.
    #[cfg(feature = "persistence")]
    fn values_in_memory(
        &self,
        _inspection: crate::zalsa::IngredientInspection<'_, Db>,
        _inputs: Option<&FxHashSet<Id>>,
    ) -> u64 {
        0
    }

    /// Drop one memo's computed or decoded value if it can be recovered later.
    /// Returns whether the memo held a value before the attempt, including values
    /// that cannot be dropped. Persisted queries are excluded unless requested.
    /// The mutation is of this ingredient, as it is the one that was called, and excludes memo borrowers.
    #[cfg(feature = "persistence")]
    fn drop_value_in_memory(
        &mut self,
        _access: crate::zalsa::OwnMemo<'_, Db>,
        _include_persisted: bool,
    ) -> bool {
        false
    }

    #[cfg(feature = "persistence")]
    /// Free superseded allocations at an exclusive boundary without a revision or LRU pass.
    fn drain_deferred_memos(&mut self, _pools: &mut crate::reading::Pools<Db>) -> usize {
        0
    }

    #[cfg(feature = "persistence")]
    /// Retire exactly one indexed function/input pair; never enumerate or refresh inputs.
    ///
    /// The mutation is of this ingredient, as it is the one that was called, and excludes memo borrowers.
    fn retire_owned_value(
        &mut self,
        _access: crate::zalsa::OwnMemo<'_, Db>,
        #[cfg(feature = "persistence")] _batch: Option<
            &mut crate::spill::SpillBatch<'_, <Db as crate::storage_layout::HasJars>::Spill>,
        >,
        _report: &mut crate::OwnerRetirementReport,
    ) -> Result<(), crate::ownership::RetireError> {
        Ok(())
    }

    #[cfg(feature = "persistence")]
    /// Require replay while retaining the memo's payload and output identities.
    fn invalidate_memo(&mut self, _access: crate::zalsa::OwnMemo<'_, Db>) {}

    /// Say that a memo the ingredient holds was replaced.
    #[cfg(feature = "persistence")]
    fn touch_memos(&self) {}

    /// Whether there is data to serialize for this ingredient.
    ///
    /// If this returns `false`, the ingredient will not be serialized, even if `is_persistable`
    /// returns `true`.
    fn should_serialize(&self, _zalsa: &Zalsa<Db>) -> bool {
        false
    }

    /// Serialize the ingredient with `serializer`, its entries in the `form` the state being saved says.
    ///
    /// The inspection retains exclusive storage access until this returns.
    #[cfg(feature = "persistence")]
    fn serialize<'db, S: serde::Serializer>(
        &'db self,
        _inspection: crate::zalsa::IngredientInspection<'db, Db>,
        _form: crate::blob::Form,
        _serializer: S,
    ) -> Result<S::Ok, S::Error> {
        Err(serde::ser::Error::custom(
            "this ingredient saves nothing (`should_serialize` is `false`), so there is nothing to serialize",
        ))
    }

    /// Serialize with an explicit context retaining inner codec errors.
    ///
    /// The inspection retains exclusive storage access throughout.
    #[cfg(feature = "persistence")]
    fn serialize_with_errors<'db, S: serde::Serializer>(
        &'db self,
        inspection: crate::zalsa::IngredientInspection<'db, Db>,
        form: crate::blob::Form,
        _errors: &'db crate::save::SaveContext,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        self.serialize(inspection, form, serializer)
    }

    /// Deserialize the ingredient from `deserializer`.
    #[cfg(feature = "persistence")]
    fn deserialize<'de, D: serde::Deserializer<'de>>(
        &mut self,
        _zalsa: crate::zalsa::Decoding<'_, Db>,
        _deserializer: D,
    ) -> Result<crate::restore::Restored, D::Error> {
        Err(serde::de::Error::custom(
            "this ingredient saves nothing (`should_serialize` is `false`), so there is nothing to deserialize into it",
        ))
    }

    /// Validate and retain an interned dependency during exclusive certification.
    /// Unlike passive inspection, successful validation keeps the identity live this revision.
    /// Other ingredient kinds conservatively decline validation.
    #[doc(hidden)]
    #[cfg(feature = "persistence")]
    fn validate_interned(
        &self,
        _inspection: crate::zalsa::IngredientInspection<'_, Db>,
        _id: Id<Self::Key>,
    ) -> bool {
        false
    }
    /// Whether `maybe_changed_after` of a key of this ingredient answers the same whatever revision is asked about: an interned value is
    /// valid, or its slot was reused. The answer can then be had once for every memo that reads the key.
    fn answers_without_a_revision(&self) -> bool {
        false
    }
    /// The revision the field `id` of this ingredient last changed in, for an input's or a tracked struct's field,
    /// and `None` for what is not one. Read from the field's record: nothing runs and nothing is read as a query.
    fn field_changed_at(&self, _zalsa: &Zalsa<Db>, _id: Id<Self::Key>) -> Option<Revision> {
        None
    }

    // What an ingredient does to take part in memo layers: keeping the fields of tracked structs across a layer, and keeping the results of
    // a flip by what they read (see `crate::variants`). The ingredients that hold nothing a layer keeps leave these as they are.
    #[cfg(feature = "persistence")]
    /// Whether a layer puts back the fields of the struct.
    #[doc(hidden)]
    fn keeps_fields(&self) -> bool {
        false
    }

    #[cfg(feature = "persistence")]
    /// A layer begins: keep what each struct holds before it is first written.
    #[doc(hidden)]
    fn record_kept_fields(&self) {}

    #[cfg(feature = "persistence")]
    /// What was kept since the layer began, which stops being kept.
    #[doc(hidden)]
    fn take_kept_fields(&self) -> Self::Kept;

    #[cfg(feature = "persistence")]
    /// The sets of memos that `layer_slots` and `empty_slots` made, which stop being held here.
    #[doc(hidden)]
    fn take_slots(&self) -> Self::Slots;

    #[cfg(feature = "persistence")]
    /// Mark each kept result that has not been of use since the last time as idle since `now`: how many were marked.
    #[doc(hidden)]
    fn age_kept(&self, _now: u64) -> u64 {
        0
    }

    #[cfg(feature = "persistence")]
    /// Since when each kept result has been idle, if it is.
    #[doc(hidden)]
    fn kept_idle_since(&self, _into: &mut Vec<Option<u64>>) {}

    #[cfg(feature = "persistence")]
    /// Keep what the memos the layer recorded hold now depend on, while the values they read are in force (see [`crate::variants`]): how many were, and how many could not
    /// be for what they read.
    #[doc(hidden)]
    fn keep_variants(
        &self,
        _db: &Db,
        _zalsa_local: crate::zalsa_local::Survey<'_, '_, Db>,
        _pass: &crate::variants::KeepPass<Db>,
    ) -> (u64, u64) {
        (0, 0)
    }

    #[cfg(feature = "persistence")]
    /// The keys of the memos that said what they read in a flip and are still in their slots, which stop being pending.
    #[doc(hidden)]
    fn take_pending_variants(&self) -> Vec<(Id<Self::Key>, crate::variants::Read<Db>)> {
        Vec::new()
    }

    #[cfg(feature = "persistence")]
    /// Keep the results that the sets of memos this made for a layer took out of their slots (see `MemoSlotSet::divert_kept`).
    #[doc(hidden)]
    fn drain_kept(&self, _reading: crate::reading::Reading<'_, Db>) {}
}

/// What a layer holds of the fields of one ingredient's tracked structs. It is made by that ingredient and knows its type and its index, so
/// it says the handles that the fields hold, and puts them back, itself: nothing asks an ingredient, or recovers a type, to do either.
#[cfg(feature = "persistence")]
#[doc(hidden)]
pub trait KeptFieldSet<Db>: Send {
    /// Exchange what the structs hold with what the set holds of them: the same whichever way it goes. The set is only ever offered the
    /// table of the storage that made it, as a layer is only put back into that storage.
    #[doc(hidden)]
    fn exchange(&mut self, access: &mut crate::zalsa::TrackedFieldMutation<'_, Db>)
    where
        Db: Database;
}

/// What an ingredient that keeps no fields holds of them.
#[cfg(feature = "persistence")]
impl<Db> KeptFieldSet<Db> for () {
    fn exchange(&mut self, _access: &mut crate::zalsa::TrackedFieldMutation<'_, Db>)
    where
        Db: Database,
    {
    }
}

/// An ingredient's set, when it has kept anything.
#[cfg(feature = "persistence")]
impl<Db, T: KeptFieldSet<Db>> KeptFieldSet<Db> for Option<T> {
    fn exchange(&mut self, access: &mut crate::zalsa::TrackedFieldMutation<'_, Db>)
    where
        Db: Database,
    {
        if let Some(set) = self {
            set.exchange(access);
        }
    }
}

/// The sets of two parts of the layout, the first before the second.
#[cfg(feature = "persistence")]
impl<Db, A: KeptFieldSet<Db>, B: KeptFieldSet<Db>> KeptFieldSet<Db> for (A, B) {
    fn exchange(&mut self, access: &mut crate::zalsa::TrackedFieldMutation<'_, Db>)
    where
        Db: Database,
    {
        self.0.exchange(access);
        self.1.exchange(access);
    }
}

/// What an ingredient does for persistence: saving and restoring it, verifying what was
/// restored, and spilling persisted values. Reached from an [`Ingredient`] through
/// [`Ingredient`], so that core code says where it reaches into persistence.
#[cfg(feature = "persistence")]
pub trait PersistIngredient<Db: Database> {
    /// Enumerate keys whose slots support shared memo traversal. Other keys are
    /// left to ordinary verification, which validates their creating queries.
    #[doc(hidden)]
    fn shared_memo_ids(&self, _zalsa: OwnZalsa<'_, Db>) -> Vec<Id> {
        Vec::new()
    }
    /// What the memo of `input` read, for a query that is not saved: a dependency on it is a dependency on these. `None` for anything else, which is depended on as it is.
    #[doc(hidden)]
    fn unsaved_reads(
        &self,
        _zalsa: &Zalsa<Db>,
        _input: Id,
    ) -> Option<Vec<crate::zalsa_local::QueryEdge>> {
        None
    }
    /// The keys of the persisted memos that are not verified in the current revision.
    #[doc(hidden)]
    fn unverified_persisted(&self, _zalsa: &Zalsa<Db>, _into: &mut Vec<crate::DatabaseKeyIndex>) {}
    /// Verify the memo of `input`, if it is persisted and not current.
    /// Keys requiring their creator's validation are left to the ordinary query walk.
    #[doc(hidden)]
    fn verify_persisted_key(
        &self,
        _db: &Db,
        _zalsa_local: crate::zalsa_local::Survey<'_, '_, Db>,
        _input: Id,
    ) {
    }
    /// Whether `input`, a key of a query, is still the value it was, made so that it can be read in this revision. Only what is interned or a tracked struct can
    /// be gone: an input is there.
    #[doc(hidden)]
    fn key_is_there(&self, _zalsa: OwnZalsa<'_, Db>, _input: Id) -> bool {
        true
    }
    /// Prepare a key for shared, non-executing memo traversal. Returning false leaves
    /// verification to the ordinary query walk. In particular, an old tracked output
    /// must not be read-locked before its creator has updated its fields.
    #[doc(hidden)]
    fn prepare_memo_key(&self, zalsa: OwnZalsa<'_, Db>, input: Id) -> bool {
        self.key_is_there(zalsa, input)
    }
    /// Exact atomic field revision stamps of a live tracked output, without
    /// locking its fields. A missing slot or generation returns `None`.
    #[doc(hidden)]
    fn tracked_output_stamps(&self, _zalsa: OwnZalsa<'_, Db>, _id: Id) -> Option<Box<[Revision]>> {
        None
    }
    /// Fingerprint a creator's fields without taking a revision read lock.
    /// The output is of this ingredient, as it is the one that was called; it is bound to its owning creator claim and storage.
    #[doc(hidden)]
    fn tracked_output_fingerprint(
        &self,
        _output: crate::function::outputs::OwnOutput<'_, Db>,
    ) -> Option<u64> {
        None
    }
    /// Stage this ingredient's persisted payloads without releasing them.
    /// If `inputs` is present, visit only memos keyed directly by those IDs.
    ///
    /// The inspection capability excludes query execution and slot reuse.
    fn spill_persisted(
        &self,
        _inspection: crate::zalsa::IngredientInspection<'_, Db>,
        _batch: &mut crate::spill::SpillBatch<'_, <Db as crate::storage_layout::HasJars>::Spill>,
        _inputs: Option<&FxHashSet<Id>>,
    ) -> Result<(), crate::SpillWriteError> {
        Ok(())
    }
    /// Release one exact memo authorized by a successfully flushed batch.
    /// Returns whether that memo's RAM payload was completely released.
    ///
    /// The spill transaction retains exclusive access from preparation to commit.
    fn commit_spill(
        &mut self,
        _access: crate::zalsa::OwnMemo<'_, Db>,
        _flushed: &mut crate::spill::FlushedSpills,
        _counters: &crate::spill::SpillCounters,
    ) -> bool {
        false
    }
    /// Verify, at the current revision, every persisted memo of this ingredient that was last
    /// verified at an earlier one, so that what is saved of it (its dependencies as they are now)
    /// goes with the revision they are valid at. A query a memo reads may have run again since the
    /// memo was verified, onto inputs that did not exist then: the memo is still valid, but
    /// saved with those inputs and its old revision it would be found out of date.
    fn verify_persisted<W: crate::zalsa_local::Walks, T: crate::zalsa_local::Top<Db>>(
        &self,
        _db: &Db,
        _zalsa_local: crate::zalsa_local::Walking<'_, '_, Db, W, T>,
        _part: usize,
        _parts: usize,
    ) {
    }
    /// Verify the persisted memos that what flattening them sees is enough to verify (see
    /// `flatten::Closure`), at the current revision. It runs no query, so ingredients can do it
    /// on several threads at once; the rest are verified by `verify_persisted`.
    fn verify_persisted_by_closure<T: crate::zalsa_local::Top<Db>>(
        &self,
        _db: &Db,
        _zalsa_local: crate::zalsa_local::Asking<'_, '_, Db, T>,
    ) {
    }
    /// Whether a persisted memo's dependency on `input` is saved as the watermark edge instead:
    /// the input is of the durability that rarely changes, and the memo is out of date whenever
    /// any such input has changed, without saying which.
    fn watermarked(&self, _zalsa: &Zalsa<Db>, _input: Id) -> bool {
        false
    }
    /// Whether this input is of the lowest durability, the one of what is written while the tool
    /// runs: what a loader writes is of a higher one.
    fn is_lowest_durability(&self, _zalsa: &Zalsa<Db>, _input: Id) -> bool {
        false
    }
    /// Whether what this ingredient would save is what the state it was restored from holds: nothing
    /// has been inserted, replaced, dropped, made, written or freed in it since. An ingredient that
    /// does not say is taken to have changed only if it is one that is saved.
    fn unchanged_since_restore(&self) -> bool {
        true
    }
    /// Where the ingredient was first changed since it was restored, if it was and the ingredient says.
    fn touched_by(&self) -> Option<String> {
        None
    }
    /// Say that what the ingredient holds is what a state it was restored from holds.
    fn mark_restored(&self) {}
    /// Find restored memos that require native replay to recover ordered contributor links.
    /// Inspection cannot execute queries or lock idle keys for the current revision.
    #[cfg(feature = "accumulator")]
    fn restored_accumulator_replays(
        &self,
        _inspection: crate::zalsa::IngredientInspection<'_, Db>,
    ) -> Vec<Id> {
        Vec::new()
    }
    /// Whether a write has changed the durability of something in this ingredient since the restore.
    fn changed_durability(&self) -> bool {
        false
    }
    /// Where the durability of something in the ingredient was first changed since the restore, if it was and the ingredient says.
    fn changed_durability_by(&self) -> Option<String> {
        None
    }
    /// Whether every memo this ingredient would serialize is verified as of the current revision.
    /// A state is saved with canonical revision stamps only when every ingredient says so (see
    /// `stamps`); an ingredient with no memos has nothing that could be out of date.
    fn all_verified_now(&self, _zalsa: &Zalsa<Db>) -> bool {
        true
    }
    /// Copy host configuration into a fresh ingredient with the same type and index.
    /// Cached values, allocation metadata, and query execution state must not be copied.
    fn copy_restore_configuration(&self, _target: &mut Self)
    where
        Self: Sized,
    {
    }
}

/// A helper function to show human readable fmt.
pub(crate) fn fmt_index<K>(
    debug_name: &str,
    id: Id<K>,
    fmt: &mut fmt::Formatter<'_>,
) -> fmt::Result {
    write!(fmt, "{debug_name}({id:?})")
}
