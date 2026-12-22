use crate::storage_layout::Jars;
use std::any::{Any, TypeId};
use std::fmt;

#[cfg(feature = "persistence")]
use crate::Database;
use crate::function::{VerifyResult};
use crate::hash::{FxHashSet, FxIndexSet};
use crate::table::Table;
use crate::zalsa::{IngredientIndex, JarKind, Zalsa, transmute_data_mut_ptr, transmute_data_ptr};
use crate::zalsa_local::QueryEdge;
use crate::{DatabaseKeyIndex, Id, Revision};

/// A "jar" is a group of ingredients that are added atomically.
///
/// Each type implementing jar can be added to the database at most once.
pub trait Jar: Any {
    /// What the jar needs of the jars it depends on: the indices that it was given of them.
    type Deps;

    /// Adds the jars that this one depends on, if they are not in, and says what the jar needs of them. This runs before the jar takes
    /// its index, so what it adds is before it.
    fn dependencies(registrar: &mut crate::zalsa::Registrar) -> Self::Deps;

    /// The ingredients of the jar, as the types they are: nothing is erased until the registry holds them.
    type Ingredients: IngredientSet;

    /// Create the ingredients given the index of the first one.
    ///
    /// All subsequent ingredients will be assigned contiguous indices.
    fn create_ingredients(
        registrar: &mut crate::zalsa::Registrar,
        first_index: IngredientIndex,
        deps: Self::Deps,
    ) -> Self::Ingredients;
}

/// What a jar makes: one ingredient, a run of ingredients of one type, or a pair of those. It is what the registrar is given, and it is
/// the one place where they are put in the registry (the one place that erases them, until the storage holds them as the types they are).
pub trait IngredientSet {
    /// The type of the first ingredient, which is the one at the jar's index.
    type First: Ingredient;

    /// The ingredients, in the order of their indices.
    fn into_registry_order(self) -> Vec<Box<dyn Ingredient>>;
}

impl<I: Ingredient> IngredientSet for I {
    type First = I;

    fn into_registry_order(self) -> Vec<Box<dyn Ingredient>> {
        vec![Box::new(self)]
    }
}

impl<I: Ingredient> IngredientSet for Vec<I> {
    type First = I;

    fn into_registry_order(self) -> Vec<Box<dyn Ingredient>> {
        self.into_iter()
            .map(|ingredient| Box::new(ingredient) as Box<dyn Ingredient>)
            .collect()
    }
}

impl<A: IngredientSet, B: IngredientSet> IngredientSet for (A, B) {
    type First = A::First;

    fn into_registry_order(self) -> Vec<Box<dyn Ingredient>> {
        let mut ingredients = self.0.into_registry_order();
        ingredients.extend(self.1.into_registry_order());
        ingredients
    }
}

/// The jar of a tracked function: made only by the macro of tracked functions, so a door that wants a function (the registration of
/// ownership) takes `J: TrackedFnJar` and a jar of anything else is refused by the compiler, instead of by a check of the ingredient
/// at run time.
pub trait TrackedFnJar: Jar {}

pub struct Location {
    pub file: &'static str,
    pub line: u32,
}

/// A database that is the one an ingredient was found in: its storage has the ingredient.
///
/// The ingredient methods that read through a database take this, so they do not have to check that the ingredient and the
/// database go together: only [`Linked`] makes one, and it makes it with the ingredient it holds, which it looks up in
/// the database's storage.
#[doc(hidden)]
#[cfg(feature = "persistence")]
#[derive(Clone, Copy)]
pub struct OwnDatabase<'a> {
    db: &'a Db,
    /// The proof, made by the same [`crate::key::Located`] that the ingredient came from, that the ingredient is of the storage of `db`.
    at: crate::key::Resident<'a>,
}

#[cfg(feature = "persistence")]
impl<'a> OwnDatabase<'a> {
    /// The database.
    pub(crate) fn database(self) -> &'a Db {
        self.db
    }

    /// The storage of the database, which has the ingredient.
    pub(crate) fn storage(self) -> &'a Zalsa {
        self.at.zalsa()
    }

    /// The database as `V`, by the cast that `cache` (the ingredient's) holds, filled from the storage if it is empty; `None` if the
    /// storage has no view registered for `V`. The ingredient that is given this is the one that was found in the storage.
    pub(crate) fn view<V: ?Sized + std::any::Any>(
        self,
        cache: &std::sync::OnceLock<crate::views::DatabaseDownCaster<V>>,
    ) -> Option<&'a V> {
        self.at.try_view(cache)
    }
}

/// A storage that is the one an ingredient was found in (see [`OwnDatabase`]); only [`LinkedZalsa`] makes one.
#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct OwnZalsa<'a, L: Jars> {
    zalsa: &'a Zalsa<L>,
}

impl<'a, L: Jars> OwnZalsa<'a, L> {
    /// The storage.
    pub(crate) fn zalsa(self) -> &'a Zalsa<L> {
        self.zalsa
    }
}

/// An ingredient with the storage it is found in: the way to call what reads through the storage.
#[doc(hidden)]
pub struct LinkedZalsa<'a, L: Jars> {
    ingredient: &'a dyn Ingredient,
    zalsa: OwnZalsa<'a, L>,
}

impl<'a, L: Jars> LinkedZalsa<'a, L> {
    /// The ingredient at `index` of `zalsa`.
    pub fn new(zalsa: &'a Zalsa<L>, index: IngredientIndex) -> Self {
        Self {
            ingredient: zalsa.lookup_ingredient(index),
            zalsa: OwnZalsa { zalsa },
        }
    }

    /// Every ingredient of `zalsa`, each with the storage it was found in.
    #[cfg(feature = "persistence")]
    pub(crate) fn all(zalsa: &'a Zalsa) -> impl Iterator<Item = LinkedZalsa<'a>> {
        zalsa.ingredients().map(move |ingredient| LinkedZalsa {
            ingredient,
            zalsa: OwnZalsa { zalsa },
        })
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn init_view_caster(&self) {
        self.ingredient.init_view_caster(self.zalsa);
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn debug_name(&self) -> &'static str {
        self.ingredient.debug_name()
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn live_struct_ids(&self) -> Vec<Id> {
        self.ingredient.live_struct_ids(self.zalsa)
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn shared_memo_ids(&self) -> Vec<Id> {
        self.ingredient.shared_memo_ids(self.zalsa)
    }

    /// Deletes the stale entry of the ingredient, if it is one that a query makes: said as `false` if it is not.
    pub(crate) fn delete_stale(&self, executor: DatabaseKeyIndex, stale_key: Id) -> bool {
        self.ingredient.delete_stale(self.zalsa, executor, stale_key)
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn set_dormant(&self, id: Id) {
        self.ingredient.set_dormant(self.zalsa, id);
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn key_is_there(&self, input: Id) -> bool {
        self.ingredient.key_is_there(self.zalsa, input)
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn prepare_memo_key(&self, input: Id) -> bool {
        self.ingredient
            .prepare_memo_key(self.zalsa, input)
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn tracked_output_stamps(&self, id: Id) -> Option<Box<[Revision]>> {
        self.ingredient
            .tracked_output_stamps(self.zalsa, id)
    }
}

/// An ingredient with the database whose storage it is found in: the way to call what reads through the database.
#[doc(hidden)]
#[cfg(feature = "persistence")]
pub struct Linked<'a> {
    ingredient: &'a dyn Ingredient,
    db: OwnDatabase<'a>,
}

#[cfg(feature = "persistence")]
impl<'a> Linked<'a> {
    /// The ingredient at `index` of the storage of `db`.
    pub fn new(db: &'a Db, index: IngredientIndex) -> Self {
        let (ingredient, at) = crate::key::DbAndStorage::new(db)
            .ingredient(index)
            .into_parts();
        Self {
            ingredient,
            db: OwnDatabase { db, at },
        }
    }

    #[cfg(feature = "persistence")]
    pub fn fingerprint(&self, input: Id) -> Option<u64> {
        self.ingredient.fingerprint(self.db, input)
    }

    /// Every ingredient of the storage of `db`.
    pub(crate) fn all(db: &'a Db) -> impl Iterator<Item = Linked<'a>> {
        crate::key::DbAndStorage::new(db)
            .ingredients()
            .map(move |located| {
                let (ingredient, at) = located.into_parts();
                Linked {
                    ingredient,
                    db: OwnDatabase { db, at },
                }
            })
    }

    pub(crate) fn ingredient(&self) -> &'a dyn Ingredient {
        self.ingredient
    }

    /// Refresh and borrow accumulated values through their owning database.
    /// The database borrow protects returned payloads, and the ingredient was found in its storage, so
    /// the erased database pointer can be used.
    ///
    /// The database must remain borrowed while its accumulated values are used:
    ///
    /// ```compile_fail,E0505
    /// use salsa::{Database, Id};
    /// use salsa::plumbing::{IngredientIndex, Linked};
    ///
    /// fn release_while_borrowed(db: Box<dyn Database>, index: IngredientIndex, key: Id) {
    ///     let payloads = Linked::new(db.as_ref(), index).accumulated_in(key);
    ///     drop(db);
    ///     std::hint::black_box(payloads);
    /// }
    /// ```
    #[cfg(feature = "accumulator")]
    pub fn accumulated_in(
        &self,
        key_index: Id,
    ) -> (
        Option<&'a crate::accumulator::accumulated_map::AccumulatedMap>,
        crate::accumulator::accumulated_map::InputAccumulatedValues,
    ) {
        self.ingredient.accumulated_in(self.db, key_index)
    }

    #[cfg(feature = "accumulator")]
    #[allow(private_interfaces)]
    pub(crate) fn accumulated_revisions(
        &self,
        key_index: Id,
    ) -> Option<&'a crate::zalsa_local::QueryRevisions> {
        // What accumulates is a function's memo: a key of anything else has none.
        self.ingredient.accumulated_revisions(self.db, key_index)
    }

    pub(crate) fn keep_variants(&self, pass: &crate::variants::KeepPass) -> Option<(u64, u64)> {
        Some(self.ingredient.keep_variants(self.db, pass))
    }

    pub fn verify_persisted(&self, part: usize, parts: usize) {
        self.ingredient
            .verify_persisted(self.db, part, parts);
    }

    pub fn verify_persisted_by_closure(&self) {
        self.ingredient
            .verify_persisted_by_closure(self.db);
    }

    pub fn verify_persisted_key(&self, input: Id) {
        self.ingredient
            .verify_persisted_key(self.db, input);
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

pub trait Ingredient<Db: Database>: PersistBase<Db> + Any + fmt::Debug + Send + Sync {
    /// Gives this ingredient to `visitor`, by the method of its kind (see [`Visitor`]): the ingredient says what it is, so a visitor is
    /// never given a capability that the ingredient does not have, and nothing is asked of it at run time.
    fn accept<Db: Database, V: crate::storage_layout::Visitor<Db>>(&self, visitor: V) -> V::Out
    where
        Self: Sized,
    {
        visitor.other(self)
    }

    fn debug_name(&self) -> &'static str;
    fn location(&self) -> &'static Location;
    fn jar_kind(&self) -> JarKind;

    /// Enumerate owned struct identities without extending their lifetime or exposing fields.
    /// The capability guarantees that slot identities cannot change during the scan.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    fn inspect_ids(&self, _inspection: crate::zalsa::IngredientInspection<'_>) -> Vec<Id> {
        Vec::new()
    }

    /// Whether `id` still names this slot's generation, without validating or reviving its key.
    #[doc(hidden)]
    #[cfg(feature = "persistence")]
    fn inspect_slot_matches(&self, _slots: crate::zalsa::SlotsStable<'_>, _id: Id) -> bool {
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
    fn maybe_changed_after(
        &self,
        at: crate::key::Resident<'_, Db::Jars>,
        input: Id,
        revision: Revision,
    ) -> VerifyResult;

    /// A number standing for what a dependency on `input` holds now, brought up to date first: the same for the same value in any process of one saved state, in which
    /// interned ids are never reused. `None` for what cannot be told so, and a result that depends on it is not given back by it (see [`crate::variants`]).
    #[doc(hidden)]
    #[cfg(feature = "persistence")]
    fn fingerprint(&self, _db: OwnDatabase<'_>, _input: Id) -> Option<u64> {
        None
    }

    /// Whether this is the ingredient of a tracked struct, whose slots are another struct's once its own is gone: a handle to one is only good while it is that struct.
    /// Its [`Self::fingerprint`] says whether it is.
    #[doc(hidden)]
    fn is_tracked_struct(&self) -> bool {
        false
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
    fn set_dormant(&self, _zalsa: OwnZalsa<'_>, _id: Id) {}

    /// Whether the struct of `id` is marked so.
    #[doc(hidden)]
    fn is_dormant(&self, _zalsa: &Zalsa<Db::Jars>, _id: Id) -> bool {
        false
    }

    #[cfg(feature = "persistence")]
    /// Whether a tracked field changed after `revision`, with query execution and
    /// slot reuse excluded by the inspection. A missing generation requires replay.
    #[doc(hidden)]
    fn struct_fields_changed_after(
        &self,
        _inspection: crate::zalsa::IngredientInspection<'_>,
        _id: Id,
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
    fn memo<'db>(&'db self, _zalsa: &'db Zalsa<Db::Jars>, _input: Id) -> Option<crate::function::ErasedMemo<'db>> {
        None
    }

    /// The value specified for `output_key` is valid in the current revision, as the query `executor` that specified it was found green.
    #[doc(hidden)]
    fn mark_validated_output(&self, _zalsa: &Zalsa<Db::Jars>, _executor: DatabaseKeyIndex, _output_key: Id) {}

    /// Refresh and borrow the revisions of the memo at `key_index` through its owning database, for the values that accumulated in it.
    #[cfg(all(feature = "accumulator", feature = "persistence"))]
    #[doc(hidden)]
    fn accumulated_revisions<'db>(
        &'db self,
        _db: OwnDatabase<'db>,
        _key_index: Id,
    ) -> Option<&'db crate::zalsa_local::QueryRevisions> {
        None
    }

    /// The memo for `input` while `inspection` excludes writes to this ingredient's storage.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    fn inspected_memo<'db>(
        &'db self,
        _inspection: crate::zalsa::IngredientInspection<'db>,
        _input: Id,
    ) -> Option<crate::function::ErasedMemo<'db>> {
        None
    }

    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    fn sync_table(&self) -> Option<&crate::function::SyncTable> {
        None
    }

    /// As `SyncTable::peek_claim` for the query at `key`, whose cell is found by its slot: the key of a struct that is gone is not claimed.
    #[doc(hidden)]
    fn peek_claim<'db>(
        &'db self,
        _zalsa: &'db Zalsa<Db::Jars>,
        _key: Id,
        _reentrant: crate::function::Reentrancy,
    ) -> Option<crate::function::ClaimResult<'db, Db::Jars, ()>> {
        None
    }

    /// As `SyncTable::mark_as_transfer_target` for the query at `key`.
    #[doc(hidden)]
    fn mark_as_transfer_target<'db>(
        &'db self,
        _zalsa: &'db Zalsa<Db::Jars>,
        _key: Id,
    ) -> Option<crate::function::SyncOwner> {
        None
    }

    /// Takes the memo of this query out of the slot that `guard` holds, as what every memo is.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    fn take_erased(
        &self,
        _guard: &mut crate::table::column::SlotGuardMut<'_>,
    ) -> Option<Box<dyn crate::table::memo::Memo>> {
        None
    }

    /// Start or stop keeping the memos that running a query again replaces (see `Zalsa::record_memo_layer`).
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    fn record_replaced_memos(&self, _access: crate::zalsa::OwnReclamation<'_, '_>, _on: bool) {}

    /// The memos replaced while recording, as they were, the first of each key (recording stops), and those of the keys in `emptied`, as a set of
    /// the memos of this query.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    fn layer_slots(
        &self,
        _access: crate::zalsa::OwnReclamation<'_, '_>,
        _created: &crate::hash::FxHashSet<Id>,
        _emptied: Vec<Id>,
    ) -> (Option<crate::zalsa::OwnedSlots>, Vec<Id>) {
        (None, Vec::new())
    }

    /// A set of empty entries for the slots of `ids`: swapping it puts what is in them in the set.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    fn empty_slots(
        &self,
        _access: crate::zalsa::OwnReclamation<'_, '_>,
        _ids: Vec<Id>,
    ) -> Option<crate::zalsa::OwnedSlots> {
        None
    }

    /// The keys that got a memo for the first time while recording.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    fn take_created_memo_keys(&self) -> Vec<Id> {
        Vec::new()
    }

    /// Returns information about the current provisional status of `input`: a provisional value, a poisoned provisional memo, or finalized and
    /// in which iteration. `None` if `input` doesn't exist.
    #[doc(hidden)]
    fn provisional_status<'db>(
        &'db self,
        _zalsa: &'db Zalsa<Db::Jars>,
        _input: Id,
    ) -> Option<crate::function::ProvisionalStatus<'db>> {
        None
    }

    /// Invoked when `stale_key` was made by `executor` in a previous revision, but is NOT made in the current one: a tracked struct clears out
    /// the stale value so others cannot read it, and says it did. Nothing else is deleted that way (what a query specifies stays, stale, until
    /// it is read again), so for every other ingredient this is a no-op that the compiler sees.
    #[doc(hidden)]
    fn delete_stale(
        &self,
        _zalsa: OwnZalsa<'_, Db::Jars>,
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
        _reader: &crate::zalsa::MemoReader<'_>,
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
        _zalsa: &Zalsa<Db::Jars>,
        _id: Id,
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
    fn reset_for_new_revision(&mut self, _table: &mut Table) {}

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

    fn fmt_index(&self, index: Id, fmt: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt_index(self.debug_name(), index, fmt)
    }
    /// Refresh and borrow accumulated values through their owning database ([`Linked::accumulated_in`]).
    #[cfg(all(feature = "accumulator", feature = "persistence"))]
    #[doc(hidden)]
    fn accumulated_in<'db>(
        &'db self,
        db: OwnDatabase<'db>,
        key_index: Id,
    ) -> (
        Option<&'db crate::accumulator::accumulated_map::AccumulatedMap>,
        crate::accumulator::accumulated_map::InputAccumulatedValues,
    ) {
        self.accumulated(db.at, key_index)
    }

    /// What values were accumulated during the creation of the value at `key_index`
    /// (if any).
    /// Prefer [`Self::accumulated_in`] when a database borrow is available.
    ///
    /// The database comes with its storage, which only this crate makes, so it is not a database that
    /// can be of a type that this ingredient has no view of.
    #[cfg(feature = "accumulator")]
    fn accumulated<'db>(
        &'db self,
        at: crate::key::Resident<'db, Db::Jars>,
        key_index: Id,
    ) -> (
        Option<&'db crate::accumulator::accumulated_map::AccumulatedMap>,
        crate::accumulator::accumulated_map::InputAccumulatedValues,
    ) {
        let _ = (at, key_index);
        (
            None,
            crate::accumulator::accumulated_map::InputAccumulatedValues::Empty,
        )
    }

    /// Returns memory usage information about any instances of the ingredient,
    /// if applicable.
    ///
    /// The inspection proves that the storage is exclusively borrowed: no query execution or
    /// mutation can overlap the traversal.
    #[cfg(feature = "salsa_unstable")]
    fn memory_usage(
        &self,
        _inspection: crate::zalsa::IngredientInspection<'_, Db::Jars>,
    ) -> Option<Vec<crate::database::SlotInfo>> {
        None
    }

    /// Whether this ingredient will be persisted with the database.
    fn is_persistable(&self) -> bool {
        false
    }

    /// How many slots of this ingredient exist (a tracked struct's deleted ones included), or `None` for what is
    /// not a struct. Counted from the table, so nothing is read or marked as read.
    #[cfg(feature = "persistence")]
    fn slot_count(&self, _zalsa: &Zalsa) -> Option<u64> {
        None
    }

    /// The ids of the structs of this ingredient that exist, or none for what is not a tracked struct. Read from the table:
    /// nothing is read of a struct or marked as read.
    #[cfg(feature = "persistence")]
    fn live_struct_ids(&self, _zalsa: OwnZalsa<'_>) -> Vec<Id> {
        Vec::new()
    }

    /// What became of `id`, an id of this ingredient. Only a tracked struct is ever deleted.
    fn existence(&self, _zalsa: &Zalsa<Db::Jars>, _id: Id) -> crate::Existence {
        crate::Existence::Exists
    }

    /// How many of this ingredient's memos hold a computed or decoded value in memory.
    /// If `inputs` is present, visit only memos keyed directly by those IDs.
    /// The inspection capability excludes query execution and slot reuse.
    #[cfg(feature = "persistence")]
    fn values_in_memory(
        &self,
        _inspection: crate::zalsa::IngredientInspection<'_>,
        _inputs: Option<&FxHashSet<Id>>,
    ) -> u64 {
        0
    }

    /// Says every handle that this ingredient's memos hold to `tracer`.
    /// The inspection capability excludes query execution and slot reuse, so none is added or freed meanwhile.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    fn trace_values(
        &self,
        _inspection: crate::zalsa::IngredientInspection<'_>,
        _tracer: &mut dyn crate::Tracer,
    ) {
    }

    /// Drop one memo's computed or decoded value if it can be recovered later.
    /// Returns whether the memo held a value before the attempt, including values
    /// that cannot be dropped. Persisted queries are excluded unless requested.
    /// The mutation is of this ingredient, as it is the one that was called, and excludes memo borrowers.
    #[cfg(feature = "persistence")]
    fn drop_value_in_memory(
        &self,
        _access: crate::zalsa::OwnMemo<'_>,
        _include_persisted: bool,
    ) -> bool {
        false
    }

    #[cfg(feature = "persistence")]
    /// Free superseded allocations at an exclusive boundary without a revision or LRU pass.
    fn drain_deferred_memos(&mut self) -> usize {
        0
    }

    #[cfg(feature = "persistence")]
    /// Retire exactly one indexed function/input pair; never enumerate or refresh inputs.
    ///
    /// The mutation is of this ingredient, as it is the one that was called, and excludes memo borrowers.
    fn retire_owned_value(
        &self,
        _access: crate::zalsa::OwnMemo<'_>,
        #[cfg(feature = "persistence")] _batch: Option<&mut crate::spill::SpillBatch<'_>>,
        _report: &mut crate::OwnerRetirementReport,
    ) -> Result<(), crate::ownership::RetireError> {
        Ok(())
    }

    /// Set up a tracked function from the views the database has registered, so that a memo that
    /// depends on it can be verified before anything has called it. Does nothing for the others,
    /// and for a function whose view has not been registered.
    fn init_view_caster(&self, _zalsa: OwnZalsa<'_, Db::Jars>) {}

    #[cfg(feature = "persistence")]
    /// Require replay while retaining the memo's payload and output identities.
    fn invalidate_memo(&self, _access: crate::zalsa::OwnMemo<'_>) {}

    /// Say that a memo the ingredient holds was replaced.
    #[cfg(feature = "persistence")]
    fn touch_memos(&self) {}

    /// Whether there is data to serialize for this ingredient.
    ///
    /// If this returns `false`, the ingredient will not be serialized, even if `is_persistable`
    /// returns `true`.
    fn should_serialize(&self, _zalsa: &Zalsa<Db::Jars>) -> bool {
        false
    }

    /// Serialize the ingredient.
    ///
    /// This function should invoke the provided callback with a reference to an object implementing [`erased_serde::Serialize`].
    ///
    /// The inspection retains exclusive storage access until the callback returns.
    // See <https://github.com/dtolnay/erased-serde/issues/113> for why this callback signature is necessary, instead
    // of providing an `erased_serde::Serializer` directly.
    #[cfg(feature = "persistence")]
    fn serialize<'db>(
        &'db self,
        _inspection: crate::zalsa::IngredientInspection<'db>,
        _f: &mut dyn FnMut(&dyn erased_serde::Serialize),
    ) {
        unimplemented!("called `serialize` on ingredient where `should_serialize` returns `false`")
    }

    /// Deserialize the ingredient.
    #[cfg(feature = "persistence")]
    fn deserialize(
        &mut self,
        _zalsa: crate::zalsa::Decoding<'_>,
        _deserializer: &mut dyn erased_serde::Deserializer,
    ) -> Result<(), erased_serde::Error> {
        Err(<erased_serde::Error as serde::de::Error>::custom(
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
        _inspection: crate::zalsa::IngredientInspection<'_>,
        _id: Id,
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
    fn field_changed_at(&self, _zalsa: &Zalsa<Db::Jars>, _id: Id) -> Option<Revision> {
        None
    }

    // What an ingredient does to take part in memo layers: keeping the fields of tracked structs across a layer, and keeping the results of
    // a flip by what they read (see `crate::variants`). The ingredients that hold nothing a layer keeps leave these as they are.
    #[cfg(feature = "persistence")]
    /// Say how the fields of the struct are copied, so that a layer puts them back: for the ingredient of a tracked struct whose fields are of the type the function copies.
    #[doc(hidden)]
    fn keep_fields_with(&self, _cloner: Box<dyn std::any::Any>) -> bool {
        false
    }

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
    fn take_kept_fields(&self) -> Option<crate::zalsa::OwnedFields> {
        None
    }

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
    fn keep_variants(&self, _db: OwnDatabase<'_>, _pass: &crate::variants::KeepPass) -> (u64, u64) {
        (0, 0)
    }

    #[cfg(feature = "persistence")]
    /// The keys of the memos that said what they read in a flip and are still in their slots, which stop being pending.
    #[doc(hidden)]
    fn take_pending_variants(&self) -> Vec<(Id, crate::variants::Read)> {
        Vec::new()
    }

    #[cfg(feature = "persistence")]
    /// Keep the results that the sets of memos this made for a layer took out of their slots (see `MemoSlotSet::divert_kept`).
    #[doc(hidden)]
    fn drain_kept(&self) {}
}

/// What a layer holds of the fields of one ingredient's tracked structs. It is made by that ingredient and knows its type and its index, so
/// it says the handles that the fields hold, and puts them back, itself: nothing asks an ingredient, or recovers a type, to do either.
#[cfg(feature = "persistence")]
#[doc(hidden)]
pub trait KeptFieldSet: Send {
    /// Says every handle that the fields hold to `tracer`.
    #[doc(hidden)]
    fn trace_fields(&self, tracer: &mut dyn crate::Tracer);

    /// Exchange what the structs hold with what the set holds of them: the same whichever way it goes. The set is only ever offered the
    /// table of the storage that made it, as a layer is only put back into that storage.
    #[doc(hidden)]
    fn exchange(&mut self, access: crate::zalsa::TrackedFieldMutation<'_>);
}

/// What an ingredient does for persistence: saving and restoring it, verifying what was
/// restored, and spilling persisted values. Reached from an [`Ingredient`] through
/// [`Ingredient`], so that core code says where it reaches into persistence.
#[cfg(feature = "persistence")]
pub trait PersistIngredient<Db: Database> {
    /// Enumerate keys whose slots support shared memo traversal. Other keys are
    /// left to ordinary verification, which validates their creating queries.
    #[doc(hidden)]
    fn shared_memo_ids(&self, _zalsa: OwnZalsa<'_>) -> Vec<Id> {
        Vec::new()
    }
    /// What the memo of `input` read, for a query that is not saved: a dependency on it is a dependency on these. `None` for anything else, which is depended on as it is.
    #[doc(hidden)]
    fn unsaved_reads(
        &self,
        _zalsa: &Zalsa,
        _input: Id,
    ) -> Option<Vec<crate::zalsa_local::QueryEdge>> {
        None
    }
    /// The keys of the persisted memos that are not verified in the current revision.
    #[doc(hidden)]
    fn unverified_persisted(&self, _zalsa: &Zalsa, _into: &mut Vec<crate::DatabaseKeyIndex>) {}
    /// Verify the memo of `input`, if it is persisted and not current.
    /// Keys requiring their creator's validation are left to the ordinary query walk.
    #[doc(hidden)]
    fn verify_persisted_key(&self, _db: OwnDatabase<'_>, _input: Id) {}
    /// Whether `input`, a key of a query, is still the value it was, made so that it can be read in this revision. Only what is interned or a tracked struct can
    /// be gone: an input is there.
    #[doc(hidden)]
    fn key_is_there(&self, _zalsa: OwnZalsa<'_>, _input: Id) -> bool {
        true
    }
    /// Prepare a key for shared, non-executing memo traversal. Returning false leaves
    /// verification to the ordinary query walk. In particular, an old tracked output
    /// must not be read-locked before its creator has updated its fields.
    #[doc(hidden)]
    fn prepare_memo_key(&self, zalsa: OwnZalsa<'_>, input: Id) -> bool {
        self.key_is_there(zalsa, input)
    }
    /// Exact atomic field revision stamps of a live tracked output, without
    /// locking its fields. A missing slot or generation returns `None`.
    #[doc(hidden)]
    fn tracked_output_stamps(&self, _zalsa: OwnZalsa<'_>, _id: Id) -> Option<Box<[Revision]>> {
        None
    }
    /// Fingerprint a creator's fields without taking a revision read lock.
    /// The output is of this ingredient, as it is the one that was called; it is bound to its owning creator claim and storage.
    #[doc(hidden)]
    fn tracked_output_fingerprint(
        &self,
        _output: crate::function::outputs::OwnOutput<'_>,
    ) -> Option<u64> {
        None
    }
    /// Stage this ingredient's persisted payloads without releasing them.
    /// If `inputs` is present, visit only memos keyed directly by those IDs.
    ///
    /// The inspection capability excludes query execution and slot reuse.
    fn spill_persisted(
        &self,
        _inspection: crate::zalsa::IngredientInspection<'_>,
        _batch: &mut crate::spill::SpillBatch<'_>,
        _inputs: Option<&FxHashSet<Id>>,
    ) -> Result<(), crate::SpillWriteError> {
        Ok(())
    }
    /// Release one exact memo authorized by a successfully flushed batch.
    /// Returns whether that memo's RAM payload was completely released.
    ///
    /// The spill transaction retains exclusive access from preparation to commit.
    fn commit_spill(
        &self,
        _access: crate::zalsa::OwnMemo<'_>,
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
    fn verify_persisted(&self, _db: OwnDatabase<'_>, _part: usize, _parts: usize) {}
    /// Verify the persisted memos that what flattening them sees is enough to verify (see
    /// `flatten::Closure`), at the current revision. It runs no query, so ingredients can do it
    /// on several threads at once; the rest are verified by `verify_persisted`.
    fn verify_persisted_by_closure(&self, _db: OwnDatabase<'_>) {}
    /// Whether a persisted memo's dependency on `input` is saved as the watermark edge instead:
    /// the input is of the durability that rarely changes, and the memo is out of date whenever
    /// any such input has changed, without saying which.
    fn watermarked(&self, _zalsa: &Zalsa, _input: Id) -> bool {
        false
    }
    /// Whether this input is of the lowest durability, the one of what is written while the tool
    /// runs: what a loader writes is of a higher one.
    fn is_lowest_durability(&self, _zalsa: &Zalsa, _input: Id) -> bool {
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
        _inspection: crate::zalsa::IngredientInspection<'_>,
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
    fn all_verified_now(&self, _zalsa: &Zalsa) -> bool {
        true
    }
    /// Serialize with an explicit context retaining inner codec errors.
    ///
    /// The inspection retains exclusive storage access throughout the callback.
    fn serialize_with_errors<'db>(
        &'db self,
        inspection: crate::zalsa::IngredientInspection<'db>,
        _errors: &'db crate::save::SaveContext,
        f: &mut dyn FnMut(&dyn erased_serde::Serialize),
    ) {
        self.serialize(inspection, f);
    }
    /// Copy host configuration into a fresh ingredient with the same type and index.
    /// Cached values, allocation metadata, and query execution state must not be copied.
    fn copy_restore_configuration(&self, _target: &mut dyn Ingredient) {}
}

impl dyn Ingredient {
    /// Equivalent to the `downcast` method on `Any`.
    ///
    /// Because we do not have dyn-downcasting support, we need this workaround.
    pub fn assert_type<T: Any>(&self) -> &T {
        assert_eq!(
            self.type_id(),
            TypeId::of::<T>(),
            "ingredient `{self:?}` is not of type `{}`",
            std::any::type_name::<T>()
        );

        // SAFETY: We know that the underlying data pointer
        // refers to a value of type T because of the `TypeId` check above.
        unsafe { transmute_data_ptr(self) }
    }

    /// Equivalent to the `downcast` methods on `Any`.
    ///
    /// Because we do not have dyn-downcasting support, we need this workaround.
    ///
    /// # Safety
    ///
    /// The contained value must be of type `T`.
    pub(crate) unsafe fn assert_type_unchecked<T: Any>(&self) -> &T {
        debug_assert_eq!(
            self.type_id(),
            TypeId::of::<T>(),
            "ingredient `{self:?}` is not of type `{}`",
            std::any::type_name::<T>()
        );

        // SAFETY: Guaranteed by caller.
        unsafe { transmute_data_ptr(self) }
    }

    /// Equivalent to the `downcast` method on `Any`.
    ///
    /// Because we do not have dyn-downcasting support, we need this workaround.
    pub fn assert_type_mut<T: Any>(&mut self) -> &mut T {
        assert_eq!(
            Any::type_id(self),
            TypeId::of::<T>(),
            "ingredient `{self:?}` is not of type `{}`",
            std::any::type_name::<T>()
        );

        // SAFETY: We know that the underlying data pointer
        // refers to a value of type T because of the `TypeId` check above.
        unsafe { transmute_data_mut_ptr(self) }
    }
}

/// A helper function to show human readable fmt.
pub(crate) fn fmt_index(debug_name: &str, id: Id, fmt: &mut fmt::Formatter<'_>) -> fmt::Result {
    write!(fmt, "{debug_name}({id:?})")
}
