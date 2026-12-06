pub(crate) use maybe_changed_after::VerifyResult;
pub(crate) use memo::ErasedMemo;
pub(crate) use sync::{ClaimGuard, ClaimResult, Reentrancy, SyncGuard, SyncOwner, SyncTable};

use std::any::Any;
use std::fmt;
use std::ptr::NonNull;
use std::sync::OnceLock;
use std::sync::atomic::Ordering;

use crate::cycle::{CycleRecoveryStrategy, IterationStamp, ProvisionalStatus};
use crate::database::RawDatabase;
use crate::flatten::EdgeFlattener;
use crate::function::delete::DeletedEntries;
use crate::hash::{FxHashSet, FxIndexSet};
use crate::ingredient::Ingredient;
use crate::key::DatabaseKeyIndex;
use crate::plumbing::{self, MemoIngredientMap};
use crate::salsa_struct::SalsaStructInDb;
use crate::sync::Arc;
use crate::table::Table;
use crate::table::memo::{MemoSlot, MemoTableTypes};
use crate::views::DatabaseDownCaster;
use crate::zalsa::{IngredientIndex, JarKind, MemoIngredientIndex, Zalsa};
use crate::zalsa_local::QueryEdge;
use crate::{Cycle, Id, Revision};

#[cfg(feature = "accumulator")]
mod accumulated;
#[cfg(all(feature = "accumulator", feature = "persistence"))]
pub(crate) mod accumulator_graph;
mod backdate;
#[cfg(all(feature = "accumulator", feature = "persistence"))]
pub(crate) mod contribution_snapshot;
mod delete;
mod diff_outputs;
mod eviction;
mod execute;
mod fetch;
pub(crate) mod maybe_changed_after;
mod memo;
mod specify;
mod sync;

#[cfg(feature = "salsa_unstable")]
pub use eviction::Sieve;
pub use eviction::{
    EvictionPolicy, HasCapacity, Lru, NoopEviction, cap_capacities, lift_capacities,
};

pub type Memo<C> = memo::Memo<C>;

/// Configuration for a Salsa function ingredient.
///
/// # Safety
///
/// For every lifetime `'db`, `Output<'db>` must be safe for Salsa to retain
/// after erasing `'db` and to use after rebranding it with a later database
/// lifetime. This is guaranteed when the output implements [`crate::SalsaValue`]
/// or when it is the same `'static` type for every `'db`.
pub unsafe trait Configuration: Any {
    const DEBUG_NAME: &'static str;
    const LOCATION: crate::ingredient::Location;
    const PERSIST: bool;

    /// The database that this function is associated with.
    type DbView: ?Sized + crate::Database;

    /// The "salsa struct type" that this function is associated with.
    /// This can be just `salsa::Id` for functions that intern their arguments
    /// and are not clearly associated with any one salsa struct.
    type SalsaStruct<'db>: SalsaStructInDb;

    /// The input to the function
    type Input<'db>: Send + Sync;

    /// The value computed by the function.
    type Output<'db>: Send + Sync;

    /// The eviction policy for this function's memoized values.
    type Eviction: EvictionPolicy;

    /// Determines whether this function can recover from being a participant in a cycle
    /// (and, if so, how).
    const CYCLE_STRATEGY: CycleRecoveryStrategy;

    /// Invokes after a new result `new_value` has been computed for which an older memoized value
    /// existed `old_value`, or in fixpoint iteration. Returns true if the new value is equal to
    /// the older one.
    ///
    /// This invokes user code in form of the `Eq` impl.
    fn values_equal<'db>(old_value: &Self::Output<'db>, new_value: &Self::Output<'db>) -> bool;

    /// Convert from the id used internally to the value that execute is expecting.
    /// This is a no-op if the input to the function is a salsa struct.
    fn id_to_input(zalsa: &Zalsa, key: Id) -> Self::Input<'_>;

    /// Returns the size of any heap allocations in the output value, in bytes.
    fn heap_size(_value: &Self::Output<'_>) -> Option<usize> {
        None
    }

    /// Invoked when we need to compute the value for the given key, either because we've never
    /// computed it before or because the old one relied on inputs that have changed.
    ///
    /// This invokes the function the user wrote.
    fn execute<'db>(db: &'db Self::DbView, input: Self::Input<'db>) -> Self::Output<'db>;

    /// Get the cycle recovery initial value.
    ///
    /// `last_provisional_value` is `Some` when this query was a participant in a broader
    /// cycle and becomes a new cycle head. It contains the query's previous provisional
    /// result. Otherwise, it is `None`.
    fn cycle_initial<'db>(
        db: &'db Self::DbView,
        id: Id,
        last_provisional_value: Option<&Self::Output<'db>>,
        input: Self::Input<'db>,
    ) -> Self::Output<'db>;

    /// Decide what value to use for this cycle iteration. Takes ownership of the new value
    /// and returns an owned value to use.
    ///
    /// The function is called for every iteration of the cycle head, regardless of whether the cycle
    /// has converged (the values are equal).
    ///
    /// # Id
    ///
    /// The id can be used to uniquely identify the query instance. This can be helpful
    /// if the cycle function has to re-identify a value it returned previously.
    ///
    /// # Values
    ///
    /// The `last_provisional_value` is the value from the previous iteration of this cycle
    /// and `value` is the new value that was computed in the current iteration.
    ///
    /// # Iteration count
    ///
    /// The `iteration` parameter isn't guaranteed to start from zero or to be contiguous:
    ///
    /// * **Initial value**: `iteration` may be non-zero on the first call for a given query if that
    ///   query becomes the outermost cycle head after a nested cycle complete a few iterations. In this case,
    ///   `iteration` continues from the nested cycle's iteration count rather than resetting to zero.
    /// * **Non-contiguous values**: The iteration count can be non-contigious for cycle heads
    ///   that are only conditionally part of a cycle.
    ///
    /// # Return value
    ///
    /// The function should return the value to use for this iteration. This can be the `value`
    /// that was computed, or a different value (e.g., a fallback value). This cycle will continue
    /// iterating until the returned value equals the previous iteration's value.
    fn recover_from_cycle<'db>(
        db: &'db Self::DbView,
        cycle: &Cycle,
        last_provisional_value: &Self::Output<'db>,
        value: Self::Output<'db>,
        input: Self::Input<'db>,
    ) -> Self::Output<'db>;

    /// Serialize the output type using `serde`.
    ///
    /// Panics if the value is not persistable, i.e. `Configuration::PERSIST` is `false`.
    fn serialize<S>(value: &Self::Output<'_>, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: plumbing::serde::Serializer;

    /// Deserialize the output type using `serde`.
    ///
    /// Panics if the value is not persistable, i.e. `Configuration::PERSIST` is `false`.
    fn deserialize<'de, D>(deserializer: D) -> Result<Self::Output<'static>, D::Error>
    where
        D: plumbing::serde::Deserializer<'de>;
}

/// What a memo says of itself that bulk certification needs (see [`crate::certify`]): read from the memo, with nothing run and
/// nothing marked.
pub(crate) struct CertifyView<'db> {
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
    memo: ErasedMemo<'db>,
}

impl CertifyView<'_> {
    #[cfg(feature = "accumulator")]
    pub(crate) fn accumulated(
        &self,
    ) -> crate::accumulator::accumulated_map::InputAccumulatedValues {
        use crate::accumulator::accumulated_map::InputAccumulatedValues;
        let revisions = &self.memo.header().revisions;
        if revisions.accumulated().is_some() {
            InputAccumulatedValues::Any
        } else {
            revisions.accumulated_inputs.load()
        }
    }

    /// Say that the memo is valid in the current revision, as a shallow verification does: verified now, and what it output validated.
    pub(crate) fn mark(
        &self,
        zalsa: &Zalsa,
        key: DatabaseKeyIndex,
        #[cfg(feature = "accumulator")]
        inputs: crate::accumulator::accumulated_map::InputAccumulatedValues,
    ) {
        let header = self.memo.header();
        // Publish the accumulator summary before marking the memo verified, just
        // as ordinary deep verification does.
        #[cfg(feature = "accumulator")]
        header
            .revisions
            .update_accumulated_inputs(zalsa, key, inputs);
        header.mark_as_verified(zalsa, key);
        header.mark_outputs_as_verified(zalsa, key);
    }
}

/// The function-specific interface for an [`Ingredient`].
///
/// This type is public because it appears in the public [`Ingredient`] trait, but it can only be
/// constructed and used inside salsa.
#[doc(hidden)]
pub struct FunctionIngredientRef<'db> {
    ingredient: &'db dyn FunctionIngredient,
}

impl<'db> FunctionIngredientRef<'db> {
    fn new(ingredient: &'db dyn FunctionIngredient) -> Self {
        Self { ingredient }
    }

    #[cfg(all(feature = "accumulator", feature = "persistence"))]
    pub(crate) fn accumulator_summary_changed(&self) {
        self.ingredient.accumulator_summary_changed();
    }

    pub(crate) fn memo(&self, zalsa: &'db Zalsa, input: Id) -> Option<ErasedMemo<'db>> {
        self.ingredient.memo(zalsa, input)
    }

    pub(crate) fn sync_table(&self) -> &'db SyncTable {
        self.ingredient.sync_table()
    }

    /// Where this query's memo for `input` is in the memo table of `input`.
    pub(crate) fn memo_index_for(&self, zalsa: &Zalsa, input: Id) -> MemoIngredientIndex {
        self.ingredient.memo_index_for(zalsa, input)
    }

    /// Every key this query holds a memo for.
    pub(crate) fn memo_keys(&self, zalsa: &Zalsa) -> Vec<Id> {
        self.ingredient.memo_keys(zalsa)
    }

    pub(crate) fn record_replaced_memos(&self, on: bool) {
        self.ingredient.record_replaced_memos(on);
    }

    pub(crate) fn take_replaced_memos(&self) -> Vec<(Id, Box<dyn std::any::Any + Send>)> {
        self.ingredient.take_replaced_memos()
    }

    /// The memos that made tracked structs and were replaced while recording, as [`Self::take_replaced_memos`] gives those that made none: those that can be put back, and the
    /// keys of those that cannot.
    ///
    /// # Safety
    ///
    /// The caller has exclusive access to the storage.
    pub(crate) unsafe fn take_replaced_struct_makers(
        &self,
        zalsa: &Zalsa,
        restorable: &dyn Fn(IngredientIndex) -> bool,
    ) -> (Vec<(Id, Box<dyn std::any::Any + Send>)>, Vec<Id>) {
        unsafe {
            self.ingredient
                .take_replaced_struct_makers(zalsa, restorable)
        }
    }

    /// The structs the memo of a key made, as the ingredient of each and its id.
    ///
    /// # Safety
    ///
    /// The caller has exclusive access to the storage.
    pub(crate) unsafe fn made_structs(&self, zalsa: &Zalsa, id: Id) -> Vec<(IngredientIndex, Id)> {
        unsafe { self.ingredient.made_structs(zalsa, id) }
    }

    pub(crate) fn take_created_memo_keys(&self) -> Vec<Id> {
        self.ingredient.take_created_memo_keys()
    }

    pub(crate) fn memo_slot_index(&self, zalsa: &Zalsa, input: Id) -> MemoIngredientIndex {
        self.ingredient.memo_slot_index(zalsa, input)
    }

    /// # Safety
    ///
    /// The caller has exclusive access to the storage.
    pub(crate) unsafe fn make_memos_out_of_date(&self, zalsa: &Zalsa, ids: &[Id]) {
        // SAFETY: The caller has exclusive access.
        unsafe { self.ingredient.make_memos_out_of_date(zalsa, ids) }
    }

    /// # Safety
    ///
    /// The caller has exclusive access to the storage: no query runs and nothing borrows a memo.
    pub(crate) unsafe fn swap_in_memos(
        &self,
        zalsa: &Zalsa,
        entries: Vec<(Id, Box<dyn std::any::Any + Send>)>,
    ) -> Vec<(Id, Option<Box<dyn std::any::Any + Send>>)> {
        // SAFETY: The caller has exclusive access.
        unsafe { self.ingredient.swap_in_memos(zalsa, entries) }
    }

    /// Every key of the struct this query is of, with or without a memo.
    pub(crate) fn certify_keys(&self, zalsa: &Zalsa) -> Vec<Id> {
        self.ingredient.certify_keys(zalsa)
    }

    /// What the memo of `input` says of itself for bulk certification.
    ///
    /// # Safety
    ///
    /// The caller has exclusive access to the storage: no query runs and nothing is replaced for `'db`.
    pub(crate) unsafe fn certify_view(
        &self,
        zalsa: &'db Zalsa,
        input: Id,
    ) -> Option<CertifyView<'db>> {
        // SAFETY: The caller has exclusive access.
        unsafe { self.ingredient.certify_view(zalsa, input) }
    }

    /// Returns the cached memo for `input`, relying on the caller to prevent its storage from
    /// being reused or freed (unlike [`Self::memo`], which asserts that an interned key was
    /// interned in the latest revision, and so fails for the memos of keys that have been idle).
    ///
    /// # Safety
    ///
    /// The caller must prevent database writes for `'db`, including query execution that can
    /// reuse slots or modify memos. Concurrent read-only access is allowed.
    pub(crate) unsafe fn memo_unchecked(
        &self,
        zalsa: &'db Zalsa,
        input: Id,
    ) -> Option<ErasedMemo<'db>> {
        // SAFETY: The caller prevents database writes.
        unsafe { self.ingredient.memo_unchecked(zalsa, input) }
    }

    /// Returns information about the current provisional status of `input`.
    ///
    /// Is it a provisional value, a poisoned provisional memo, or has it been finalized and in
    /// which iteration.
    ///
    /// Returns `None` if `input` doesn't exist.
    pub(crate) fn provisional_status(
        &self,
        zalsa: &'db Zalsa,
        input: Id,
    ) -> Option<ProvisionalStatus<'db>> {
        self.ingredient.provisional_status(zalsa, input)
    }
}

pub(crate) trait FunctionIngredient: Send + Sync {
    #[cfg(all(feature = "accumulator", feature = "persistence"))]
    fn accumulator_summary_changed(&self);

    fn memo<'db>(&'db self, zalsa: &'db Zalsa, input: Id) -> Option<ErasedMemo<'db>>;

    /// # Safety
    ///
    /// The caller must prevent database writes for `'db`, including query execution that can
    /// reuse slots or modify memos. Concurrent read-only access is allowed.
    unsafe fn memo_unchecked<'db>(
        &'db self,
        zalsa: &'db Zalsa,
        input: Id,
    ) -> Option<ErasedMemo<'db>>;

    fn sync_table(&self) -> &SyncTable;

    /// Where this query's memo for `input` is in the memo table of `input`.
    fn memo_index_for(&self, zalsa: &Zalsa, input: Id) -> MemoIngredientIndex;

    /// Every key this query holds a memo for.
    fn memo_keys(&self, zalsa: &Zalsa) -> Vec<Id>;

    /// Start or stop keeping the memos that running a query again replaces (see `Zalsa::record_memo_layer`).
    fn record_replaced_memos(&self, on: bool);

    /// The memos replaced while recording, as they were, the first of each key; recording stops.
    fn take_replaced_memos(&self) -> Vec<(Id, Box<dyn std::any::Any + Send>)>;

    /// The memos that made tracked structs and were replaced while recording. One whose run since made the same structs, of kinds whose fields are put back, is given back to
    /// be put back with them; the key of any other is given to be made out of date at each swap.
    ///
    /// # Safety
    ///
    /// The caller has exclusive access to the storage.
    unsafe fn take_replaced_struct_makers(
        &self,
        zalsa: &Zalsa,
        restorable: &dyn Fn(IngredientIndex) -> bool,
    ) -> (Vec<(Id, Box<dyn std::any::Any + Send>)>, Vec<Id>);

    /// The structs the memo of a key made.
    ///
    /// # Safety
    ///
    /// The caller has exclusive access to the storage.
    unsafe fn made_structs(&self, zalsa: &Zalsa, id: Id) -> Vec<(IngredientIndex, Id)>;

    /// The keys that got a memo for the first time while recording.
    fn take_created_memo_keys(&self) -> Vec<Id>;

    /// Where this query's memo for `input` is, for taking it out of its slot.
    fn memo_slot_index(&self, zalsa: &Zalsa, input: Id) -> MemoIngredientIndex;

    /// Make the memos of these keys out of date, so that what reads them runs them again.
    ///
    /// # Safety
    ///
    /// The caller has exclusive access to the storage.
    unsafe fn make_memos_out_of_date(&self, zalsa: &Zalsa, ids: &[Id]);

    /// Put these memos in the slots of their keys, and give back the ones that were there.
    ///
    /// # Safety
    ///
    /// The caller has exclusive access to the storage: no query runs and nothing borrows a memo.
    unsafe fn swap_in_memos(
        &self,
        zalsa: &Zalsa,
        entries: Vec<(Id, Box<dyn std::any::Any + Send>)>,
    ) -> Vec<(Id, Option<Box<dyn std::any::Any + Send>>)>;

    /// What the memo of `input` says of itself for bulk certification, or `None` if there is no memo.
    ///
    /// # Safety
    ///
    /// The caller has exclusive access to the storage: no query runs and nothing is replaced for `'db`.
    unsafe fn certify_view<'db>(
        &'db self,
        zalsa: &'db Zalsa,
        input: Id,
    ) -> Option<CertifyView<'db>>;

    /// Every key of the struct this query is of: those that have a memo, and those that have not.
    fn certify_keys(&self, zalsa: &Zalsa) -> Vec<Id>;

    /// Returns information about the current provisional status of `input`.
    ///
    /// Is it a provisional value, a poisoned provisional memo, or has it been finalized and in
    /// which iteration.
    ///
    /// Returns `None` if `input` doesn't exist.
    fn provisional_status<'db>(
        &'db self,
        zalsa: &'db Zalsa,
        input: Id,
    ) -> Option<ProvisionalStatus<'db>>;
}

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
pub struct IngredientImpl<C: Configuration> {
    /// The ingredient index we were assigned in the database.
    /// Used to construct `DatabaseKeyIndex` values.
    index: IngredientIndex,

    /// The index for the memo/sync tables
    ///
    /// This may be a [`crate::memo_ingredient_indices::MemoIngredientSingletonIndex`] or a
    /// [`crate::memo_ingredient_indices::MemoIngredientIndices`], depending on whether the
    /// tracked function's struct is a plain salsa struct or an enum `#[derive(Supertype)]`.
    memo_ingredient_indices: <C::SalsaStruct<'static> as SalsaStructInDb>::MemoIngredientMap,

    /// Eviction policy - type determined by Configuration.
    /// Used to find memos to throw out when we have too many memoized values.
    eviction: C::Eviction,

    #[cfg(feature = "persistence")]
    eviction_capacity: usize,

    /// An downcaster to `C::DbView`.
    ///
    /// # Safety
    ///
    /// The supplied database must be be the same as the database used to construct the [`Views`]
    /// instances that this downcaster was derived from.
    view_caster: OnceLock<DatabaseDownCaster<C::DbView>>,

    sync_table: SyncTable,

    /// When `fetch` and friends execute, they return a reference to the
    /// value stored in the memo. Its lifetime is tied to the `&self`
    /// reference we start with. This means that whenever we remove something
    /// from `memo_map` with an `&self` reference, there *could* be references to its
    /// internals still in use. Therefore we push the memo into this queue and
    /// only *actually* free up memory when we have `&mut self`.
    ///
    /// You might think that we could do this only if the memo was verified in the
    /// current revision: you would be right, but we are being defensive, because
    /// we don't know that we can trust the database to give us the same runtime
    /// everytime and so forth.
    deleted_entries: DeletedEntries<C>,

    /// Set when a memo is inserted, replaced, dropped or spilled (see `generation`).
    touched: crate::generation::Touched,

    /// The first of the sets a restore gave this ingredient's memos, among all those restored, and how many
    /// there were: what a save that keeps the chunks of the last state numbers its sets from (see `chunks`).
    #[cfg(feature = "persistence")]
    restored_sets: Option<crate::flatten::SavedSets>,

    /// While a layer is being recorded: the memos that a query running again replaced, as they were, in the order they were replaced. They are kept and not freed, so that
    /// the state before the flip can be put back (see `Zalsa::end_memo_layer`).
    recorded: std::sync::Mutex<Option<Vec<(Id, delete::SharedBox<memo::Memo<C>>)>>>,

    /// While a layer is being recorded: the keys of the memos that made tracked structs and were replaced. What they made cannot be put back by putting them back, so they are
    /// not kept: they are made out of date at each swap, and run again against the state that is swapped in.
    recorded_stale: std::sync::Mutex<Vec<(Id, delete::SharedBox<memo::Memo<C>>)>>,

    /// Whether a layer is being recorded: looked at before the log is, so that a query that runs again when nothing is recorded takes no lock.
    recording: std::sync::atomic::AtomicBool,

    /// While a layer is being recorded: the keys that got a memo for the first time, which the state before the flip does not have.
    recorded_created: std::sync::Mutex<Vec<Id>>,

    /// What the memos of the layer being recorded read, said while it was in force: each moves to `variants` when the layer takes it out of its slot.
    pending_variants: std::sync::Mutex<crate::hash::FxHashMap<Id, crate::variants::Read>>,

    /// The kept results of each key, with what each read.
    variants: std::sync::Mutex<
        crate::hash::FxHashMap<Id, Vec<crate::variants::Kept<delete::SharedBox<memo::Memo<C>>>>>,
    >,

    /// The tracked structs each key's memos have made that a flip is why they stopped, or started, making them: kept allocated and given back to the next run
    /// that makes them, so that a struct a context declares is the same struct each time the context is flipped in, in this process or a later one.
    held: std::sync::Mutex<crate::hash::FxHashMap<Id, Vec<(crate::tracked_struct::Identity, Id)>>>,
    /// Whether there is a held struct: looked at before the map is.
    has_held: std::sync::atomic::AtomicBool,

    /// What a state holds of a kept result that was given back, for it to be kept again as it is: one that reads the same is the same result.
    given_back: std::sync::Mutex<crate::hash::FxHashMap<Id, (crate::variants::Read, Arc<[u8]>)>>,

    /// Whether there is a kept result: looked at before the map is, so that a query that runs when none is takes no lock.
    has_variants: std::sync::atomic::AtomicBool,

    /// Keep borrowed diagnostic payloads alive through this revision, even if
    /// their retained variant is adopted or replaced after the read.
    #[cfg(all(feature = "accumulator", feature = "persistence"))]
    contribution_reads: boxcar::Vec<std::sync::Arc<contribution_snapshot::ContributionSnapshot>>,
}

impl<C> IngredientImpl<C>
where
    C: Configuration,
{
    /// Hold `structs`, which a memo of `id` made.
    fn hold(
        &self,
        id: Id,
        structs: impl IntoIterator<Item = (crate::tracked_struct::Identity, Id)>,
    ) {
        let mut structs = structs.into_iter().peekable();
        if structs.peek().is_none() {
            return;
        }
        let mut held = self
            .held
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let of_key = held.entry(id).or_default();
        for (identity, made) in structs {
            of_key.retain(|(before, _)| *before != identity);
            of_key.push((identity, made));
        }
        self.has_held
            .store(true, std::sync::atomic::Ordering::Release);
        self.touched.touch();
    }

    /// The held structs of `id` that are still there, to start a run's identities from.
    fn held_of(&self, zalsa: &Zalsa, id: Id) -> Vec<(crate::tracked_struct::Identity, Id)> {
        if !self.has_held.load(std::sync::atomic::Ordering::Acquire) {
            return Vec::new();
        }
        let held = self
            .held
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(of_key) = held.get(&id) else {
            return Vec::new();
        };
        let there = |made: Id| {
            zalsa
                .lookup_ingredient(zalsa.ingredient_index(made))
                .existence(zalsa, made)
                == crate::Existence::Exists
        };
        of_key
            .iter()
            .copied()
            .filter(|&(_, made)| there(made))
            .collect()
    }

    /// Of the structs a run of `id` did not make again, those to delete: none while a flip is recorded, which holds them, and not the held ones after.
    fn delete_of_stale(
        &self,
        zalsa: &Zalsa,
        id: Id,
        stale: &mut Vec<(crate::tracked_struct::Identity, Id)>,
    ) {
        if stale.is_empty() {
            return;
        }
        let dormant = |identity: &crate::tracked_struct::Identity, made: Id| {
            zalsa
                .lookup_ingredient(identity.ingredient_index())
                .set_dormant(zalsa, made)
        };
        if self.recording.load(std::sync::atomic::Ordering::Acquire) {
            for (identity, made) in stale.iter() {
                dormant(identity, *made);
            }
            self.hold(id, stale.drain(..));
        } else if self.has_held.load(std::sync::atomic::Ordering::Acquire)
            && let Some(of_key) = self
                .held
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(&id)
        {
            stale.retain(|(identity, made)| {
                let held = of_key.iter().any(|(held, _)| held == identity);
                if held {
                    dormant(identity, *made);
                }
                !held
            });
        }
    }

    /// Keep `memo` as a result of `id` that read `read`, in place of one kept that read the same.
    fn keep_variant(
        &self,
        id: Id,
        read: crate::variants::Read,
        memo: delete::SharedBox<memo::Memo<C>>,
    ) {
        let mut variants = self
            .variants
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let of_key = variants.entry(id).or_default();
        // To replace the one that reads the same, what each reads is wanted.
        #[cfg(feature = "persistence")]
        self.decode_kept(id, of_key);
        let mut given = self
            .given_back
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let saved = given
            .get(&id)
            .is_some_and(|(held, _)| *held == read)
            .then(|| given.remove(&id).map(|(_, saved)| saved))
            .flatten();
        of_key.retain(|kept| kept.held.as_ref().is_none_or(|(held, _)| *held != read));
        of_key.push(crate::variants::Kept {
            held: Some((read, memo)),
            saved,
            idle_since: None,
            used: true,
        });
        // What is saved of this ingredient is not what the state it was restored from holds.
        self.touched.touch();
        self.has_variants
            .store(true, std::sync::atomic::Ordering::Release);
    }

    pub fn new(
        index: IngredientIndex,
        memo_ingredient_indices: <C::SalsaStruct<'static> as SalsaStructInDb>::MemoIngredientMap,
        eviction_capacity: usize,
    ) -> Self {
        Self {
            index,
            memo_ingredient_indices,
            eviction: C::Eviction::new(eviction_capacity),
            #[cfg(feature = "persistence")]
            eviction_capacity,
            deleted_entries: Default::default(),
            touched: Default::default(),
            #[cfg(feature = "persistence")]
            restored_sets: None,
            recorded: std::sync::Mutex::new(None),
            recorded_stale: std::sync::Mutex::new(Vec::new()),
            recording: std::sync::atomic::AtomicBool::new(false),
            recorded_created: std::sync::Mutex::new(Vec::new()),
            pending_variants: Default::default(),
            variants: Default::default(),
            given_back: Default::default(),
            held: Default::default(),
            has_held: Default::default(),
            has_variants: Default::default(),
            #[cfg(all(feature = "accumulator", feature = "persistence"))]
            contribution_reads: Default::default(),
            view_caster: OnceLock::new(),
            sync_table: SyncTable::new(index),
        }
    }

    /// Set the view-caster for this tracked function ingredient, if it has
    /// not already been initialized.
    #[inline]
    pub fn get_or_init(
        &self,
        view_caster: impl FnOnce() -> DatabaseDownCaster<C::DbView>,
    ) -> &Self {
        // Note that we must set this lazily as we don't have access to the database
        // type when ingredients are registered into the `Zalsa`.
        self.view_caster.get_or_init(view_caster);
        self
    }

    #[inline]
    pub fn database_key_index(&self, key: Id) -> DatabaseKeyIndex {
        DatabaseKeyIndex::new(self.index, key)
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

    fn insert_memo<'db>(
        &'db self,
        zalsa: &'db Zalsa,
        id: Id,
        mut memo: memo::Memo<C>,
        memo_ingredient_index: MemoIngredientIndex,
    ) -> &'db memo::Memo<C> {
        if let Some(tracked_struct_ids) = memo.header.revisions.tracked_struct_ids_mut() {
            tracked_struct_ids.shrink_to_fit();
        }

        // We convert to a `NonNull` here as soon as possible because we are going to alias
        // into the `Box`, which is a `noalias` type.
        // FIXME: Use `Box::into_non_null` once stable
        let memo = NonNull::from(Box::leak(Box::new(memo)));

        let replaced = self.insert_memo_into_table_for(zalsa, id, memo, memo_ingredient_index);
        if replaced.is_none() && self.recording.load(std::sync::atomic::Ordering::Acquire) {
            self.recorded_created
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(id);
        }
        if let Some(old_value) = replaced {
            // While a layer is recorded, the memo that is replaced is kept as it was, and not freed with the revision: a memo that made tracked structs is not (what it
            // made is deleted when it is replaced, and cannot be put back by putting it back).
            // SAFETY: The replaced memo is alive until it is freed here or by the recording.
            let recording = self.recording.load(std::sync::atomic::Ordering::Acquire);
            let makes_structs = recording
                && unsafe { old_value.as_ref() }
                    .header
                    .tracked_output_ids()
                    .next()
                    .is_some();
            let mut kept = false;
            // A flip's result that said what it read is kept by that when another replaces it, and not freed: the next context of the layer, or the next run of this one.
            if let Some(read) = self
                .pending_variants
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&id)
            {
                self.keep_variant(id, read, delete::SharedBox(old_value));
                kept = true;
            } else if recording {
                let mut recorded = self
                    .recorded
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let (Some(log), false) = (recorded.as_mut(), makes_structs) {
                    log.push((id, delete::SharedBox(old_value)));
                    kept = true;
                } else if recorded.is_some() && makes_structs {
                    self.recorded_stale
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push((id, delete::SharedBox(old_value)));
                    kept = true;
                }
            }
            if !kept {
                // In case there is a reference to the old memo out there, we have to store it
                // in the deleted entries. This will get cleared when a new revision starts.
                //
                // SAFETY: Once the revision starts, there will be no outstanding borrows to the
                // memo contents, and so it will be safe to free.
                unsafe { self.deleted_entries.push(old_value) };
            }
        }
        // SAFETY: The table owns the memo until it is replaced. Clearing the displaced
        // memos in `self.deleted_entries` requires exclusive access to the ingredient.
        unsafe { memo.as_ref() }
    }

    #[inline]
    fn memo_ingredient_index(&self, zalsa: &Zalsa, id: Id) -> MemoIngredientIndex {
        self.memo_ingredient_indices.get_zalsa_id(zalsa, id)
    }

    /// Select keys without walking every allocated slot when retiring a few inputs.
    fn selected_entries<'a>(
        zalsa: &'a Zalsa,
        inputs: Option<&'a FxHashSet<Id>>,
    ) -> impl Iterator<Item = DatabaseKeyIndex> + 'a {
        let indices = inputs.map(|_| C::SalsaStruct::lookup_ingredient_index(zalsa));
        let selected = inputs.into_iter().flatten().filter_map(move |&id| {
            let ingredient = zalsa.ingredient_index(id);
            indices
                .as_ref()?
                .iter()
                .any(|index| index == ingredient)
                .then(|| DatabaseKeyIndex::new(ingredient, id))
        });
        selected.chain(C::SalsaStruct::entries(zalsa).take(if inputs.is_none() {
            usize::MAX
        } else {
            0
        }))
    }

    fn view_caster(&self) -> &DatabaseDownCaster<C::DbView> {
        self.view_caster
            .get()
            .expect("tracked function ingredients cannot be accessed before calling `init`")
    }
}

impl<C> FunctionIngredient for IngredientImpl<C>
where
    C: Configuration,
{
    #[cfg(all(feature = "accumulator", feature = "persistence"))]
    fn accumulator_summary_changed(&self) {
        self.touched.touch();
    }

    fn memo<'db>(&'db self, zalsa: &'db Zalsa, input: Id) -> Option<ErasedMemo<'db>> {
        // SAFETY: `self` is borrowed for `'db`, so `deleted_entries` retains every allocation
        // observed in this slot for that lifetime.
        let memo_slot = unsafe {
            MemoSlot::new(
                zalsa.memo_table_for::<C::SalsaStruct<'_>>(input),
                self.memo_ingredient_index(zalsa, input),
            )
        };

        memo_slot.get_erased()
    }

    unsafe fn memo_unchecked<'db>(
        &'db self,
        zalsa: &'db Zalsa,
        input: Id,
    ) -> Option<ErasedMemo<'db>> {
        // SAFETY: The caller prevents database writes, keeping the slot and memo alive for `'db`.
        let memo_slot = unsafe {
            MemoSlot::new(
                zalsa.table().dyn_memos_unchecked(input),
                self.memo_ingredient_index(zalsa, input),
            )
        };

        memo_slot.get_erased()
    }

    fn sync_table(&self) -> &SyncTable {
        &self.sync_table
    }

    fn memo_index_for(&self, zalsa: &Zalsa, input: Id) -> MemoIngredientIndex {
        self.memo_ingredient_index(zalsa, input)
    }

    fn memo_keys(&self, zalsa: &Zalsa) -> Vec<Id> {
        // Looked at through the unchecked table, which does not lock the struct a memo is keyed by: looking up a
        // memo through the checked one locks the struct for the revision, and a struct that is locked cannot be
        // deleted in it. This is called with exclusive access to the storage, and only looks.
        <C::SalsaStruct<'_> as SalsaStructInDb>::entries(zalsa)
            .filter(|entry| {
                // SAFETY: The caller has exclusive access to the storage: no query runs and nothing is replaced.
                unsafe { FunctionIngredient::memo_unchecked(self, zalsa, entry.key_index()) }
                    .is_some()
            })
            .map(|entry| entry.key_index())
            .collect()
    }

    fn record_replaced_memos(&self, on: bool) {
        let mut recorded = self
            .recorded
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if on {
            recorded.get_or_insert_with(Vec::new);
        } else {
            // What was kept is freed now.
            *recorded = None;
        }
        self.recording
            .store(on, std::sync::atomic::Ordering::Release);
    }

    fn take_replaced_memos(&self) -> Vec<(Id, Box<dyn std::any::Any + Send>)> {
        self.recording
            .store(false, std::sync::atomic::Ordering::Release);
        let log = self
            .recorded
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            .unwrap_or_default();
        let mut seen = rustc_hash::FxHashSet::default();
        log.into_iter()
            .filter_map(|(id, kept)| {
                // The first memo replaced for a key is the one that was there before: the later ones are the flipped state's own steps.
                let memo = std::mem::ManuallyDrop::new(kept);
                // SAFETY: The allocation is owned by the log entry, which is not dropped; the box is made from it once.
                let boxed = unsafe { Box::from_raw(memo.0.as_ptr()) };
                if seen.insert(id) {
                    Some((id, boxed as Box<dyn std::any::Any + Send>))
                } else {
                    None
                }
            })
            .collect()
    }

    unsafe fn take_replaced_struct_makers(
        &self,
        zalsa: &Zalsa,
        restorable: &dyn Fn(IngredientIndex) -> bool,
    ) -> (Vec<(Id, Box<dyn std::any::Any + Send>)>, Vec<Id>) {
        let log = std::mem::take(
            &mut *self
                .recorded_stale
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        let made = |memo: &memo::Memo<C>| -> Vec<(IngredientIndex, Id)> {
            let mut made: Vec<(IngredientIndex, Id)> = memo
                .header
                .revisions
                .tracked_struct_ids()
                .iter()
                .map(|&(identity, id)| (identity.ingredient_index(), id))
                .collect();
            made.sort_unstable_by_key(|(index, id)| (index.as_u32(), id.as_bits()));
            made
        };
        let (mut put_back, mut stale) = (Vec::new(), Vec::new());
        let mut seen = rustc_hash::FxHashSet::default();
        for (id, kept) in log {
            // The first memo replaced for a key is the one that was there before.
            if !seen.insert(id) {
                continue;
            }
            // SAFETY: The kept memo is alive until it is freed here or given to the layer; the one in the slot is read with the storage exclusive.
            let same = unsafe {
                let before = made(kept.0.as_ref());
                let mut now = FunctionIngredient::made_structs(self, zalsa, id);
                now.sort_unstable_by_key(|(index, id)| (index.as_u32(), id.as_bits()));
                // Said, so that why a maker is not put back, and runs again at every swap, is read: by what it made that it did not make before, or by the kind of struct.
                if now != before {
                    let of = |made: &[(IngredientIndex, Id)],
                              other: &[(IngredientIndex, Id)]|
                     -> Vec<&'static str> {
                        made.iter()
                            .filter(|entry| !other.contains(entry))
                            .map(|(index, _)| zalsa.lookup_ingredient(*index).debug_name())
                            .collect()
                    };
                    ::tracing::info!(
                        target: "salsa::layers",
                        query = C::DEBUG_NAME,
                        only_before = ?of(&before, &now),
                        only_now = ?of(&now, &before),
                        key = id.as_bits(),
                        "a memo is not put back: the flip's run did not make the same structs"
                    );
                }
                if now == before
                    && let Some((index, _)) = before.iter().find(|(index, _)| !restorable(*index))
                {
                    ::tracing::info!(
                        target: "salsa::layers",
                        query = C::DEBUG_NAME,
                        made = zalsa.lookup_ingredient(*index).debug_name(),
                        key = id.as_bits(),
                        "a memo that made the same structs is not put back: the layer does not put back the fields of one of them"
                    );
                }
                now == before && before.iter().all(|(index, _)| restorable(*index))
            };
            if same {
                let memo = std::mem::ManuallyDrop::new(kept);
                // SAFETY: The allocation is owned by the log entry, which is not dropped; the box is made from it once.
                let boxed = unsafe { Box::from_raw(memo.0.as_ptr()) };
                put_back.push((id, boxed as Box<dyn std::any::Any + Send>));
            } else {
                // What only the flip's memo made is held: the run that makes the state's own again is seeded from that memo, and does not make it.
                // SAFETY: The kept memo is alive until it is freed below; the one in the slot is read with the storage exclusive.
                unsafe {
                    let before = kept
                        .0
                        .as_ref()
                        .header
                        .revisions
                        .tracked_struct_ids()
                        .to_vec();
                    // The caller restored its inputs before ending the layer,
                    // so a native argument tuple may be idle in this revision.
                    // Exclusive storage access keeps its slot alive while we
                    // inspect the maker, without validating or executing it.
                    if let Some(now) = FunctionIngredient::memo_unchecked(self, zalsa, id) {
                        self.hold(
                            id,
                            now.header()
                                .revisions
                                .tracked_struct_ids()
                                .iter()
                                .copied()
                                .filter(|made| !before.contains(made)),
                        );
                    }
                }
                // Freed with the next revision, as a replaced memo is: a reference to it may be out.
                let memo = std::mem::ManuallyDrop::new(kept);
                // SAFETY: Owned by the log entry, which is not dropped; pushed once.
                unsafe { self.deleted_entries.push(memo.0) };
                stale.push(id);
            }
        }
        (put_back, stale)
    }

    unsafe fn made_structs(&self, zalsa: &Zalsa, id: Id) -> Vec<(IngredientIndex, Id)> {
        // SAFETY: The caller has exclusive access to the storage.
        unsafe { FunctionIngredient::memo_unchecked(self, zalsa, id) }
            .map(|memo| {
                memo.header()
                    .revisions
                    .tracked_struct_ids()
                    .iter()
                    .map(|&(identity, struct_id)| (identity.ingredient_index(), struct_id))
                    .collect()
            })
            .unwrap_or_default()
    }

    unsafe fn make_memos_out_of_date(&self, zalsa: &Zalsa, ids: &[Id]) {
        for &id in ids {
            // SAFETY: The caller has exclusive access to the storage.
            if let Some(memo) = unsafe { FunctionIngredient::memo_unchecked(self, zalsa, id) } {
                memo.header().verified_at.store(Revision::start());
                memo.header()
                    .revisions
                    .set_out_of_date(true, std::sync::atomic::Ordering::Release);
            }
        }
    }

    fn take_created_memo_keys(&self) -> Vec<Id> {
        let mut ids = std::mem::take(
            &mut *self
                .recorded_created
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        ids.sort_unstable();
        ids.dedup();
        ids
    }

    fn memo_slot_index(&self, zalsa: &Zalsa, input: Id) -> MemoIngredientIndex {
        self.memo_ingredient_index(zalsa, input)
    }

    unsafe fn swap_in_memos(
        &self,
        zalsa: &Zalsa,
        entries: Vec<(Id, Box<dyn std::any::Any + Send>)>,
    ) -> Vec<(Id, Option<Box<dyn std::any::Any + Send>>)> {
        let mut displaced = Vec::new();
        for (id, entry) in entries {
            let Ok(boxed) = entry.downcast::<memo::Memo<C>>() else {
                continue;
            };
            let memo_ingredient_index = self.memo_ingredient_index(zalsa, id);
            let incoming = NonNull::from(Box::leak(boxed));
            // SAFETY: Exclusive access: nothing borrows the memo that was in the slot, and it is owned here from now on.
            let old = unsafe {
                self.insert_memo_with_exclusive_access(zalsa, id, incoming, memo_ingredient_index)
            }
            .map(|old| unsafe { Box::from_raw(old.as_ptr()) } as Box<dyn std::any::Any + Send>);
            displaced.push((id, old));
        }
        displaced
    }

    unsafe fn certify_view<'db>(
        &'db self,
        zalsa: &'db Zalsa,
        input: Id,
    ) -> Option<CertifyView<'db>> {
        // SAFETY: The caller has exclusive access to the storage.
        let memo = unsafe { FunctionIngredient::memo_unchecked(self, zalsa, input) }?;
        let header = memo.header();
        // A memo that is provisional, or was part of a cycle, is not shown unchanged by what it read.
        let settled = !header.may_be_provisional() && header.revisions.cycle_heads().is_empty();
        let out_of_date = header.revisions.out_of_date(Ordering::Acquire);
        let (edges, unshown) = match header.origin() {
            _ if out_of_date => (None, Some(crate::certify::Unshown::OutOfDate)),
            crate::zalsa_local::QueryOriginRef::Derived(edges) if settled => (Some(edges), None),
            _ if !settled => (None, Some(crate::certify::Unshown::Provisional)),
            crate::zalsa_local::QueryOriginRef::Assigned(_) => {
                (None, Some(crate::certify::Unshown::Specified))
            }
            _ => (None, Some(crate::certify::Unshown::Untracked)),
        };
        let verified_at = header.verified_at.load();
        Some(CertifyView {
            verified_at,
            changed_at: header.revisions.changed_at,
            edges,
            unshown,
            valid_by_durability: settled
                && !out_of_date
                && zalsa.last_changed_revision(header.revisions.durability) <= verified_at,
            memo,
        })
    }

    fn certify_keys(&self, zalsa: &Zalsa) -> Vec<Id> {
        <C::SalsaStruct<'_> as SalsaStructInDb>::entries(zalsa)
            .map(|entry| entry.key_index())
            .collect()
    }

    /// Returns `final` if the memo has the `verified_final` flag set.
    ///
    /// Otherwise, the value is still provisional or the provisional memo has been poisoned. It
    /// also returns the iteration in which this memo was created (always 0 except for cycle
    /// heads).
    fn provisional_status<'db>(
        &'db self,
        zalsa: &'db Zalsa,
        input: Id,
    ) -> Option<ProvisionalStatus<'db>> {
        let memo =
            self.get_memo_from_table_for(zalsa, input, self.memo_ingredient_index(zalsa, input))?;

        if !memo.holds_value() && memo.header.may_be_provisional() {
            return Some(ProvisionalStatus::Poisoned {
                iteration: memo.header.revisions.iteration(),
                verified_at: memo.header.verified_at.load(),
            });
        }

        Some(memo.header.provisional_status())
    }
}

impl<C> Ingredient for IngredientImpl<C>
where
    C: Configuration,
{
    #[cfg(feature = "persistence")]
    fn fingerprint(&self, zalsa: &Zalsa, db: RawDatabase<'_>, input: Id) -> Option<u64> {
        if !C::PERSIST {
            return None;
        }
        // Shared dependency sets are unordered: a query can be compared before
        // the interned argument edge that originally validated its memo slot.
        // Validate here so both capture and later variant matching are safe.
        if !zalsa
            .lookup_ingredient(zalsa.ingredient_index(input))
            .key_is_there(zalsa, db, input)
        {
            return None;
        }
        // What is compared with may never have been asked for in this process, which is what sets a query up: set up here, if its view is registered, and told nothing of
        // if not.
        Ingredient::init_view_caster(self, zalsa);
        // SAFETY: `db` is the database of this ingredient.
        let view = unsafe { self.view_caster.get()?.downcast_unchecked(db) };
        // An empty slot (a flip's result that the swap took out) is filled from what was kept for it, if that matches: what a result read is the same whether or not
        // something else has asked for it first.
        self.give_back_into_empty_slot(view, zalsa, input);
        // Up to date first: verified, or run. Not fetched as a reader would fetch it: the one comparing holds its claim, and a fetch that runs a query which reads it
        // back is a cycle. A slot that is still empty has nothing to run from and is taken as changed.
        self.maybe_changed_after(view, input, zalsa.current_revision());
        let memo =
            self.get_memo_from_table_for(zalsa, input, self.memo_ingredient_index(zalsa, input))?;
        // What could not be brought up to date (a capture runs nothing) holds no value to tell of.
        if !memo.header.is_verified_at(zalsa.current_revision()) {
            return None;
        }
        // A value that is still the bytes it was restored as is told by them: a restored memo nothing has read is not decoded to be compared.
        if let Some(bytes) = memo.encoded() {
            return Some(crate::variants::of_bytes(&bytes));
        }
        let value = memo.value()?;
        crate::variants::of_serialized(|serializer| C::serialize(value, serializer))
    }

    fn take_pending_variants(&self) -> Vec<(Id, crate::variants::Read)> {
        std::mem::take(
            &mut *self
                .pending_variants
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
        .into_iter()
        .collect()
    }

    fn keep_taken(&self, id: Id, read: crate::variants::Read, memo: Box<dyn std::any::Any + Send>) {
        if let Ok(memo) = memo.downcast::<memo::Memo<C>>() {
            self.keep_variant(id, read, delete::SharedBox(NonNull::from(Box::leak(memo))));
        }
    }

    fn unsaved_reads(
        &self,
        zalsa: &Zalsa,
        input: Id,
    ) -> Option<Vec<crate::zalsa_local::QueryEdge>> {
        if C::PERSIST {
            return None;
        }
        let memo =
            self.get_memo_from_table_for(zalsa, input, self.memo_ingredient_index(zalsa, input))?;
        match memo.header.origin() {
            crate::zalsa_local::QueryOriginRef::Derived(edges) => Some(edges.iter().collect()),
            _ => None,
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
    fn keep_variants(&self, zalsa: &Zalsa, db: RawDatabase<'_>) -> (u64, u64) {
        if !self.recording.load(std::sync::atomic::Ordering::Acquire) {
            return (0, 0);
        }
        if !C::PERSIST {
            #[cfg(feature = "accumulator")]
            if !zalsa.has_accumulators() {
                return (0, 0);
            }
            #[cfg(not(feature = "accumulator"))]
            return (0, 0);
        }
        let (mut kept, mut not) = (0_u64, 0_u64);
        let mut keys: Vec<Id> = self
            .recorded
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .flatten()
            .map(|(id, _)| *id)
            .collect();
        keys.extend(
            self.recorded_created
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .iter()
                .copied(),
        );
        keys.extend(
            self.recorded_stale
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .iter()
                .map(|(id, _)| *id),
        );
        keys.sort_unstable();
        keys.dedup();
        // A query nothing has asked for yet has no view to be asked through, and no key.
        if keys.is_empty() {
            return (0, 0);
        }
        // SAFETY: `db` is the database of this ingredient.
        let view = unsafe { self.view_caster().downcast_unchecked(db) };
        for id in keys {
            // The key first: one that is an interned value an earlier flip of this layer asked for, and nothing has since, is validated for this revision before
            // anything reads it, and one whose slot another value has is no key of anything.
            let key_ingredient = zalsa.lookup_ingredient(zalsa.ingredient_index(id));
            if !key_ingredient.key_is_there(zalsa, db, id) {
                continue;
            }
            // Verified, running nothing: a memo is kept as the answer to the values in force, and one computed before they were written, and not asked for since,
            // is the answer to the values before them.
            self.maybe_changed_after(view, id, zalsa.current_revision());
            // A metadata-only native memo can be current while a scalar
            // reader still needs to reconstruct its value. Hold the creator's
            // claim while capturing fields, rather than assuming verification
            // alone prevents a concurrent reconstruction from writing them.
            let ClaimResult::Claimed(capture_claim) = self.sync_table.try_claim(
                zalsa,
                crate::zalsa::ZalsaDatabase::zalsa_local(view),
                id,
                Reentrancy::Deny,
            ) else {
                continue;
            };
            let Some(memo) =
                self.get_memo_from_table_for(zalsa, id, self.memo_ingredient_index(zalsa, id))
            else {
                continue;
            };
            if !memo.header.is_verified_at(zalsa.current_revision()) {
                continue;
            }
            // A live contribution header owns its payloads and argument
            // identity already. Disk codec eligibility must not prevent it
            // from participating in a process-local variant.
            #[cfg(feature = "accumulator")]
            if !C::PERSIST
                && (memo.header.was_cycle_participant()
                    || memo
                        .header
                        .revisions
                        .out_of_date(std::sync::atomic::Ordering::Acquire)
                    || (memo.header.revisions.accumulated().is_none()
                        && zalsa.cutoff_of(self.index).is_none()
                        && memo.header.tracked_output_ids().next().is_none()))
            {
                continue;
            }
            let replay = memo.accumulator_replay_reason(zalsa);
            #[cfg(feature = "accumulator")]
            let (replay, contributors) = {
                let contributors = (!C::PERSIST
                    || replay.is_some()
                    || (zalsa.has_accumulators()
                        && memo.header.tracked_output_ids().next().is_some()))
                .then(|| {
                    accumulator_graph::AccumulatorGraph::capture_current(zalsa, db, &memo.header)
                })
                .flatten();
                let contributors = contributors.map(|mut capture| {
                    if !C::PERSIST
                        && !accumulator_graph::AccumulatorGraph::can_save_producer(
                            zalsa,
                            DatabaseKeyIndex::new(self.index, id),
                            &memo.header,
                        )
                    {
                        capture.links = accumulator_graph::ContributorLinks::Native(
                            std::sync::Arc::from(capture.links.edges()),
                        );
                    }
                    capture
                });
                (
                    if contributors.is_some() { None } else { replay },
                    contributors,
                )
            };
            if let Some(reason) = replay {
                not += 1;
                ::tracing::debug!(target: "salsa::variants", query = C::DEBUG_NAME, reason = reason.reason(), "a result requires native accumulator replay and is not kept");
                continue;
            }
            #[cfg(feature = "accumulator")]
            let can_keep_outputs = contributors.is_some();
            #[cfg(not(feature = "accumulator"))]
            let can_keep_outputs = false;
            // A creator needs an exact graph and a live output guard; its memo
            // alone cannot restore the fields of the structs it made.
            if (C::PERSIST && memo.value().is_none() && memo.encoded().is_none())
                || (memo.header.tracked_output_ids().next().is_some() && !can_keep_outputs)
            {
                continue;
            }
            let crate::zalsa_local::QueryOriginRef::Derived(edges) = memo.header.origin() else {
                continue;
            };
            let outputs = if memo.header.tracked_output_ids().next().is_some() {
                let Some(outputs) = crate::variants::TrackedOutputs::capture(
                    &capture_claim,
                    memo.header.revisions.tracked_struct_ids(),
                ) else {
                    continue;
                };
                Some(outputs)
            } else {
                None
            };
            // What it read of queries that are not saved is what those read, and so on down to what is.
            // In the order they were read: an interned slot is validated, as verification validates it, before what is keyed by it is asked.
            let mut pending: Vec<crate::zalsa_local::QueryEdge> = edges.iter().collect();
            pending.reverse();
            #[cfg(feature = "accumulator")]
            if let Some(capture) = &contributors {
                // Verify queries in the retained execution order before any
                // fields from an unordered set that their producers may update.
                pending.extend(capture.links.edges().iter().rev().copied());
            }
            let mut seen_sets = rustc_hash::FxHashSet::default();
            let mut seen = rustc_hash::FxHashSet::default();
            let mut values = crate::variants::Read::new();
            values.outputs = outputs;
            if key_ingredient.answers_without_a_revision() && !key_ingredient.is_persistable() {
                // Even a query that never reads its argument must not save a
                // variant keyed by an identity that will not survive restart.
                values
                    .native_keys
                    .push(DatabaseKeyIndex::new(key_ingredient.ingredient_index(), id));
            }
            #[cfg(feature = "accumulator")]
            let values = {
                let mut values = values;
                values.contributors = contributors.as_ref().map(|capture| capture.links.clone());
                values
            };
            let mut read = Some(values);
            #[cfg(feature = "accumulator")]
            let snapshot = (zalsa.has_accumulators()
                && (!C::PERSIST || {
                    // A scalar result carrying tracked handles still requires the
                    // native creators to establish live fields before publication.
                    let written = match memo.value() {
                        Some(value) => crate::variants::ids_written(|serializer| {
                            C::serialize(value, serializer)
                        }),
                        None => memo
                            .encoded()
                            .and_then(|bytes| {
                                C::deserialize(&mut rmp_serde::Deserializer::new(bytes.as_ref()))
                                    .ok()
                            })
                            .and_then(|value| {
                                crate::variants::ids_written(|serializer| {
                                    C::serialize(&value, serializer)
                                })
                            }),
                    };
                    written.is_some_and(|ids| {
                        ids.into_iter().all(|id| {
                            !zalsa
                                .lookup_ingredient(zalsa.ingredient_index(id))
                                .is_tracked_struct()
                        })
                    })
                }))
            .then(|| {
                contribution_snapshot::ContributionSnapshot::capture(
                    zalsa,
                    db,
                    self.database_key_index(id),
                    &memo.header,
                )
            })
            .flatten();
            #[cfg(feature = "accumulator")]
            if let Some(snapshot) = &snapshot {
                // The snapshot validates historical contributions independently
                // of the scalar dependencies captured below. A child may return
                // the same value while emitting different diagnostics.
                if let Some(values) = &mut read {
                    values.contribution_snapshot = Some(snapshot.clone());
                }
            }
            while let Some(edge) = pending.pop() {
                if edge.is_watermark() {
                    read = None;
                    break;
                }
                if let Some(set) = edge.restored_set() {
                    if seen_sets.insert(set.number()) {
                        let set = crate::flatten::shared_set(set);
                        // Without a contributor graph, visit queries before
                        // fields as native restored-set verification does.
                        let is_query = |edge: &crate::zalsa_local::QueryEdge| {
                            !edge.is_summary()
                                && zalsa
                                    .lookup_ingredient(edge.key().ingredient_index())
                                    .as_function()
                                    .is_some()
                        };
                        pending.extend(set.edges().rev().filter(|edge| !is_query(edge)));
                        pending.extend(set.edges().rev().filter(is_query));
                    }
                    continue;
                }
                let key = edge.key();
                #[cfg(feature = "accumulator")]
                if contributors
                    .as_ref()
                    .is_some_and(|capture| capture.bypassed_keys.contains(&key))
                {
                    continue;
                }
                if !seen.insert(key) {
                    continue;
                }
                let ingredient = zalsa.lookup_ingredient(key.ingredient_index());
                if edge.kind() == crate::zalsa_local::QueryEdgeKind::Input
                    && ingredient.answers_without_a_revision()
                    && !ingredient.is_persistable()
                {
                    // Interned fields cannot change without a new generation.
                    // Keep the native identity guard instead of requiring a
                    // codec for an immutable argument's value.
                    if !ingredient.key_is_there(zalsa, db, key.key_index()) {
                        read = None;
                        break;
                    }
                    if let Some(read) = &mut read {
                        read.native_keys.push(key);
                    }
                } else if let Some(below) = ingredient.unsaved_reads(zalsa, key.key_index()) {
                    let below = below.into_iter().rev();
                    #[cfg(feature = "accumulator")]
                    let below = below.filter(|edge| {
                        // Captured graphs retain native output owners. Their
                        // outputs are refreshed through that producer, rather
                        // than compared or republished as the caller's reads.
                        contributors.is_none()
                            || edge.is_summary()
                            || edge.kind() == crate::zalsa_local::QueryEdgeKind::Input
                    });
                    pending.extend(below);
                } else if let (Some(read), Some(held)) = (
                    read.as_mut(),
                    ingredient.fingerprint(zalsa, db, key.key_index()),
                ) {
                    read.push((key, held));
                } else {
                    ::tracing::debug!(target: "salsa::variants", query = C::DEBUG_NAME, read = ingredient.debug_name(), "a result is not kept: it read what has no number for its value");
                    read = None;
                    break;
                }
            }
            // And every struct the value holds a handle to, however deep: the result is only that while each is the struct it was.
            let read = read.and_then(|mut read| {
                // A native variant is only a contribution header. Its return
                // value has no codec and will not be published during reuse.
                if !C::PERSIST {
                    return Some(read);
                }
                let written = match memo.value() {
                    Some(value) => {
                        crate::variants::ids_written(|serializer| C::serialize(value, serializer))
                    }
                    None => {
                        let decoded = C::deserialize(&mut rmp_serde::Deserializer::new(
                            memo.encoded()?.as_ref(),
                        ))
                        .ok()?;
                        crate::variants::ids_written(|serializer| {
                            C::serialize(&decoded, serializer)
                        })
                    }
                };
                for held in written? {
                    let index = zalsa.ingredient_index(held);
                    let ingredient = zalsa.lookup_ingredient(index);
                    if ingredient.is_tracked_struct() {
                        read.push((
                            crate::key::DatabaseKeyIndex::new(index, held),
                            ingredient.fingerprint(zalsa, db, held)?,
                        ));
                    }
                }
                Some(read)
            });
            if let Some(read) = read {
                self.pending_variants
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .insert(id, read);
                kept += 1;
            } else {
                not += 1;
            }
        }
        if kept + not > 0 {
            ::tracing::debug!(target: "salsa::variants", query = C::DEBUG_NAME, variants_kept = kept, variants_not_kept = not, "the results of a flip of one query that said what they read");
        }
        (kept, not)
    }

    fn location(&self) -> &'static crate::ingredient::Location {
        &C::LOCATION
    }

    fn ingredient_index(&self) -> IngredientIndex {
        self.index
    }

    unsafe fn maybe_changed_after(
        &self,
        _zalsa: &Zalsa,
        db: RawDatabase<'_>,
        input: Id,
        revision: Revision,
    ) -> VerifyResult {
        // SAFETY: The `db` belongs to the ingredient as per caller invariant
        let db = unsafe { self.view_caster().downcast_unchecked(db) };
        self.maybe_changed_after(db, input, revision)
    }

    unsafe fn collect_minimum_serialized_edges(
        &self,
        zalsa: &Zalsa,
        edge: QueryEdge,
        serialized_edges: &mut FxIndexSet<QueryEdge>,
        flattener: &mut EdgeFlattener,
    ) {
        // SAFETY: The caller prevents database writes throughout the traversal.
        if let Some((set, closure)) = unsafe { crate::flatten::leaves_of(zalsa, edge, flattener) } {
            serialized_edges.extend(flattener.edges_of(&set));
            flattener.carried.merge(closure);
        }
    }

    fn as_function(&self) -> Option<FunctionIngredientRef<'_>> {
        Some(FunctionIngredientRef::new(self))
    }

    fn flatten_cycle_head_dependencies(
        &self,
        zalsa: &Zalsa,
        id: Id,
        flattened_input_outputs: &mut FxIndexSet<QueryEdge>,
        seen: &mut FxHashSet<DatabaseKeyIndex>,
    ) {
        flatten_cycle_head_dependencies(
            self,
            zalsa,
            self.database_key_index(id),
            C::CYCLE_STRATEGY,
            flattened_input_outputs,
            seen,
        );
    }

    fn mark_validated_output(
        &self,
        zalsa: &Zalsa,
        executor: DatabaseKeyIndex,
        output_key: crate::Id,
    ) {
        let memo_ingredient_index = self.memo_ingredient_index(zalsa, output_key);
        let database_key_index = self.database_key_index(output_key);
        let memo_slot = self.memo_slot(zalsa, output_key, memo_ingredient_index);
        specify::validate_specified_value(zalsa, executor, database_key_index, memo_slot);
    }

    fn remove_stale_output(
        &self,
        _zalsa: &Zalsa,
        _executor: DatabaseKeyIndex,
        _stale_output_key: crate::Id,
    ) {
        // This function is invoked when a query Q specifies the value for `stale_output_key` in rev 1,
        // but not in rev 2. We don't do anything in this case, we just leave the (now stale) memo.
        // Since its `verified_at` field has not changed, it will be considered dirty if it is invoked.
    }

    fn requires_reset_for_new_revision(&self) -> bool {
        true
    }

    fn unchanged_since_restore(&self) -> bool {
        !self.touched.is_touched()
    }

    fn mark_restored(&self) {
        self.touched.clear();
    }

    #[cfg(all(feature = "persistence", feature = "accumulator"))]
    unsafe fn finish_restoring_accumulators(&self, zalsa: &Zalsa) {
        if !zalsa.has_accumulators() || self.restored_sets.is_none_or(|sets| sets.count() == 0) {
            return;
        }
        let mut replays = 0_u64;
        let mut graph = accumulator_graph::AccumulatorGraph::default();
        for entry in <C::SalsaStruct<'_> as SalsaStructInDb>::entries(zalsa) {
            // SAFETY: Restoration excludes readers and execution; idle keys need
            // not have been validated in this revision to inspect their memos.
            let Some(memo) =
                (unsafe { FunctionIngredient::memo_unchecked(self, zalsa, entry.key_index()) })
            else {
                continue;
            };
            if memo.header().revisions.contributors().is_none()
                && !graph.restored_order_is_complete(zalsa, memo.header().origin())
            {
                memo.header()
                    .revisions
                    .set_out_of_date(true, std::sync::atomic::Ordering::Release);
                replays += 1;
            }
        }
        if replays != 0 {
            self.touched.touch();
            ::tracing::debug!(target: "salsa::persistence", ingredient = C::DEBUG_NAME,
                accumulator_graph_replays = replays,
                "restored memos require replay to recover contributor order");
        }
    }

    fn reset_for_new_revision(&mut self, table: &mut Table) {
        #[cfg(all(feature = "accumulator", feature = "persistence"))]
        self.contribution_reads.clear();
        let (mut nominated, mut dropped, mut no_value, mut refused) = (0_u64, 0_u64, 0_u64, 0_u64);
        self.eviction.for_each_evicted(|evict| {
            let (ingredient_index, memos) = table.ingredient_and_memos_mut(evict);
            nominated += 1;
            match Self::evict_value_from_memo_for(
                memos,
                self.memo_ingredient_indices.get(ingredient_index),
            ) {
                memo::Eviction::Dropped => dropped += 1,
                memo::Eviction::NoValue => no_value += 1,
                memo::Eviction::Refused => refused += 1,
            }
        });
        if dropped > 0 {
            self.touched.touch();
        }
        if nominated > 0 {
            ::tracing::debug!(
                target: "salsa::eviction",
                ingredient = crate::eviction_label(C::DEBUG_NAME),
                nominated,
                dropped,
                no_value,
                refused,
                "values evicted"
            );
        }

        self.deleted_entries.clear();
    }

    fn debug_name(&self) -> &'static str {
        C::DEBUG_NAME
    }

    fn jar_kind(&self) -> JarKind {
        JarKind::TrackedFn
    }

    fn memo_table_types(&self) -> &Arc<MemoTableTypes> {
        unreachable!("function does not allocate pages")
    }

    fn memo_table_types_mut(&mut self) -> &mut Arc<MemoTableTypes> {
        unreachable!("function does not allocate pages")
    }

    #[cfg(feature = "accumulator")]
    unsafe fn accumulated<'db>(
        &'db self,
        db: RawDatabase<'db>,
        key_index: Id,
    ) -> (
        Option<&'db crate::accumulator::accumulated_map::AccumulatedMap>,
        crate::accumulator::accumulated_map::InputAccumulatedValues,
    ) {
        // SAFETY: The `db` belongs to the ingredient as per caller invariant
        let db = unsafe { self.view_caster().downcast_unchecked(db) };
        self.accumulated_map(db, key_index)
    }

    fn is_persistable(&self) -> bool {
        C::PERSIST
    }

    #[cfg(feature = "persistence")]
    fn init_view_caster(&self, zalsa: &Zalsa) {
        if let Some(caster) = zalsa.views().try_downcaster_for::<C::DbView>() {
            self.view_caster.get_or_init(|| *caster);
        }
    }

    unsafe fn values_in_memory(
        &self,
        zalsa: &Zalsa,
        drop: bool,
        include_persisted: bool,
        inputs: Option<&FxHashSet<Id>>,
    ) -> u64 {
        if drop && C::PERSIST && !include_persisted {
            // Not dropped, and not reported as if it were.
            return 0;
        }
        let mut held = 0;
        for entry in Self::selected_entries(zalsa, inputs) {
            let memo_ingredient_index = self.memo_ingredient_indices.get(entry.ingredient_index());
            let Some(mut memo) = zalsa
                .memo_table_for::<C::SalsaStruct<'_>>(entry.key_index())
                .get::<Memo<C>>(memo_ingredient_index)
            else {
                continue;
            };
            // SAFETY: The caller has exclusive access to the storage, so nothing else reaches this
            // memo.
            let memo = unsafe { memo.as_mut() };
            if memo.in_memory() {
                held += 1;
                if drop {
                    memo.drop_in_memory_value();
                }
            }
        }
        held
    }

    fn drain_deferred_memos(&mut self) -> usize {
        self.deleted_entries.clear()
    }

    unsafe fn retire_owned_value(
        &self,
        zalsa: &Zalsa,
        id: Id,
        batch: Option<&mut crate::spill::SpillBatch<'_>>,
        report: &mut crate::OwnerRetirementReport,
    ) -> Result<(), crate::SpillWriteError> {
        self.touched.touch();
        // SAFETY: The caller grants exclusive storage access. Unlike public interner
        // iteration, this exact memo-table access cannot refresh a retired key.
        let table = unsafe { zalsa.table().dyn_memos_unchecked(id) };
        let memo_index = self.memo_ingredient_index(zalsa, id);
        let Some(mut memo) = table.get::<Memo<C>>(memo_index) else {
            return Ok(());
        };
        // SAFETY: The exclusive boundary prevents any outstanding memo references.
        let memo = unsafe { memo.as_mut() };
        let Some(ownership) = memo.header.revisions.ownership() else {
            return Ok(());
        };
        if !ownership.eligible(&zalsa.owner_index, report) {
            report.protected += 1;
            return Ok(());
        }
        if !memo.has_ram_payload() {
            ownership.detach();
            return Ok(());
        }
        if !memo.header.can_evict_value() || memo.header.may_be_provisional() {
            report.retained += 1;
            report.refused += 1;
            return Ok(());
        }
        if C::PERSIST {
            // All persisted payloads remain resident during preparation. Successful
            // commit moves these counts from retained to released.
            report.retained += 1;
            let Some(batch) = batch else {
                report.spill_unavailable += 1;
                return Ok(());
            };
            #[cfg(feature = "persistence")]
            match memo.prepare_spill(self.database_key_index(id), zalsa.spill_storage(), batch) {
                Ok(true) => {}
                Ok(false) => report.spill_failed += 1,
                Err(error) => {
                    report.spill_failed += 1;
                    return Err(error);
                }
            }
            #[cfg(not(feature = "persistence"))]
            {
                let _ = batch;
                report.spill_failed += 1;
            }
        } else {
            memo.drop_in_memory_value();
            report.released += 1;
        }
        Ok(())
    }

    unsafe fn spill_persisted(
        &self,
        zalsa: &Zalsa,
        batch: &mut crate::spill::SpillBatch<'_>,
        inputs: Option<&FxHashSet<Id>>,
    ) -> Result<(), crate::SpillWriteError> {
        self.touched.touch();
        #[cfg(feature = "persistence")]
        {
            if !C::PERSIST {
                return Ok(());
            }
            let storage = zalsa.spill_storage();
            for entry in Self::selected_entries(zalsa, inputs) {
                let memo_ingredient_index =
                    self.memo_ingredient_indices.get(entry.ingredient_index());
                let Some(memo) = zalsa
                    .memo_table_for::<C::SalsaStruct<'_>>(entry.key_index())
                    .get::<Memo<C>>(memo_ingredient_index)
                else {
                    continue;
                };
                // SAFETY: The caller holds exclusive access to this storage.
                unsafe { memo.as_ref() }.prepare_spill(
                    self.database_key_index(entry.key_index()),
                    storage,
                    batch,
                )?;
            }
        }
        #[cfg(not(feature = "persistence"))]
        let _ = (zalsa, batch, inputs);
        Ok(())
    }

    unsafe fn commit_spill(
        &self,
        zalsa: &Zalsa,
        id: Id,
        flushed: &mut crate::spill::FlushedSpills,
        counters: &crate::spill::SpillCounters,
    ) -> bool {
        #[cfg(feature = "persistence")]
        {
            // SAFETY: Exclusive access was retained since preparation, so this exact
            // memo is unchanged and the slot cannot have been reused.
            let table = unsafe { zalsa.table().dyn_memos_unchecked(id) };
            let Some(mut memo) = table.get::<Memo<C>>(self.memo_ingredient_index(zalsa, id)) else {
                return false;
            };
            // SAFETY: The caller excludes readers throughout the spill boundary.
            let memo = unsafe { memo.as_mut() };
            memo.commit_spill(
                self.database_key_index(id),
                zalsa.spill_storage(),
                flushed,
                counters,
            );
            !memo.has_ram_payload()
        }
        #[cfg(not(feature = "persistence"))]
        {
            let _ = (zalsa, id, flushed, counters);
            false
        }
    }

    #[cfg(feature = "persistence")]
    unsafe fn verify_persisted_by_closure(&self, zalsa: &Zalsa, db: RawDatabase<'_>) {
        // Flattened value dependencies cannot update accumulator summaries. Use
        // native verification without running queries when accumulators are enabled.
        #[cfg(feature = "accumulator")]
        if zalsa.has_accumulators() {
            ::tracing::debug!(target: "salsa::persistence", ingredient = C::DEBUG_NAME, strategy = "native_accumulators", "verification preserves the accumulator contributor graph");
            crate::function::maybe_changed_after::running_nothing(|| {
                // SAFETY: The caller supplies this ingredient's database.
                unsafe { Ingredient::verify_persisted(self, zalsa, db, 0, 1) };
            });
            return;
        }
        // SAFETY: The caller keeps queries from running, and `db` is this ingredient's database.
        unsafe { persistence::verify_by_closure(self, zalsa, db) };
    }

    #[cfg(feature = "persistence")]
    unsafe fn verify_persisted(
        &self,
        zalsa: &Zalsa,
        db: RawDatabase<'_>,
        part: usize,
        parts: usize,
    ) {
        if !C::PERSIST {
            return;
        }
        let started = std::time::Instant::now();
        let (mut memos, mut current, mut unchanged, mut changed) = (0u64, 0u64, 0u64, 0u64);
        for entry in <C::SalsaStruct<'_> as SalsaStructInDb>::entries(zalsa) {
            let memo_ingredient_index = self.memo_ingredient_indices.get(entry.ingredient_index());
            let Some(memo) =
                self.get_memo_from_table_for(zalsa, entry.key_index(), memo_ingredient_index)
            else {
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
            // SAFETY: The caller guarantees `db` is this ingredient's database.
            let db = unsafe { self.view_caster().downcast_unchecked(db) };
            // Verifying marks the memo verified now if nothing it depends on changed; if
            // something did, the query runs again and its memo is replaced.
            match self.maybe_changed_after(db, entry.key_index(), verified_at) {
                VerifyResult::Changed => changed += 1,
                VerifyResult::Unchanged { .. } => unchanged += 1,
            }
        }
        if memos > 0 {
            ::tracing::debug!(
                target: "salsa::persistence",
                ingredient = C::DEBUG_NAME,
                part,
                parts,
                memos,
                already_current = current,
                unchanged_after_walking = unchanged,
                changed_and_run_again = if maybe_changed_after::runs_nothing() { 0 } else { changed },
                changed_and_left = if maybe_changed_after::runs_nothing() { changed } else { 0 },
                micros = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX),
                "verified the persisted memos before they are saved"
            );
        }
    }

    fn unverified_persisted(&self, zalsa: &Zalsa, into: &mut Vec<crate::DatabaseKeyIndex>) {
        if !C::PERSIST {
            return;
        }
        let current = zalsa.current_revision();
        for entry in <C::SalsaStruct<'_> as SalsaStructInDb>::entries(zalsa) {
            let memo_ingredient_index = self.memo_ingredient_indices.get(entry.ingredient_index());
            if self
                .get_memo_from_table_for(zalsa, entry.key_index(), memo_ingredient_index)
                .is_some_and(|memo| memo.should_serialize() && !memo.header.is_verified_at(current))
            {
                into.push(self.database_key_index(entry.key_index()));
            }
        }
    }

    unsafe fn verify_persisted_key(&self, zalsa: &Zalsa, db: RawDatabase<'_>, input: Id) {
        let memo_ingredient_index = self.memo_ingredient_index(zalsa, input);
        let Some(memo) = self.get_memo_from_table_for(zalsa, input, memo_ingredient_index) else {
            return;
        };
        let verified_at = memo.header.verified_at.load();
        // What another's walk went through is current by now.
        if !memo.should_serialize() || memo.header.is_verified_at(zalsa.current_revision()) {
            return;
        }
        // SAFETY: The caller guarantees `db` is this ingredient's database.
        let db = unsafe { self.view_caster().downcast_unchecked(db) };
        self.maybe_changed_after(db, input, verified_at);
    }

    fn all_verified_now(&self, zalsa: &Zalsa) -> bool {
        if !C::PERSIST {
            return true;
        }
        let current = zalsa.current_revision();
        for entry in <C::SalsaStruct<'_> as SalsaStructInDb>::entries(zalsa) {
            let memo_ingredient_index = self.memo_ingredient_indices.get(entry.ingredient_index());
            let memo =
                self.get_memo_from_table_for(zalsa, entry.key_index(), memo_ingredient_index);
            if let Some(memo) = memo
                && memo.should_serialize()
                && !memo.header.is_verified_at(current)
            {
                // Said for the first, so that a save that is not canonical says which memo kept it from being, and how it stands.
                ::tracing::debug!(
                    target: "salsa::persistence",
                    ingredient = C::DEBUG_NAME,
                    key = entry.key_index().as_bits(),
                    verified_at = ?memo.header.verified_at.load(),
                    current = ?current,
                    requires_reexecution = memo.header.revisions.out_of_date(std::sync::atomic::Ordering::Acquire),
                    from_state = memo.is_from_state(),
                    "a persisted memo is not verified as of this revision, so the save is not canonical"
                );
                return false;
            }
        }
        true
    }

    fn should_serialize(&self, zalsa: &Zalsa) -> bool {
        if !C::PERSIST {
            #[cfg(all(feature = "persistence", feature = "accumulator"))]
            if zalsa.has_accumulators() {
                if self.has_variants.load(std::sync::atomic::Ordering::Acquire) {
                    return true;
                }
                return <C::SalsaStruct<'_> as SalsaStructInDb>::entries(zalsa).any(|entry| {
                    let memo_index = self.memo_ingredient_indices.get(entry.ingredient_index());
                    self.get_memo_from_table_for(zalsa, entry.key_index(), memo_index)
                        .is_some_and(|memo| {
                            self.should_serialize_contributions(zalsa, entry.key_index(), memo)
                        })
                });
            }
            return false;
        }
        if self.has_variants.load(std::sync::atomic::Ordering::Acquire)
            || self.has_held.load(std::sync::atomic::Ordering::Acquire)
        {
            return true;
        }

        // We only serialize the query if there are any memos associated with it.
        for entry in <C::SalsaStruct<'_> as SalsaStructInDb>::entries(zalsa) {
            let memo_ingredient_index = self.memo_ingredient_indices.get(entry.ingredient_index());

            let memo =
                self.get_memo_from_table_for(zalsa, entry.key_index(), memo_ingredient_index);

            if memo.is_some_and(|memo| memo.should_serialize()) {
                return true;
            }
        }

        false
    }

    #[cfg(feature = "persistence")]
    unsafe fn serialize<'db>(
        &'db self,
        zalsa: &'db Zalsa,
        f: &mut dyn FnMut(&dyn erased_serde::Serialize),
    ) {
        f(&persistence::SerializeIngredient {
            zalsa,
            ingredient: self,
            errors: None,
        })
    }

    #[cfg(feature = "persistence")]
    unsafe fn serialize_with_errors<'db>(
        &'db self,
        zalsa: &'db Zalsa,
        errors: &'db crate::save::SaveContext,
        f: &mut dyn FnMut(&dyn erased_serde::Serialize),
    ) {
        f(&persistence::SerializeIngredient {
            zalsa,
            ingredient: self,
            errors: Some(errors),
        })
    }

    #[cfg(feature = "persistence")]
    fn deserialize(
        &mut self,
        zalsa: &mut Zalsa,
        deserializer: &mut dyn erased_serde::Deserializer,
    ) -> Result<(), erased_serde::Error> {
        let deserialize = persistence::DeserializeIngredient {
            zalsa,
            ingredient: self,
        };

        serde::de::DeserializeSeed::deserialize(deserialize, deserializer)
    }

    #[cfg(feature = "persistence")]
    fn copy_restore_configuration(&self, target: &mut dyn Ingredient) {
        let target = target.assert_type_mut::<Self>();
        target.eviction = C::Eviction::new(self.eviction_capacity);
        target.eviction_capacity = self.eviction_capacity;
        target.view_caster = self.view_caster.clone();
    }
}

#[cfg(all(feature = "persistence", feature = "accumulator"))]
impl<C: Configuration> IngredientImpl<C> {
    fn should_serialize_contributions(&self, zalsa: &Zalsa, id: Id, memo: &Memo<C>) -> bool {
        (memo.header.revisions.accumulated().is_some()
            || zalsa.cutoff_of(self.index).is_some()
            || memo.header.tracked_output_ids().next().is_some())
            && accumulator_graph::AccumulatorGraph::can_save_producer(
                zalsa,
                self.database_key_index(id),
                &memo.header,
            )
    }
}

fn flatten_cycle_head_dependencies(
    ingredient: &dyn FunctionIngredient,
    zalsa: &Zalsa,
    database_key_index: DatabaseKeyIndex,
    cycle_recovery_strategy: CycleRecoveryStrategy,
    flattened_input_outputs: &mut FxIndexSet<QueryEdge>,
    seen: &mut FxHashSet<DatabaseKeyIndex>,
) {
    let Some(memo) = ingredient.memo(zalsa, database_key_index.key_index()) else {
        return;
    };

    let memo_header = memo.header();

    // Only flatten dependencies of provisional queries, because only those
    // contain cyclic dependencies.
    if !memo_header.may_be_provisional() {
        flattened_input_outputs.insert(QueryEdge::input(database_key_index));
        return;
    }

    // There's nothing to do if we've visited this query before.
    if !seen.insert(database_key_index) {
        return;
    }

    let inputs = memo_header.origin().inputs();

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
                let ingredient = zalsa.lookup_ingredient(input.ingredient_index());
                ingredient.flatten_cycle_head_dependencies(
                    zalsa,
                    input.key_index(),
                    flattened_input_outputs,
                    seen,
                );
            }
        }
    }
}

impl memo::MemoHeader {
    fn provisional_status(&self) -> ProvisionalStatus<'_> {
        let iteration = self.revisions.iteration();
        let verified_at = self.verified_at.load();

        if self.revisions.verified_final(Ordering::Relaxed) {
            ProvisionalStatus::Final {
                iteration,
                verified_at,
            }
        } else {
            ProvisionalStatus::Provisional {
                iteration,
                verified_at,
                cycle_heads: self.cycle_heads(),
            }
        }
    }

    fn set_cycle_iteration_count(
        &self,
        database_key_index: DatabaseKeyIndex,
        iteration: IterationStamp,
    ) {
        self.revisions
            .set_iteration_count(database_key_index, iteration);
    }

    fn finalize_cycle_head(&self) {
        self.revisions.set_verified_final(true, Ordering::Release);
    }

    fn cycle_converged(&self) -> bool {
        self.revisions.cycle_converged()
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
mod persistence {
    use super::{Configuration, IngredientImpl, Memo};
    use crate::flatten::{EdgeFlattener, LeafSet, Runs};
    use crate::hash::{FxHashMap, FxIndexSet};
    use crate::plumbing::{MemoIngredientMap, SalsaStructInDb};
    use crate::sync::Arc;
    use crate::zalsa::Zalsa;
    use crate::zalsa_local::persistence::PersistentQueryOrigin;
    use crate::zalsa_local::{QueryEdge, QueryOriginRef};
    use crate::{Id, IngredientIndex};

    use serde::de;
    use serde::ser::SerializeMap;

    use std::ptr::NonNull;

    pub struct SerializeIngredient<'db, C>
    where
        C: Configuration,
    {
        pub zalsa: &'db Zalsa,
        pub ingredient: &'db IngredientImpl<C>,
        pub errors: Option<&'db crate::save::SaveContext>,
    }

    /// What a memo's origin is saved as: the sets its non-persisted dependencies reach (each
    /// kept once, whoever refers to it) and the edges of its own.
    enum Flat {
        Assigned(crate::key::DatabaseKeyIndex),
        Derived(Vec<LeafSet>, Box<[QueryEdge]>),
        DerivedUntracked(Vec<LeafSet>, Box<[QueryEdge]>),
    }

    impl<C> serde::Serialize for SerializeIngredient<'_, C>
    where
        C: Configuration,
    {
        fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
        where
            S: serde::Serializer,
        {
            let Self {
                ingredient,
                zalsa,
                errors,
            } = self;

            // What a query reaches does not depend on which ingredient asks, except for a fingerprint,
            // whose walk goes through the query it fingerprints: every other ingredient of the save shares
            // one flattener, and its numbering, and walks each query once.
            let shares = !zalsa.is_fingerprint(ingredient.index);
            let mut flattener = if shares {
                zalsa.take_save_flattener()
            } else {
                EdgeFlattener::default()
            };
            flattener.owner = if shares { None } else { Some(ingredient.index) };
            let started = std::time::Instant::now();
            let before = flattener.stats();

            // The memos that are saved, as the key each is saved under.
            let memo_of = |entry: &crate::key::DatabaseKeyIndex| {
                let memo_ingredient_index = ingredient
                    .memo_ingredient_indices
                    .get(entry.ingredient_index());
                ingredient
                    .get_memo_from_table_for(zalsa, entry.key_index(), memo_ingredient_index)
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
            // Flatten the dependencies of a query down to the base inputs.
            let flat_of = |memo: &Memo<C>, flattener: &mut EdgeFlattener| match memo.header.origin()
            {
                QueryOriginRef::Derived(edges) => {
                    // SAFETY: Serialization's exclusive storage access prevents database writes.
                    let (sets, own, _) = unsafe { flatten_memo(zalsa, edges, flattener, true) };
                    Flat::Derived(sets, own)
                }
                QueryOriginRef::DerivedUntracked(edges) => {
                    // SAFETY: Serialization's exclusive storage access prevents database writes.
                    let (sets, own, _) = unsafe { flatten_memo(zalsa, edges, flattener, true) };
                    Flat::DerivedUntracked(sets, own)
                }
                QueryOriginRef::Assigned(key) => {
                    let dependency = zalsa.lookup_ingredient(key.ingredient_index());
                    assert!(
                        dependency.is_persistable(),
                        "specified query `{}` must be persistable",
                        dependency.debug_name()
                    );
                    Flat::Assigned(key)
                }
            };

            // How the last state cut this ingredient, when it said. The memos it saved are written with set
            // numbers that are positions in its table of sets, so a table that starts with the sets it had,
            // in the order it had them, leaves those memos' bytes as they were.
            let plan = zalsa.chunk_plan_of(ingredient.index);
            let keeping = plan.as_ref().and(ingredient.restored_sets);

            // First pass: which distinct sets the memos refer to, and how many memos there are. The
            // flattened memos are not kept: the second pass flattens each again, which is a lookup of
            // what the shared flattener found.
            let mut numbers: FxHashMap<*const Runs, u32> = FxHashMap::default();
            let mut distinct: Vec<LeafSet> = Vec::new();
            if let Some(sets) = keeping {
                for (index, id) in sets.ids().enumerate() {
                    let index = index as u32;
                    let set = flattener.restored_set(id);
                    numbers.entry(Arc::as_ptr(&set)).or_insert(index);
                    distinct.push(set);
                }
            }
            let after_restored_sets = started.elapsed();
            let mut by_kind: std::collections::BTreeMap<&'static str, u64> = Default::default();
            let mut own_edges: u64 = 0;
            let mut count = 0_usize;
            let mut accumulator_payload_replays = 0u64;
            let mut accumulator_graph_replays = 0u64;
            // With a plan, the memos as they are saved, to find the runs of them that are a chunk of it.
            let mut items: Vec<(String, &Memo<C>, bool)> = Vec::new();
            // Asked for by the `salsa::explain` target: for the first few memos that depend on a
            // crate the tool added, the chain of queries that leads there. The memos of the lowest
            // keys are the ones made first.
            let mut explain =
                ::tracing::enabled!(target: "salsa::explain", ::tracing::Level::DEBUG);
            let mut shown = 0;
            for entry in <C::SalsaStruct<'_> as SalsaStructInDb>::entries(zalsa) {
                let Some(memo) = memo_of(&entry) else {
                    continue;
                };
                count += 1;
                // A memo as the state held it keeps its bytes whatever else changed: not flattened.
                // SAFETY: Serialization has exclusive storage access throughout this save.
                let replay = unsafe { memo.accumulator_replay_for_save(zalsa, &mut flattener) };
                if let Some(reason) = replay {
                    match reason {
                        crate::function::memo::persistence::AccumulatorReplay::Payloads => {
                            accumulator_payload_replays += 1
                        }
                        crate::function::memo::persistence::AccumulatorReplay::ContributorGraph => {
                            accumulator_graph_replays += 1
                        }
                    }
                }
                let clean = keeping.is_some()
                    && replay.is_none()
                    && memo.bytes_hold_at(zalsa.current_revision());
                if keeping.is_some() {
                    items.push((
                        format!(
                            "{}:{}",
                            entry.ingredient_index().as_u32(),
                            entry.key_index().as_bits()
                        ),
                        memo,
                        clean,
                    ));
                }
                if clean {
                    continue;
                }
                let flat = flat_of(memo, &mut flattener);
                let (Flat::Derived(sets, own) | Flat::DerivedUntracked(sets, own)) = &flat else {
                    continue;
                };
                own_edges += own.len() as u64;
                if own.len() > 12
                    && ::tracing::enabled!(target: "salsa::own_edges", ::tracing::Level::DEBUG)
                {
                    let mut by: std::collections::BTreeMap<&'static str, u64> =
                        std::collections::BTreeMap::new();
                    for edge in own.iter() {
                        let name = if edge.is_watermark() {
                            "<watermark>"
                        } else {
                            zalsa
                                .lookup_ingredient(edge.key().ingredient_index())
                                .debug_name()
                        };
                        *by.entry(name).or_default() += 1;
                    }
                    ::tracing::debug!(target: "salsa::own_edges", ingredient = C::DEBUG_NAME, edges = own.len() as u64, by = ?by, "what a saved memo keeps of its own, by ingredient");
                }
                for set in sets {
                    numbers.entry(Arc::as_ptr(set)).or_insert_with(|| {
                        for edge in flattener.edges_of(set) {
                            let name = if edge.is_watermark() {
                                "<watermark>"
                            } else {
                                zalsa
                                    .lookup_ingredient(edge.key().ingredient_index())
                                    .debug_name()
                            };
                            *by_kind.entry(name).or_default() += 1;
                        }
                        distinct.push(Arc::clone(set));
                        u32::try_from(distinct.len() - 1).expect("fewer than 2^32 sets")
                    });
                }
                if explain {
                    let reaches = sets
                        .iter()
                        .flat_map(|set| flattener.edges_of(set))
                        .chain(own.iter().copied())
                        .any(|edge| crate::flatten::is_low_crate_data(zalsa, edge));
                    // SAFETY: Serialization's exclusive storage access prevents database writes.
                    if reaches
                        && let Some(path) = unsafe {
                            crate::flatten::explain_low_crate_data(
                                zalsa,
                                memo.header.origin().edges(),
                            )
                        }
                    {
                        ::tracing::debug!(
                            target: "salsa::explain",
                            ingredient = C::DEBUG_NAME,
                            memo = format!("{}:{}", entry.ingredient_index().as_u32(), entry.key_index().as_bits()).as_str(),
                            path = path.as_str(),
                            "a memo depends on a crate the tool added through"
                        );
                        shown += 1;
                        if shown >= 5 {
                            explain = false;
                        }
                    }
                }
            }
            let after_memos = started.elapsed();
            // The table of sets is the last state's when no set is new: the sets it had, in the order it had them, are what its universe was made from. It is taken
            // with the chunk it is in, and not made and written again, when that chunk is the plan's first and the memos that share it hold.
            let table_taken: Option<(usize, usize)> = plan
                .as_ref()
                .zip(keeping)
                .filter(|(_, restored)| distinct.len() == restored.count() as usize)
                .and_then(|(plan, _)| {
                    let (index, chunk) = plan
                        .iter()
                        .enumerate()
                        .find(|(_, chunk)| chunk.first_key == "universe")?;
                    let memos = usize::try_from(chunk.entries.checked_sub(2)?).ok()?;
                    let sharing = items.get(..memos)?;
                    (sharing.iter().all(|item| item.2)
                        && crate::chunks::key_digest(
                            ["universe", "sets"]
                                .into_iter()
                                .chain(sharing.iter().map(|item| item.0.as_str())),
                        ) == chunk.keys)
                        .then_some((index, memos))
                });
            let table = table_taken.is_none().then(|| flattener.localize(&distinct));
            let after_localize = started.elapsed();
            let set_edges: u64 = table
                .iter()
                .flat_map(|(_, table)| table.iter().flatten())
                .map(|(_, length)| u64::from(*length))
                .sum();

            // The memos, and the list of edges and the sets they refer to.
            let mut kept = ingredient
                .variants
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let held = ingredient
                .held
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut map = serializer.serialize_map(Some(count + 2 + kept.len() + held.len()))?;
            // The list of edges the sets are positions in, then the sets.
            match (&table, table_taken) {
                (Some((universe, table)), _) => {
                    map.serialize_entry("universe", universe)?;
                    map.serialize_entry("sets", table)?;
                }
                (None, Some((index, _))) => {
                    map.serialize_entry(&format!("{}{index}", crate::chunks::REUSED_PREFIX), &())?
                }
                (None, None) => {}
            }
            let after_table = started.elapsed();
            // Second pass: each memo, with its origin as the sets are numbered, and for each run of
            // memos that is a chunk of the last state and as it was, the chunk and not the memos.
            let mut reused_chunks = u64::from(table_taken.is_some());
            let mut reused_memos = table_taken.map_or(0, |(_, memos)| memos as u64);
            let mut write = |map: &mut S::SerializeMap,
                             key: &str,
                             memo: &Memo<C>|
             -> Result<(), S::Error> {
                let number = |set: &LeafSet| numbers[&Arc::as_ptr(set)];
                let origin = match flat_of(memo, &mut flattener) {
                    Flat::Assigned(key) => PersistentQueryOrigin::assigned(key),
                    Flat::Derived(sets, own) => PersistentQueryOrigin::shared_derived(
                        sets.iter().map(number).collect(),
                        own,
                    ),
                    Flat::DerivedUntracked(sets, own) => {
                        PersistentQueryOrigin::shared_derived_untracked(
                            sets.iter().map(number).collect(),
                            own,
                        )
                    }
                };
                // SAFETY: Serialization has exclusive storage access throughout this save.
                let replay = unsafe { memo.accumulator_replay_for_save(zalsa, &mut flattener) };
                let mapped =
                    memo.with_origin(origin, zalsa.current_revision(), replay.is_some(), *errors);
                #[cfg(feature = "accumulator")]
                let mapped = {
                    // SAFETY: Serialization has exclusive storage access throughout this save.
                    let contributors = unsafe {
                        flattener
                            .accumulator_graph
                            .snapshot_inputs(zalsa, &memo.header)
                    }
                    .filter(|edges| {
                        !C::PERSIST
                            || edges.iter().any(|edge| {
                                !zalsa
                                    .lookup_ingredient(edge.key().ingredient_index())
                                    .is_persistable()
                            })
                    });
                    mapped.with_contributors(contributors)
                };
                map.serialize_entry(key, &mapped)
            };
            if let Some(plan) = plan.as_ref().filter(|_| keeping.is_some()) {
                let first: FxHashMap<&str, (usize, &crate::chunks::PlannedChunk)> = plan
                    .iter()
                    .enumerate()
                    .map(|(index, chunk)| (chunk.first_key.as_str(), (index, chunk)))
                    .collect();
                let mut at = table_taken.map_or(0, |(_, memos)| memos);
                while at < items.len() {
                    let (key, memo, clean) = &items[at];
                    if *clean && let Some((index, chunk)) = first.get(key.as_str()) {
                        let end =
                            at.saturating_add(usize::try_from(chunk.entries).unwrap_or(usize::MAX));
                        if end <= items.len()
                            && items[at..end].iter().all(|item| item.2)
                            && crate::chunks::key_digest(
                                items[at..end].iter().map(|item| item.0.as_str()),
                            ) == chunk.keys
                        {
                            map.serialize_entry(
                                &format!("{}{index}", crate::chunks::REUSED_PREFIX),
                                &(),
                            )?;
                            reused_chunks += 1;
                            reused_memos += chunk.entries;
                            at = end;
                            continue;
                        }
                    }
                    write(&mut map, key, memo)?;
                    at += 1;
                }
            } else {
                for entry in <C::SalsaStruct<'_> as SalsaStructInDb>::entries(zalsa) {
                    let Some(memo) = memo_of(&entry) else {
                        continue;
                    };
                    let key = format!(
                        "{}:{}",
                        entry.ingredient_index().as_u32(),
                        entry.key_index().as_bits()
                    );
                    write(&mut map, &key, memo)?;
                }
            }

            let after_written = started.elapsed();

            // The kept results (see `crate::variants`), an entry for each key and in the order of the keys, so that they are cut and taken from the last state as the
            // memos are. Each result is the bytes it has, and is encoded only when it has none.
            let mut keys: Vec<Id> = kept.keys().copied().collect();
            keys.sort_unstable_by_key(|id| id.as_bits());
            let mut native_only_variants = 0u64;
            for id in keys {
                let Some(of_key) = kept.get_mut(&id) else {
                    continue;
                };
                for result in of_key.iter_mut().filter(|result| result.saved.is_none()) {
                    let Some((read, memo)) = result.held.as_ref() else {
                        continue;
                    };
                    // These variants retain native payloads or unsaved producer identities.
                    // Keep them usable in memory; a restart uses native replay.
                    if !read.is_persistable() {
                        native_only_variants += 1;
                        continue;
                    }
                    let said: Vec<(u32, u64, u64)> = read
                        .iter()
                        .map(|(key, held)| {
                            (
                                key.ingredient_index().as_u32(),
                                key.key_index().as_bits(),
                                *held,
                            )
                        })
                        .collect();
                    // SAFETY: The entry owns the allocation, which is alive while the map is locked.
                    let memo = unsafe { memo.0.as_ref() };
                    // Keep ordered contribution links beside the compared
                    // scalar reads. A native header has no old return value;
                    // putting it in scalar validation would force reexecution.
                    #[cfg(feature = "accumulator")]
                    let contributors = read
                        .contributor_edges(zalsa)
                        .map(std::sync::Arc::from)
                        .or_else(|| {
                            memo.header
                                .revisions
                                .contributors()
                                .map(std::sync::Arc::from)
                        })
                        .or_else(|| {
                            read.contribution_snapshot.as_ref().map(|_| {
                                memo.header
                                    .revisions
                                    .accumulator_origin()
                                    .inputs()
                                    .map(QueryEdge::input)
                                    .collect()
                            })
                        });
                    #[cfg(feature = "accumulator")]
                    let has_contributors = contributors.is_some();
                    #[cfg(not(feature = "accumulator"))]
                    let has_contributors = false;
                    let edges: Box<[QueryEdge]> = if zalsa.has_accumulators() && !has_contributors {
                        memo.header.origin().edges().iter().collect()
                    } else {
                        read.iter()
                            .filter(|(key, _)| {
                                !zalsa
                                    .lookup_ingredient(key.ingredient_index())
                                    .is_tracked_struct()
                            })
                            .map(|&(key, _)| QueryEdge::input(key))
                            .collect()
                    };
                    let memo = memo.with_origin(
                        PersistentQueryOrigin::shared_derived(Vec::new(), edges),
                        zalsa.current_revision(),
                        memo.accumulator_replay_for_variant(zalsa, read).is_some(),
                        *errors,
                    );
                    #[cfg(feature = "accumulator")]
                    let memo = memo.with_contributors(contributors);
                    #[cfg(feature = "accumulator")]
                    let memo = memo.with_contribution_snapshot(read.contribution_snapshot.clone());
                    // Old variants use a two-element tuple. Append value guards
                    // only for creators; revision stamps must not cross a restart.
                    let bytes = match &read.outputs {
                        Some(outputs) => {
                            rmp_serde::to_vec(&(said, memo, outputs.saved_fingerprints()))
                        }
                        None => rmp_serde::to_vec(&(said, memo)),
                    }
                    .map_err(|source| {
                        crate::save::encode_error(
                            *errors,
                            crate::SaveErrorKind::Variant {
                                query: C::DEBUG_NAME,
                            },
                            source,
                        )
                    })?;
                    crate::variants::ENCODED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    result.saved = Some(Arc::from(bytes));
                }
                let mut results: Vec<(Option<u64>, AsBytes<'_>)> = of_key
                    .iter()
                    .filter_map(|result| {
                        result
                            .saved
                            .as_deref()
                            .map(|saved| (result.idle_since, AsBytes(saved)))
                    })
                    .collect();
                results.sort_unstable_by_key(|result| result.1.0);
                map.serialize_entry(&format!("{KEPT}{}", id.as_bits()), &results)?;
            }

            // The held structs (see `held`), an entry for each key in the order of the keys.
            let mut keys: Vec<&Id> = held.keys().collect();
            keys.sort_unstable_by_key(|id| id.as_bits());
            for id in keys {
                let of_key: Vec<(&crate::tracked_struct::Identity, u64)> = held[id]
                    .iter()
                    .map(|(identity, made)| (identity, made.as_bits()))
                    .collect();
                map.serialize_entry(&format!("{HELD}{}", id.as_bits()), &of_key)?;
            }
            let after_kept = started.elapsed();
            if count > 0 {
                let stats = flattener.stats();
                // Of what is written: none when the table is taken.
                let held_runs: u64 = table
                    .iter()
                    .flat_map(|(_, table)| table.iter())
                    .map(|set| set.len() as u64)
                    .sum();
                crate::flatten::note_breadth(C::DEBUG_NAME, flattener.breadth(12));
                ::tracing::info!(
                    target: "salsa::persistence",
                    ingredient = C::DEBUG_NAME,
                    memos = count,
                    // These memos must reconstruct native accumulator side outputs
                    // on restore, even if their return values are unchanged.
                    accumulator_payload_replays,
                    accumulator_graph_replays,
                    native_only_variants,
                    sets = distinct.len(),
                    table_taken = table_taken.is_some(),
                    set_edges,
                    set_runs = held_runs,
                    own_edges,
                    walked = stats.walked - before.walked,
                    reused = stats.reused - before.reused,
                    incomplete = stats.incomplete - before.incomplete,
                    universe = table.as_ref().map_or(0, |(universe, _)| universe.len() as u64),
                    distinct_sets = distinct.len(),
                    held_runs,
                    held_bytes = held_runs * 8,
                    widest_set_runs = table.iter().flat_map(|(_, table)| table.iter()).map(|set| set.len() as u64).max().unwrap_or(0),
                    kept_results = flattener.kept(),
                    reused_chunks,
                    reused_memos,
                    planned_chunks = plan.as_ref().map_or(0, |plan| plan.len() as u64),
                    keeping = keeping.is_some(),
                    clean_memos = items.iter().filter(|item| item.2).count() as u64,
                    // Not as the state had them, and why: they ran again (the value is in memory, even when it is what it was), or
                    // they are not what a restore made of them for another reason, such as having been spilled.
                    not_clean_in_memory = items.iter().filter(|item| !item.2 && item.1.in_memory()).count() as u64,
                    not_clean_other = items.iter().filter(|item| !item.2 && !item.1.in_memory()).count() as u64,
                    breadth = flattener.breadth(8),
                    reads_themselves = flattener.direct(8),
                    kinds = ?by_kind,
                    micros_restored_sets = u64::try_from(after_restored_sets.as_micros()).unwrap_or(u64::MAX),
                    micros_flattening_memos = u64::try_from((after_memos - after_restored_sets).as_micros()).unwrap_or(u64::MAX),
                    micros_localizing = u64::try_from((after_localize - after_memos).as_micros()).unwrap_or(u64::MAX),
                    micros_table = u64::try_from((after_table - after_localize).as_micros()).unwrap_or(u64::MAX),
                    micros_writing_memos = u64::try_from((after_written - after_table).as_micros()).unwrap_or(u64::MAX),
                    micros_writing_kept = u64::try_from((after_kept - after_written).as_micros()).unwrap_or(u64::MAX),
                    micros = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX),
                    "flattened the dependencies of the persisted memos"
                );
            }
            if shares {
                zalsa.return_save_flattener(flattener);
            }

            map.end()
        }
    }

    /// Flatten the dependency edges of one memo: the sets its non-persisted dependencies
    /// reach, and the edges of its own.
    ///
    /// # Safety
    ///
    /// The caller must prevent database writes throughout the traversal, including query
    /// execution that can reuse slots or modify memos. Concurrent read-only access is allowed.
    unsafe fn flatten_memo(
        zalsa: &Zalsa,
        edges: crate::zalsa_local::QueryEdges<'_>,
        flattener: &mut EdgeFlattener,
        _preserve_contributors: bool,
    ) -> (Vec<LeafSet>, Box<[QueryEdge]>, crate::flatten::Closure) {
        let mut sets: Vec<LeafSet> = Vec::new();
        let mut own = FxIndexSet::default();
        let mut closure = crate::flatten::Closure::nothing();
        flattener.met_no_memo = false;
        flattener.carried = crate::flatten::Closure::nothing();

        for edge in edges {
            // A memo restored and saved again still has its watermark.
            if edge.is_watermark() {
                own.insert(edge);
                continue;
            }
            // And the sets it refers to, which are saved as the sets they were.
            if let Some(id) = edge.restored_set() {
                let set = flattener.restored_set(id);
                if !sets.iter().any(|known| Arc::ptr_eq(known, &set)) {
                    sets.push(set);
                }
                continue;
            }

            let dependency = zalsa.lookup_ingredient(edge.key().ingredient_index());

            if dependency.is_persistable() {
                // If the dependency will be serialized, we can serialize the edge directly (or
                // the watermark, for an input that rarely changes).
                own.insert(if dependency.watermarked(zalsa, edge.key().key_index()) {
                    QueryEdge::watermark()
                } else {
                    edge
                });
            } else if dependency.as_function().is_some() {
                // SAFETY: The caller prevents database writes throughout the traversal.
                if let Some((set, below)) =
                    unsafe { crate::flatten::leaves_of(zalsa, edge, flattener) }
                {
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
                    // SAFETY: The caller prevents writes throughout this traversal.
                    && let Some(inputs) = unsafe {
                        flattener
                            .accumulator_graph
                            .transparent_inputs(zalsa, edge.key())
                    }
                {
                    own.extend(inputs.iter().copied());
                }
            } else {
                // Otherwise, serialize the minimum edges necessary to cover the dependency.
                // SAFETY: The caller prevents database writes throughout the traversal.
                unsafe {
                    dependency.collect_minimum_serialized_edges(zalsa, edge, &mut own, flattener);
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
        (sets, own.into_iter().collect(), closure)
    }

    /// Verify the persisted memos of `ingredient` that what flattening them sees is enough to
    /// verify: none of the inputs in their sets, and none of the queries between, changed after
    /// they were verified, and what they read could all be seen. It is the walk the save does to
    /// flatten, once, in place of a walk through everything each memo reads for every memo.
    ///
    /// # Safety
    ///
    /// `db` is the database of `ingredient`, and nothing writes to it or runs a query meanwhile.
    pub(super) unsafe fn verify_by_closure<C: Configuration>(
        ingredient: &IngredientImpl<C>,
        zalsa: &Zalsa,
        db: crate::database::RawDatabase<'_>,
    ) {
        if !C::PERSIST {
            return;
        }
        let started = std::time::Instant::now();
        let current = zalsa.current_revision();
        let mut flattener = EdgeFlattener::default();
        flattener.owner = Some(ingredient.index);
        // Whether each set has an edge that may have changed after a revision: found once for all
        // the memos that share the set.
        let mut unchanged: FxHashMap<(*const Runs, crate::Revision), bool> = FxHashMap::default();
        let (mut memos, mut by_closure) = (0u64, 0u64);
        for entry in <C::SalsaStruct<'_> as SalsaStructInDb>::entries(zalsa) {
            let memo_ingredient_index = ingredient
                .memo_ingredient_indices
                .get(entry.ingredient_index());
            let Some(memo) =
                ingredient.get_memo_from_table_for(zalsa, entry.key_index(), memo_ingredient_index)
            else {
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
            let QueryOriginRef::Derived(edges) = memo.header.origin() else {
                continue;
            };
            // SAFETY: The caller prevents database writes and queries running.
            let (sets, own, closure) = unsafe { flatten_memo(zalsa, edges, &mut flattener, false) };
            if !closure.trusted || closure.changed > verified_at {
                continue;
            }
            if !own
                .iter()
                .all(|edge| crate::flatten::edge_unchanged(db, zalsa, *edge, verified_at))
            {
                continue;
            }
            let sets_unchanged = sets.iter().all(|set| {
                *unchanged
                    .entry((Arc::as_ptr(set), verified_at))
                    .or_insert_with(|| {
                        flattener.edges_of(set).all(|edge| {
                            crate::flatten::edge_unchanged(db, zalsa, edge, verified_at)
                        })
                    })
            });
            if sets_unchanged {
                memo.header.mark_verified_now(zalsa);
                by_closure += 1;
            }
        }
        if memos > 0 {
            ::tracing::info!(
                target: "salsa::persistence",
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
    const HELD: &str = "held:";

    /// The start of the key of an entry that holds the kept results of a key.
    const KEPT: &str = "kept:";

    /// Bytes written as a byte string.
    struct AsBytes<'a>(&'a [u8]);

    impl serde::Serialize for AsBytes<'_> {
        fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            serializer.serialize_bytes(self.0)
        }
    }

    /// A byte string read back.
    struct FromBytes(Vec<u8>);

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

    impl<C: Configuration> IngredientImpl<C> {
        /// Decode what of `results` is only as a state has it. One that cannot be decoded is dropped, and said: its query runs.
        pub(super) fn decode_kept(
            &self,
            id: Id,
            results: &mut Vec<crate::variants::Kept<crate::function::delete::SharedBox<Memo<C>>>>,
        ) {
            results.retain_mut(|result| {
                if result.held.is_some() {
                    return true;
                }
                let Some(saved) = result.saved.as_deref() else {
                    return false;
                };
                match rmp_serde::from_slice::<SavedVariant<C>>(saved) {
                    Ok(SavedVariant {
                        said,
                        memo,
                        output_fingerprints,
                    }) => {
                        #[cfg(feature = "accumulator")]
                        if let Some(snapshot) = memo.header.revisions.contribution_snapshot()
                            && let Err(error) = snapshot.validate_root(self.database_key_index(id))
                        {
                            ::tracing::warn!(target: "salsa::variants", query = C::DEBUG_NAME, %error, "a kept contribution graph has the wrong root");
                            return false;
                        }
                        let mut read: crate::variants::Read = said
                            .into_iter()
                            .map(|(ingredient, id, held)| {
                                (
                                    crate::key::DatabaseKeyIndex::new(
                                        IngredientIndex::new(ingredient),
                                        Id::from_bits(id),
                                    ),
                                    held,
                                )
                            })
                            .collect();
                        #[cfg(feature = "accumulator")]
                        {
                            read.contribution_snapshot =
                                memo.header.revisions.contribution_snapshot().cloned();
                            read.contributors =
                                memo.header.revisions.contributors().map(|edges| {
                                    crate::function::accumulator_graph::ContributorLinks::Persisted(
                                        std::sync::Arc::from(edges),
                                    )
                                });
                        }
                        if let Some(fingerprints) = output_fingerprints {
                            let Some(outputs) = crate::variants::TrackedOutputs::from_saved(
                                self.database_key_index(id),
                                memo.header.revisions.tracked_struct_ids(),
                                fingerprints,
                            ) else {
                                ::tracing::warn!(target: "salsa::variants", query = C::DEBUG_NAME, "a kept result has an invalid output guard count");
                                return false;
                            };
                            read.outputs = Some(outputs);
                        }
                        crate::variants::DECODED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        result.held = Some((
                            read,
                            crate::function::delete::SharedBox(NonNull::from(Box::leak(Box::new(
                                memo,
                            )))),
                        ));
                        true
                    }
                    Err(error) => {
                        ::tracing::warn!(target: "salsa::variants", query = C::DEBUG_NAME, %error, "a kept result in the state could not be decoded");
                        false
                    }
                }
            });
        }
    }

    /// The default third field accepts the original two-element MessagePack
    /// sequence without reinterpreting a failed memo decode as another format.
    #[derive(serde::Deserialize)]
    #[serde(bound(deserialize = "Memo<C>: serde::Deserialize<'de>"))]
    struct SavedVariant<C: Configuration> {
        said: Vec<(u32, u64, u64)>,
        memo: Memo<C>,
        #[serde(default)]
        output_fingerprints: Option<Box<[u64]>>,
    }

    // Slice deserializers can lend a key; reader deserializers reuse their input buffers.
    // The borrowing annotation makes Serde keep the former borrowed and own only the latter.
    #[derive(serde::Deserialize)]
    #[serde(transparent)]
    struct IngredientKey<'a>(#[serde(borrow)] std::borrow::Cow<'a, str>);

    pub struct DeserializeIngredient<'db, C>
    where
        C: Configuration,
    {
        pub zalsa: &'db mut Zalsa,
        pub ingredient: &'db mut IngredientImpl<C>,
    }

    impl<'de, C> de::DeserializeSeed<'de> for DeserializeIngredient<'_, C>
    where
        C: Configuration,
    {
        type Value = ();

        fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            deserializer.deserialize_map(self)
        }
    }

    impl<'de, C> de::Visitor<'de> for DeserializeIngredient<'_, C>
    where
        C: Configuration,
    {
        type Value = ();

        fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
            formatter.write_str("a map")
        }

        fn visit_map<M>(self, mut access: M) -> Result<Self::Value, M::Error>
        where
            M: de::MapAccess<'de>,
        {
            let DeserializeIngredient { zalsa, ingredient } = self;

            // The sets the memos' dependencies are saved as, until the last memo is read.
            let _sets = crate::flatten::RestoringSets::enter();
            let mut restored_sets = None;
            let mut universe: Option<Vec<QueryEdge>> = None;
            let mut saw_memo = false;

            while let Some(IngredientKey(key)) = access.next_key()? {
                if key == "universe" {
                    if universe.is_some() || restored_sets.is_some() || saw_memo {
                        return Err(crate::restore::dependency_error(
                            crate::DependencyRestoreError::InvalidFieldOrder { field: "universe" },
                        ));
                    }
                    universe = Some(access.next_value()?);
                    continue;
                }
                if let Some(id) = key.strip_prefix(HELD) {
                    let id = Id::from_bits(id.parse::<u64>().map_err(de::Error::custom)?);
                    let of_key: Vec<(crate::tracked_struct::Identity, u64)> =
                        access.next_value()?;
                    let of_key = of_key
                        .into_iter()
                        .map(|(identity, made)| (identity, Id::from_bits(made)))
                        .collect();
                    ingredient
                        .held
                        .get_mut()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .insert(id, of_key);
                    ingredient
                        .has_held
                        .store(true, std::sync::atomic::Ordering::Release);
                    continue;
                }
                if let Some(id) = key.strip_prefix(KEPT) {
                    // Left as it is saved: decoded when its key is looked at.
                    let id = Id::from_bits(id.parse::<u64>().map_err(de::Error::custom)?);
                    let results: Vec<(Option<u64>, FromBytes)> = access.next_value()?;
                    let of_key = results
                        .into_iter()
                        .map(|(idle_since, result)| crate::variants::Kept {
                            held: None,
                            saved: Some(Arc::from(result.0)),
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
                        .has_variants
                        .store(true, std::sync::atomic::Ordering::Release);
                    continue;
                }
                if key == "sets" {
                    if restored_sets.is_some() || saw_memo {
                        return Err(crate::restore::dependency_error(
                            crate::DependencyRestoreError::InvalidFieldOrder { field: "sets" },
                        ));
                    }
                    let sets: Vec<Vec<(u32, u32)>> = access.next_value()?;
                    restored_sets = Some(
                        crate::flatten::SavedSets::install(
                            universe.take().unwrap_or_default(),
                            sets,
                            &mut zalsa.restored_dependency_sets,
                        )
                        .map_err(crate::restore::dependency_error)?,
                    );
                    continue;
                }
                saw_memo = true;
                let memo: Memo<C> = access.next_value()?;
                let (ingredient_index, id) = key
                    .split_once(':')
                    .ok_or_else(|| de::Error::custom("invalid database key"))?;

                let ingredient_index = IngredientIndex::new(
                    ingredient_index.parse::<u32>().map_err(de::Error::custom)?,
                );

                let id = Id::from_bits(id.parse::<u64>().map_err(de::Error::custom)?);

                #[cfg(feature = "accumulator")]
                if let Some(snapshot) = memo.header.revisions.contribution_snapshot() {
                    snapshot
                        .validate_root(ingredient.database_key_index(id))
                        .map_err(crate::restore::dependency_error)?;
                }

                let memo_ingredient_index =
                    ingredient.memo_ingredient_indices.get(ingredient_index);

                // SAFETY: Deserialization holds exclusive database access. The slot was restored
                // before its memos, but its saved revision may differ from the current runtime.
                let memo_table = unsafe { zalsa.table().dyn_memos_unchecked(id) };

                if memo.has_ram_payload() {
                    if let Some(ownership) = memo.header.revisions.ownership() {
                        ownership.attach(&zalsa.owner_index, ingredient.database_key_index(id));
                    }
                }
                if let Some(old) = memo_table.insert(
                    memo_ingredient_index,
                    // FIXME: Use `Box::into_non_null` once stable.
                    NonNull::from(Box::leak(Box::new(memo))),
                ) {
                    // SAFETY: Restoration owns the storage exclusively, including old memos.
                    unsafe {
                        drop(Box::from_raw(old.as_ptr()));
                    }
                }
            }

            ingredient.restored_sets = restored_sets;
            Ok(())
        }
    }
}
