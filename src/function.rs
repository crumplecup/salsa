pub(crate) use maybe_changed_after::VerifyResult;
pub(crate) use memo::ErasedMemo;
#[cfg(feature = "persistence")]
pub(crate) use memo::MemoHeader;
pub(crate) use sync::{ClaimGuard, ClaimResult, Reentrancy, SyncGuard, SyncOwner, SyncTable};

use std::any::Any;
use std::fmt;
use std::sync::OnceLock;
use std::sync::atomic::Ordering;

#[cfg(feature = "persistence")]
use crate::Database;
use crate::cycle::{CycleRecoveryStrategy, IterationStamp, ProvisionalStatus};
use crate::database::RawDatabase;
#[cfg(feature = "persistence")]
use crate::flatten::EdgeFlattener;
use crate::function::delete::DeletedEntries;
use crate::hash::{FxHashSet, FxIndexSet};
use crate::ingredient::Ingredient;
use crate::key::DatabaseKeyIndex;
use crate::plumbing::{self, MemoIngredientMap};
use crate::salsa_struct::SalsaStructInDb;
use crate::table::Table;
use crate::table::memo::{MemoEntryType, MemoSlot, MemoTableTypes};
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
#[cfg(feature = "persistence")]
mod layers;
pub(crate) mod maybe_changed_after;
mod memo;
#[cfg(feature = "persistence")]
pub(crate) mod outputs;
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
#[cfg(feature = "persistence")]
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

#[cfg(feature = "persistence")]
impl<'db> CertifyView<'db> {
    pub(crate) fn new(memo: ErasedMemo<'db>, zalsa: &Zalsa) -> Self {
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

    pub(crate) fn memo_entry_type(&self) -> MemoEntryType {
        self.ingredient.memo_entry_type()
    }

    pub(crate) fn sync_table(&self) -> &'db SyncTable {
        self.ingredient.sync_table()
    }

    /// Where this query's memo for `input` is in the memo table of `input`.
    #[cfg(feature = "persistence")]
    pub(crate) fn memo_index_for(&self, zalsa: &Zalsa, input: Id) -> MemoIngredientIndex {
        self.ingredient.memo_index_for(zalsa, input)
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn record_replaced_memos(
        &self,
        access: &crate::zalsa::MemoReclamation<'_>,
        on: bool,
    ) {
        self.ingredient.record_replaced_memos(access, on);
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn take_replaced_memos(
        &self,
        access: &crate::zalsa::MemoReclamation<'_>,
    ) -> crate::zalsa::ReplacedMemos {
        self.ingredient.take_replaced_memos(access)
    }

    /// The memos that made tracked structs and were replaced while recording, as [`Self::take_replaced_memos`] gives those that made none: those that can be put back, and the
    /// keys of those that cannot.
    ///
    #[cfg(feature = "persistence")]
    pub(crate) fn take_replaced_struct_makers(
        &self,
        access: &crate::zalsa::MemoReclamation<'_>,
    ) -> (crate::zalsa::ReplacedMemos, Vec<Id>) {
        self.ingredient.take_replaced_struct_makers(access)
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn take_created_memo_keys(&self) -> Vec<Id> {
        self.ingredient.take_created_memo_keys()
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn replace_owned_memo(
        &self,
        access: crate::zalsa::MemoMutation<'_>,
        memo: Box<dyn std::any::Any + Send>,
    ) -> Result<Option<Box<dyn std::any::Any + Send>>, Box<dyn std::any::Any + Send>> {
        self.ingredient.replace_owned_memo(access, memo)
    }

    /// Returns the cached memo for `input` during exclusive inspection. Unlike [`Self::memo`],
    /// which asserts that an interned key was interned in the latest revision, this also reads
    /// the memos of idle keys: the inspection keeps their slots from being reused or freed.
    #[cfg(feature = "persistence")]
    pub(crate) fn inspected_memo(
        &self,
        inspection: &crate::zalsa::MemoInspection<'db>,
        input: Id,
    ) -> Option<ErasedMemo<'db>> {
        self.ingredient.inspected_memo(inspection, input)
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

    /// The memo for `input` while `inspection` excludes writes to this ingredient's storage.
    /// Panics if this ingredient belongs to another storage.
    #[cfg(feature = "persistence")]
    fn inspected_memo<'db>(
        &'db self,
        inspection: &crate::zalsa::MemoInspection<'db>,
        input: Id,
    ) -> Option<ErasedMemo<'db>>;

    fn memo_entry_type(&self) -> MemoEntryType;

    fn sync_table(&self) -> &SyncTable;

    /// Where this query's memo for `input` is in the memo table of `input`.
    #[cfg(feature = "persistence")]
    fn memo_index_for(&self, zalsa: &Zalsa, input: Id) -> MemoIngredientIndex;

    /// Start or stop keeping the memos that running a query again replaces (see `Zalsa::record_memo_layer`).
    #[cfg(feature = "persistence")]
    fn record_replaced_memos(&self, access: &crate::zalsa::MemoReclamation<'_>, on: bool);

    /// The memos replaced while recording, as they were, the first of each key; recording stops.
    #[cfg(feature = "persistence")]
    fn take_replaced_memos(
        &self,
        access: &crate::zalsa::MemoReclamation<'_>,
    ) -> crate::zalsa::ReplacedMemos;

    /// The memos that made tracked structs and were replaced while recording. One whose run since made the same structs, of kinds whose fields are put back, is given back to
    /// be put back with them; the key of any other is given to be made out of date at each swap.
    ///
    #[cfg(feature = "persistence")]
    fn take_replaced_struct_makers(
        &self,
        access: &crate::zalsa::MemoReclamation<'_>,
    ) -> (crate::zalsa::ReplacedMemos, Vec<Id>);

    /// The keys that got a memo for the first time while recording.
    #[cfg(feature = "persistence")]
    fn take_created_memo_keys(&self) -> Vec<Id>;

    /// Install an owned memo through its exclusive mutation capability. A type
    /// mismatch returns the incoming allocation without changing the slot.
    #[cfg(feature = "persistence")]
    fn replace_owned_memo(
        &self,
        access: crate::zalsa::MemoMutation<'_>,
        memo: Box<dyn std::any::Any + Send>,
    ) -> Result<Option<Box<dyn std::any::Any + Send>>, Box<dyn std::any::Any + Send>>;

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

/// The kept results of each key.
#[cfg(feature = "persistence")]
type KeptVariants<C> =
    crate::hash::FxHashMap<Id, Vec<crate::variants::Kept<delete::SharedBox<memo::Memo<C>>>>>;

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

    /// A downcaster to `C::DbView`.
    ///
    /// # Safety
    ///
    /// The supplied database must be the same as the database used to construct the [`Views`]
    /// instances that this downcaster was derived from.
    view_caster: OnceLock<DatabaseDownCaster<C::DbView>>,

    /// The ingredient index we were assigned in the database.
    /// Used to construct `DatabaseKeyIndex` values.
    index: IngredientIndex,

    /// The index for the memo/sync tables
    ///
    /// This may be a [`crate::memo_ingredient_indices::MemoIngredientSingletonIndex`] or a
    /// [`crate::memo_ingredient_indices::MemoIngredientIndices`], depending on whether the
    /// tracked function's struct is a plain salsa struct or an enum `#[derive(Supertype)]`.
    memo_ingredient_indices: <C::SalsaStruct<'static> as SalsaStructInDb>::MemoIngredientMap,

    /// The capacity the eviction policy was built with, for a save that keeps it. Kept out of the group above, so
    /// that a persistence build reads the same cache line a build without it does on a memo hit.
    #[cfg(feature = "persistence")]
    eviction_capacity: usize,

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
    layers: layers::Layers,

    /// Keep borrowed diagnostic payloads alive through this revision, even if
    /// their retained variant is adopted or replaced after the read.
    #[cfg(all(feature = "accumulator", feature = "persistence"))]
    contribution_reads:
        OnceLock<Box<boxcar::Vec<std::sync::Arc<contribution_snapshot::ContributionSnapshot>>>>,
}

#[cfg(feature = "persistence")]
impl<C: Configuration> Drop for IngredientImpl<C> {
    /// Retained memos may be published allocations, which free only through retirement.
    /// Dropping the ingredient excludes their readers, so hand them to the deletion queue,
    /// whose own drop frees them.
    fn drop(&mut self) {
        use std::sync::PoisonError;
        let variants = std::mem::take(
            self.variants
                .get_mut()
                .unwrap_or_else(PoisonError::into_inner),
        );
        for kept in variants.into_values().flatten() {
            if let Some((_, memo)) = kept.held {
                self.deleted_entries.push_owned(memo);
            }
        }
        self.layers.retire_recorded(self.deleted_entries.erased());
    }
}

impl<C> IngredientImpl<C>
where
    C: Configuration,
{
    /// Hold `structs`, which a memo of `id` made.
    #[cfg(feature = "persistence")]
    fn hold(
        &self,
        id: Id,
        structs: impl IntoIterator<Item = (crate::tracked_struct::Identity, Id)>,
    ) {
        self.layers.hold(&self.touched, id, structs);
    }

    /// Starts a run of `id` from the identities of its held structs that are still there, before
    /// those of its old memo, which stand where both have one.
    #[cfg(feature = "persistence")]
    #[inline]
    fn seed_held(
        &self,
        zalsa: &Zalsa,
        id: Id,
        active_query: &crate::zalsa_local::ActiveQueryGuard<'_>,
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
        zalsa: &Zalsa,
        id: Id,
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
        id: Id,
        read: crate::variants::Read,
        memo: delete::SharedBox<memo::Memo<C>>,
    ) {
        let memo = delete::RetireOnDrop::new(&self.deleted_entries, memo);
        let mut variants = self
            .variants
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let of_key = variants.entry(id).or_default();
        // To replace the one that reads the same, what each reads is wanted.
        #[cfg(feature = "persistence")]
        self.decode_kept(id, of_key);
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
        self.deleted_entries.retire_matching_variants(of_key, &read);
        of_key.push(crate::variants::Kept {
            held: Some((read, memo.into_inner())),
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
            #[cfg(feature = "persistence")]
            variants: Default::default(),
            #[cfg(feature = "persistence")]
            layers: Default::default(),
            #[cfg(all(feature = "accumulator", feature = "persistence"))]
            contribution_reads: OnceLock::new(),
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

    #[cfg(feature = "persistence")]
    fn insert_memo<'db>(
        &'db self,
        zalsa: &'db Zalsa,
        id: Id,
        memo: memo::Memo<C>,
        memo_ingredient_index: MemoIngredientIndex,
    ) -> &'db memo::Memo<C> {
        let table = zalsa.memo_table_for::<C::SalsaStruct<'_>>(id);
        let key = self.database_key_index(id);
        self.insert_memo_at(zalsa, key, memo, table, memo_ingredient_index)
    }

    /// [`Self::insert_memo`] into the table of `id`, for a caller that has it already.
    ///
    /// Publishing is the same for every query but for the type of the memo, which only makes its
    /// allocation: see `publish_memo`.
    #[cfg(feature = "persistence")]
    #[inline]
    fn insert_memo_at<'db>(
        &'db self,
        zalsa: &'db Zalsa,
        key: DatabaseKeyIndex,
        mut memo: memo::Memo<C>,
        table: crate::table::memo::MemoTableWithTypes<'db>,
        memo_ingredient_index: MemoIngredientIndex,
    ) -> &'db memo::Memo<C> {
        memo.header.revisions.shrink_tracked_struct_ids();
        zalsa.assert_ingredient(self);
        let (new, replaced) = memo::publish_typed::<C>(
            zalsa,
            table,
            memo_ingredient_index,
            memo,
            key,
            memo::Retention {
                touched: &self.touched,
                deleted: self.deleted_entries.erased(),
                layers: &self.layers,
            },
        );
        if let memo::Replaced::ToLayers(replaced) = replaced {
            self.retain_replaced_in_layers(key.key_index(), replaced);
        }
        new
    }

    #[cfg(not(feature = "persistence"))]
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
        let (memo, replaced) =
            self.insert_memo_into_table_for(zalsa, id, Box::new(memo), memo_ingredient_index);
        if let Some(old_value) = replaced {
            self.deleted_entries.push_owned(old_value.into_inner());
        }
        memo
    }

    /// Where a memo that a newer one replaced goes, when a layer is recorded or a kept result waits for its memo: to the
    /// layer being recorded, to the kept results when the layer that is in force read it, and otherwise to be freed.
    #[cfg(feature = "persistence")]
    #[cold]
    #[inline(never)]
    fn retain_replaced_in_layers(&self, id: Id, replaced: Option<delete::OwnedMemo>) {
        let replaced = replaced.map(|old| {
            delete::RetireOnDrop::new(&self.deleted_entries, old.into_shared::<memo::Memo<C>>())
        });
        let recording = self
            .layers
            .recording
            .load(std::sync::atomic::Ordering::Acquire);
        let Some(old_value) = replaced else {
            if recording {
                self.layers.note_created(id);
            }
            return;
        };
        let makes_structs = recording
            && old_value
                .as_ref()
                .header
                .tracked_output_ids()
                .next()
                .is_some();
        // Each branch consumes the owner once; no copied pointer and flag
        // can accidentally give the allocation to two retention paths.
        if let Some(read) = self.layers.take_pending_read(id) {
            self.keep_variant(id, read, old_value.into_inner());
        } else if recording {
            let memo = old_value.into_inner().erase();
            if let Err(memo) = self.layers.record_replaced(id, memo, makes_structs) {
                self.deleted_entries.erased().push_erased(memo);
            }
        } else {
            self.deleted_entries.push_owned(old_value.into_inner());
        }
    }

    #[inline]
    fn memo_ingredient_index(&self, zalsa: &Zalsa, id: Id) -> MemoIngredientIndex {
        self.memo_ingredient_indices.get_zalsa_id(zalsa, id)
    }

    /// The view caster, for paths that cannot reach the storage to initialize it.
    #[cfg(feature = "accumulator")]
    fn view_caster(&self) -> &DatabaseDownCaster<C::DbView> {
        self.view_caster
            .get()
            .unwrap_or_else(|| Self::view_unregistered())
    }

    /// The view caster, taken from `zalsa`'s registered views if nothing has called this query
    /// yet: a restored memo can be verified, or its contributions walked, before then.
    #[inline]
    fn view_caster_in(&self, zalsa: &Zalsa) -> &DatabaseDownCaster<C::DbView> {
        match self.view_caster.get() {
            Some(caster) => caster,
            None => self.init_view_caster_from(zalsa),
        }
    }

    #[cold]
    fn init_view_caster_from(&self, zalsa: &Zalsa) -> &DatabaseDownCaster<C::DbView> {
        zalsa.assert_ingredient(self);
        match zalsa.views().try_downcaster_for::<C::DbView>() {
            Some(caster) => self.view_caster.get_or_init(|| *caster),
            None => Self::view_unregistered(),
        }
    }

    #[cold]
    #[inline(never)]
    fn view_unregistered() -> ! {
        panic!(
            "tracked function `{}` was reached before its database view `{}` was registered: \
             call a query that takes that view first, or register it with \
             `zalsa_register_downcaster` and call `init_view_casters` after restoring",
            C::DEBUG_NAME,
            std::any::type_name::<C::DbView>(),
        )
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

    fn memo_entry_type(&self) -> MemoEntryType {
        MemoEntryType::of::<Memo<C>>()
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

    #[cfg(feature = "persistence")]
    fn inspected_memo<'db>(
        &'db self,
        inspection: &crate::zalsa::MemoInspection<'db>,
        input: Id,
    ) -> Option<ErasedMemo<'db>> {
        inspection.assert_ingredient(self);
        let zalsa = inspection.storage();
        // SAFETY: The inspection borrows this storage's exclusive guard for `'db`, so no query
        // can execute, and no slot or memo can be replaced, reused or freed for that lifetime.
        let memo_slot = unsafe {
            MemoSlot::new(
                Table::inspected_memos(inspection, input),
                self.memo_ingredient_index(zalsa, input),
            )
        };

        memo_slot.get_erased()
    }

    fn sync_table(&self) -> &SyncTable {
        &self.sync_table
    }

    #[cfg(feature = "persistence")]
    fn memo_index_for(&self, zalsa: &Zalsa, input: Id) -> MemoIngredientIndex {
        self.memo_ingredient_index(zalsa, input)
    }

    #[cfg(feature = "persistence")]
    fn record_replaced_memos(&self, access: &crate::zalsa::MemoReclamation<'_>, on: bool) {
        access.assert_ingredient(self);
        self.layers
            .set_recording(on, |memo| memo.release_exclusive(access));
    }

    #[cfg(feature = "persistence")]
    fn take_replaced_memos(
        &self,
        access: &crate::zalsa::MemoReclamation<'_>,
    ) -> crate::zalsa::ReplacedMemos {
        access.assert_ingredient(self);
        let log = self.layers.take_recorded();
        let mut seen = rustc_hash::FxHashSet::default();
        log.into_iter()
            .filter_map(|(id, kept)| {
                // The first memo replaced for a key is the one that was there before: the later ones are the flipped state's own steps.
                let boxed = kept.try_reclaim_exclusive(access).unwrap_or_else(|owner| {
                    // Ingredient identity was validated before taking the log. A
                    // foreign owner means an internal ownership invariant failed;
                    // retain its allocation rather than invalidate foreign readers.
                    std::mem::forget(owner);
                    panic!("recorded memo belongs to another storage");
                });
                if seen.insert(id) {
                    Some((id, boxed))
                } else {
                    None
                }
            })
            .collect()
    }

    #[cfg(feature = "persistence")]
    fn take_replaced_struct_makers(
        &self,
        access: &crate::zalsa::MemoReclamation<'_>,
    ) -> (crate::zalsa::ReplacedMemos, Vec<Id>) {
        access.assert_ingredient(self);
        let inspection = access.inspection();
        let zalsa = inspection.storage();
        let restorable = |index| {
            zalsa
                .lookup_ingredient(index)
                .as_layered()
                .is_some_and(|layered| layered.keeps_fields())
        };
        let log = self.layers.take_recorded_stale();
        let made = |memo: &memo::Memo<C>| -> Vec<(IngredientIndex, Id)> {
            let mut made: Vec<(IngredientIndex, Id)> = memo
                .header
                .revisions
                .tracked_struct_ids()
                .iter()
                .map(|&(identity, id)| (identity.ingredient_index(), id))
                .collect();
            crate::chunks::sort_made(&mut made);
            made
        };
        let (mut put_back, mut stale) = (Vec::new(), Vec::new());
        let mut seen = rustc_hash::FxHashSet::default();
        for (id, kept) in log {
            // The first memo replaced for a key is the one that was there before.
            if !seen.insert(id) {
                kept.release_exclusive(access);
                continue;
            }
            let same = {
                let before = made(kept.downcast_ref::<memo::Memo<C>>());
                let mut now: Vec<_> = inspection
                    .get(self.database_key_index(id))
                    .map(|memo| memo.header().tracked_outputs().collect())
                    .unwrap_or_default();
                crate::chunks::sort_made(&mut now);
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
                    crate::tracing::diag!(INFO, target: "salsa::layers",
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
                    crate::tracing::diag!(INFO, target: "salsa::layers",
                        query = C::DEBUG_NAME,
                        made = zalsa.lookup_ingredient(*index).debug_name(),
                        key = id.as_bits(),
                        "a memo that made the same structs is not put back: the layer does not put back the fields of one of them"
                    );
                }
                now == before && before.iter().all(|(index, _)| restorable(*index))
            };
            if same {
                let boxed = kept.try_reclaim_exclusive(access).unwrap_or_else(|owner| {
                    // Ingredient identity was validated before taking the log. A
                    // foreign owner means an internal ownership invariant failed;
                    // retain its allocation rather than invalidate foreign readers.
                    std::mem::forget(owner);
                    panic!("recorded memo belongs to another storage");
                });
                put_back.push((id, boxed));
            } else {
                // What only the flip's memo made is held: the run that makes the state's own again is seeded from that memo, and does not make it.
                let before = kept
                    .downcast_ref::<memo::Memo<C>>()
                    .header
                    .revisions
                    .tracked_struct_ids()
                    .to_vec();
                // Inputs were restored before ending the layer, so native
                // arguments can be idle. Inspection keeps the slot alive
                // without validating or executing its maker.
                if let Some(now) = inspection.get(self.database_key_index(id)) {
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
                // Freed with the next revision, as a replaced memo is: a reference to it may be out.
                self.deleted_entries.erased().push_erased(kept);
                stale.push(id);
            }
        }
        (put_back, stale)
    }

    #[cfg(feature = "persistence")]
    fn take_created_memo_keys(&self) -> Vec<Id> {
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
    }

    #[cfg(feature = "persistence")]
    fn replace_owned_memo(
        &self,
        access: crate::zalsa::MemoMutation<'_>,
        memo: Box<dyn std::any::Any + Send>,
    ) -> Result<Option<Box<dyn std::any::Any + Send>>, Box<dyn std::any::Any + Send>> {
        let memo = memo.downcast::<memo::Memo<C>>()?;
        Ok(access
            .replace_owned(self, memo, |new, old, owner_index, key| {
                self.touched.touch();
                if let Some(ownership) = old.and_then(|memo| memo.header.revisions.ownership()) {
                    ownership.supersede();
                }
                if new.has_ram_payload()
                    && let Some(ownership) = new.header.revisions.ownership()
                {
                    ownership.attach(owner_index, key);
                }
            })
            .map(|old| old as Box<dyn std::any::Any + Send>))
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
    fn fingerprint(&self, db: &dyn Database, input: Id) -> Option<u64> {
        let zalsa = db.zalsa();
        zalsa.assert_ingredient(self);
        zalsa.memo_key_input(self.database_key_index(input))?;
        if !C::PERSIST {
            return None;
        }
        // Shared dependency sets are unordered: a query can be compared before
        // the interned argument edge that originally validated its memo slot.
        // Validate here so both capture and later variant matching are safe.
        if !zalsa
            .lookup_ingredient(zalsa.ingredient_index(input))
            .as_persist()
            .key_is_there(zalsa, input)
        {
            return None;
        }
        // What is compared with may never have been asked for in this process, which is what sets a query up: set up here, if its view is registered, and told nothing of
        // if not.
        Ingredient::init_view_caster(self, zalsa);
        let view = self.view_caster.get()?.try_downcast(db)?;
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

    fn location(&self) -> &'static crate::ingredient::Location {
        &C::LOCATION
    }

    fn ingredient_index(&self) -> IngredientIndex {
        self.index
    }

    unsafe fn maybe_changed_after(
        &self,
        zalsa: &Zalsa,
        db: RawDatabase<'_>,
        input: Id,
        revision: Revision,
    ) -> VerifyResult {
        // SAFETY: The `db` belongs to the ingredient as per caller invariant
        let db = unsafe { self.view_caster_in(zalsa).downcast_unchecked(db) };
        self.maybe_changed_after(db, input, revision)
    }

    #[cfg(feature = "persistence")]
    fn collect_minimum_serialized_edges(
        &self,
        reader: &crate::zalsa::MemoReader<'_>,
        edge: QueryEdge,
        serialized_edges: &mut FxIndexSet<QueryEdge>,
        flattener: &mut EdgeFlattener,
    ) {
        if let Some((set, closure)) = crate::flatten::leaves_of(reader, edge, flattener) {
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

    #[cfg(feature = "persistence")]
    fn invalidate_memo(&self, access: crate::zalsa::MemoMutation<'_>) {
        access.with_memo(self, |memo| {
            memo.header.invalidate();
            self.touched.touch();
        });
    }

    fn reset_for_new_revision(&mut self, table: &mut Table) {
        #[cfg(all(feature = "accumulator", feature = "persistence"))]
        if let Some(reads) = self.contribution_reads.get_mut() {
            reads.clear();
        }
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
            crate::tracing::diag!(DEBUG, target: "salsa::eviction",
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

    fn memo_table_types(&self) -> &MemoTableTypes {
        unreachable!("function does not allocate pages")
    }

    #[cfg(all(feature = "accumulator", feature = "persistence"))]
    fn accumulated_in<'db>(
        &'db self,
        db: &'db dyn Database,
        key_index: Id,
    ) -> (
        Option<&'db crate::accumulator::accumulated_map::AccumulatedMap>,
        crate::accumulator::accumulated_map::InputAccumulatedValues,
    ) {
        let zalsa = db.zalsa();
        zalsa.assert_ingredient(self);
        let view = self
            .view_caster_in(zalsa)
            .try_downcast(db)
            .expect("registered query view must match its owning database");
        self.accumulated_map(view, key_index)
    }

    #[cfg(all(feature = "accumulator", feature = "persistence"))]
    #[allow(private_interfaces)]
    fn accumulated_revisions<'db>(
        &'db self,
        db: &'db dyn Database,
        key_index: Id,
    ) -> &'db crate::zalsa_local::QueryRevisions {
        let zalsa = db.zalsa();
        zalsa.assert_ingredient(self);
        let view = self
            .view_caster_in(zalsa)
            .try_downcast(db)
            .expect("registered query view must match its owning database");
        let (zalsa, zalsa_local) = crate::zalsa::ZalsaDatabase::zalsas(view);
        &self
            .refresh_accumulated_memo(view, zalsa, zalsa_local, key_index)
            .header
            .revisions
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
        if self.view_caster.get().is_none()
            && zalsa.views().try_downcaster_for::<C::DbView>().is_some()
        {
            self.init_view_caster_from(zalsa);
        }
    }

    #[cfg(feature = "persistence")]
    fn values_in_memory(
        &self,
        inspection: &crate::zalsa::MemoInspection<'_>,
        inputs: Option<&FxHashSet<Id>>,
    ) -> u64 {
        inspection.assert_ingredient(self);
        let mut held = 0;
        for id in inspection.keys_matching(self.ingredient_index(), inputs) {
            if let Some(memo) = inspection.get(self.database_key_index(id)) {
                held += u64::from(memo.downcast::<C>().in_memory());
            }
        }
        held
    }

    #[cfg(feature = "persistence")]
    fn drop_value_in_memory(
        &self,
        access: crate::zalsa::MemoMutation<'_>,
        include_persisted: bool,
    ) -> bool {
        if C::PERSIST && !include_persisted {
            return false;
        }
        access
            .with_memo(self, |memo| {
                let held = memo.in_memory();
                if held {
                    memo.drop_in_memory_value();
                }
                held
            })
            .unwrap_or(false)
    }

    #[cfg(feature = "persistence")]
    fn drain_deferred_memos(&mut self) -> usize {
        self.deleted_entries.clear()
    }

    #[cfg(feature = "persistence")]
    fn retire_owned_value(
        &self,
        access: crate::zalsa::MemoMutation<'_>,
        #[cfg(feature = "persistence")] batch: Option<&mut crate::spill::SpillBatch<'_>>,
        report: &mut crate::OwnerRetirementReport,
    ) -> Result<(), crate::ownership::RetireError> {
        self.touched.touch();
        #[cfg(feature = "persistence")]
        let key = access.key();
        access
            .with_owned_memo(self, |memo, owner_index, storage| {
                let Some(ownership) = memo.header.revisions.ownership() else {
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
                if !memo.header.can_evict_value() || memo.header.may_be_provisional() {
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
                    match memo.prepare_spill(key, storage, batch) {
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
                memo.drop_in_memory_value();
                report.released += 1;
                Ok(())
            })
            .unwrap_or(Ok(()))
    }

    fn should_serialize(&self, zalsa: &Zalsa) -> bool {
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
    fn serialize<'db>(
        &'db self,
        inspection: &'db crate::zalsa::MemoInspection<'db>,
        f: &mut dyn FnMut(&dyn erased_serde::Serialize),
    ) {
        inspection.assert_ingredient(self);
        f(&persistence::SerializeIngredient {
            inspection,
            ingredient: self,
            errors: None,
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
            blobs: false,
        };

        serde::de::DeserializeSeed::deserialize(deserialize, deserializer)
    }

    #[cfg(feature = "persistence")]
    fn as_persist(&self) -> &dyn crate::ingredient::PersistIngredient {
        self
    }

    #[cfg(feature = "persistence")]
    fn as_layered(&self) -> Option<&dyn crate::ingredient::LayeredIngredient> {
        Some(self)
    }
}

#[cfg(feature = "persistence")]
impl<C> crate::ingredient::LayeredIngredient for IngredientImpl<C>
where
    C: Configuration,
{
    fn take_pending_variants(&self) -> Vec<(Id, crate::variants::Read)> {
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
    }

    fn keep_taken(&self, id: Id, read: crate::variants::Read, memo: Box<dyn std::any::Any + Send>) {
        if let Ok(memo) = memo.downcast::<memo::Memo<C>>() {
            self.keep_variant(id, read, delete::SharedBox::from_box(memo));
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
    fn keep_variants(&self, database: &dyn Database) -> (u64, u64) {
        let zalsa = database.zalsa();
        zalsa.assert_ingredient(self);
        if !self
            .layers
            .recording
            .load(std::sync::atomic::Ordering::Acquire)
        {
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
        let mut keys = self.layers.recorded_keys();
        keys.sort_unstable();
        keys.dedup();
        // A query nothing has asked for yet has no view to be asked through, and no key.
        if keys.is_empty() {
            return (0, 0);
        }
        let Some(view) = crate::views::try_view::<C::DbView>(database) else {
            return (0, 0);
        };
        for id in keys {
            // The key first: one that is an interned value an earlier flip of this layer asked for, and nothing has since, is validated for this revision before
            // anything reads it, and one whose slot another value has is no key of anything.
            let key_ingredient = zalsa.lookup_ingredient(zalsa.ingredient_index(id));
            if !key_ingredient.as_persist().key_is_there(zalsa, id) {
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
                    accumulator_graph::AccumulatorGraph::capture_current(database, &memo.header)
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
                crate::tracing::diag!(DEBUG, target: "salsa::variants", query = C::DEBUG_NAME, reason = reason.reason(), "a result requires native accumulator replay and is not kept");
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
                let Some(outputs) = crate::variants::TrackedOutputs::capture(&capture_claim) else {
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
                                let _rows = crate::rows::Scope::reading_attached();
                                C::deserialize(&mut rmp_serde::Deserializer::from_read_ref(
                                    bytes.as_ref(),
                                ))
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
                    database,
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
                    if !ingredient.as_persist().key_is_there(zalsa, key.key_index()) {
                        read = None;
                        break;
                    }
                    if let Some(read) = &mut read {
                        read.native_keys.push(key);
                    }
                } else if let Some(below) = ingredient
                    .as_persist()
                    .unsaved_reads(zalsa, key.key_index())
                {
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
                    ingredient.fingerprint(database, key.key_index()),
                ) {
                    read.push((key, held));
                } else {
                    crate::tracing::diag!(DEBUG, target: "salsa::variants", query = C::DEBUG_NAME, read = ingredient.debug_name(), "a result is not kept: it read what has no number for its value");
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
                        let _rows = crate::rows::Scope::reading_attached();
                        let decoded = C::deserialize(&mut rmp_serde::Deserializer::from_read_ref(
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
                            ingredient.fingerprint(database, held)?,
                        ));
                    }
                }
                Some(read)
            });
            if let Some(read) = read {
                let mut pending = self
                    .layers
                    .cold
                    .pending_variants
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                pending.insert(id, read);
                self.layers
                    .has_pending_variants
                    .store(true, std::sync::atomic::Ordering::Release);
                kept += 1;
            } else {
                not += 1;
            }
        }
        if kept + not > 0 {
            crate::tracing::diag!(DEBUG, target: "salsa::variants", query = C::DEBUG_NAME, variants_kept = kept, variants_not_kept = not, "the results of a flip of one query that said what they read");
        }
        (kept, not)
    }
}

#[cfg(feature = "persistence")]
impl<C> crate::ingredient::PersistIngredient for IngredientImpl<C>
where
    C: Configuration,
{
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
        inspection: &crate::zalsa::MemoInspection<'_>,
    ) -> Vec<Id> {
        inspection.assert_ingredient(self);
        let zalsa = inspection.storage();
        if !zalsa.has_accumulators() || self.restored_sets.is_none_or(|sets| sets.count() == 0) {
            return Vec::new();
        }
        let mut replays = Vec::new();
        let mut graph = accumulator_graph::AccumulatorGraph::default();
        for id in inspection.keys(self.ingredient_index()) {
            let Some(memo) = inspection.get(self.database_key_index(id)) else {
                continue;
            };
            if memo.header().revisions.contributors().is_none()
                && !graph.restored_order_is_complete(zalsa, memo.header().origin())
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
        inspection: &crate::zalsa::MemoInspection<'_>,
        batch: &mut crate::spill::SpillBatch<'_>,
        inputs: Option<&FxHashSet<Id>>,
    ) -> Result<(), crate::SpillWriteError> {
        self.touched.touch();
        {
            inspection.assert_ingredient(self);
            if !C::PERSIST {
                return Ok(());
            }
            let storage = inspection.storage().spill_storage();
            for id in inspection.keys_matching(self.ingredient_index(), inputs) {
                let key = self.database_key_index(id);
                if let Some(memo) = inspection.get(key) {
                    memo.downcast::<C>().prepare_spill(key, storage, batch)?;
                }
            }
        }
        #[cfg(not(feature = "persistence"))]
        let _ = (inspection, batch, inputs);
        Ok(())
    }
    fn commit_spill(
        &self,
        access: crate::zalsa::MemoMutation<'_>,
        flushed: &mut crate::spill::FlushedSpills,
        counters: &crate::spill::SpillCounters,
    ) -> bool {
        {
            let key = access.key();
            access
                .with_spilled_memo(self, |memo, storage| {
                    memo.commit_spill(key, storage, flushed, counters);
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
    fn verify_persisted_by_closure(&self, db: &dyn Database) {
        let zalsa = db.zalsa();
        zalsa.assert_ingredient(self);
        // Flattened value dependencies cannot update accumulator summaries. Use
        // native verification without running queries when accumulators are enabled.
        #[cfg(feature = "accumulator")]
        if zalsa.has_accumulators() {
            crate::tracing::diag!(DEBUG, target: "salsa::persistence", ingredient = C::DEBUG_NAME, strategy = "native_accumulators", "verification preserves the accumulator contributor graph");
            crate::function::maybe_changed_after::running_nothing(|| {
                crate::ingredient::PersistIngredient::verify_persisted(self, db, 0, 1);
            });
            return;
        }
        Ingredient::init_view_caster(self, zalsa);
        let Some(db) = crate::views::try_view::<C::DbView>(db) else {
            return;
        };
        persistence::verify_by_closure(self, crate::database::AsDynDatabase::as_dyn_database(db));
    }
    fn verify_persisted(&self, db: &dyn Database, part: usize, parts: usize) {
        let zalsa = db.zalsa();
        zalsa.assert_ingredient(self);
        if !C::PERSIST {
            return;
        }
        Ingredient::init_view_caster(self, zalsa);
        let Some(db) = crate::views::try_view::<C::DbView>(db) else {
            return;
        };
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
            // Verifying marks the memo verified now if nothing it depends on changed; if
            // something did, the query runs again and its memo is replaced.
            match self.maybe_changed_after(db, entry.key_index(), verified_at) {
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
    fn verify_persisted_key(&self, db: &dyn Database, input: Id) {
        let zalsa = db.zalsa();
        zalsa.assert_ingredient(self);
        let Some(input_ingredient) = zalsa.memo_key_input(self.database_key_index(input)) else {
            return;
        };
        if !zalsa
            .lookup_ingredient(input_ingredient)
            .as_persist()
            .prepare_memo_key(zalsa, input)
        {
            return;
        }
        let memo_ingredient_index = self.memo_ingredient_index(zalsa, input);
        let Some(memo) = self.get_memo_from_table_for(zalsa, input, memo_ingredient_index) else {
            return;
        };
        let verified_at = memo.header.verified_at.load();
        // What another's walk went through is current by now.
        if !memo.should_serialize() || memo.header.is_verified_at(zalsa.current_revision()) {
            return;
        }
        let Some(db) = crate::views::try_view::<C::DbView>(db) else {
            return;
        };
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
    fn serialize_with_errors<'db>(
        &'db self,
        inspection: &'db crate::zalsa::MemoInspection<'db>,
        errors: &'db crate::save::SaveContext,
        f: &mut dyn FnMut(&dyn erased_serde::Serialize),
    ) {
        inspection.assert_ingredient(self);
        f(&persistence::SerializeIngredient {
            inspection,
            ingredient: self,
            errors: Some(errors),
        })
    }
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
    use crate::hash::FxHashMap;
    use crate::plumbing::{MemoIngredientMap, SalsaStructInDb};
    use crate::sync::Arc;
    use crate::zalsa::Zalsa;
    use crate::zalsa_local::persistence::PersistentQueryOrigin;
    use crate::zalsa_local::{QueryEdge, QueryOriginRef};
    use crate::{Id, IngredientIndex};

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

    pub(super) struct SerializeIngredient<'db, C>
    where
        C: Configuration,
    {
        pub inspection: &'db crate::zalsa::MemoInspection<'db>,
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
                inspection,
                errors,
            } = self;
            let blobs = crate::blob::writing();
            let reader = crate::zalsa::MemoReader::snapshot(inspection);
            let zalsa = reader.storage();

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
                    let (sets, own, _) = flatten_memo(&reader, edges, flattener, true);
                    Flat::Derived(sets, own)
                }
                QueryOriginRef::DerivedUntracked(edges) => {
                    let (sets, own, _) = flatten_memo(&reader, edges, flattener, true);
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

            // The sets the memos are saved as referring to: those of the table the last state had are positions in it, and a set
            // that is not one of them is added to the end. The restored sets are not made as sets here: only those a memo that is
            // saved again refers to are (and they are a restored memo's, so are found as the memos are flattened), which is a few of
            // them, and the table the last state had is taken as it is.
            let mut numbers: FxHashMap<*const Runs, u32> = FxHashMap::default();
            let restored_count = keeping.map_or(0, |sets| sets.count() as usize);
            let mut added: Vec<LeafSet> = Vec::new();
            let mut made_seen = 0;
            let after_restored_sets = started.elapsed();
            // What the edges of the sets are, by ingredient: for a message only, and a visit of every edge of every set (billions, in a workspace),
            // so it is made when the message is asked for.
            let tally_kinds = crate::tracing::diag_enabled!(INFO, target: "salsa::persistence");
            let mut by_kind: std::collections::BTreeMap<&'static str, u64> = Default::default();
            let mut own_edges: u64 = 0;
            let mut count = 0_usize;
            // Flattening the memos, and asking what they replay, in the loop that looks at each.
            let mut looking = [std::time::Duration::ZERO; 2];
            let mut accumulator_payload_replays = 0u64;
            let mut accumulator_graph_replays = 0u64;
            // How much of what was restored is used before it is saved again: (restored and held, decoded, verified or run in
            // this revision, made since). What a memo costs to restore is paid for all of them, and what it saves for these.
            let counting_use = crate::tracing::diag_enabled!(INFO, target: "salsa::restored_use");
            let mut used = [0u64; 4];
            // Why a memo is not kept as the last state had it, which is what makes the save encode it again: there are no
            // sets restored to keep its numbers by, it replays accumulated values, it is not the bytes a restore left (its value was
            // computed, or it is new), it was flagged out of date, or its bytes were written as of another revision.
            let mut not_kept = [0u64; 5];
            // The memos as they are saved, and what each is called by the memos that read it: in the order they
            // are saved (see below), and in the plan, to find the runs of them that are a chunk of it.
            let mut items: Vec<(String, &Memo<C>, bool)> = Vec::new();
            let mut names: Vec<u64> = Vec::new();
            // Asked for by the `salsa::explain` target: for the first few memos that depend on a
            // crate the tool added, the chain of queries that leads there. The memos of the lowest
            // keys are the ones made first.
            let mut explain = crate::tracing::diag_enabled!(DEBUG, target: "salsa::explain");
            let mut shown = 0;
            for entry in <C::SalsaStruct<'_> as SalsaStructInDb>::entries(zalsa) {
                let Some(memo) = memo_of(&entry) else {
                    continue;
                };
                count += 1;
                if counting_use {
                    if memo.is_from_state() {
                        used[0] += 1;
                        used[1] += u64::from(memo.holds_decoded());
                        used[2] +=
                            u64::from(memo.header.verified_at.load() == zalsa.current_revision());
                    } else {
                        used[3] += 1;
                    }
                }
                // A memo as the state held it keeps its bytes whatever else changed: not flattened.
                let lap = std::time::Instant::now();
                let replay = memo.accumulator_replay_for_save(&reader, &mut flattener);
                looking[1] += lap.elapsed();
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
                let clean = keeping.is_some() && replay.is_none() && memo.bytes_hold_at(zalsa);
                if !clean {
                    let why = if keeping.is_none() {
                        0
                    } else if replay.is_some() {
                        1
                    } else if !memo.is_from_state() {
                        2
                    } else if memo
                        .header
                        .revisions
                        .out_of_date(std::sync::atomic::Ordering::Acquire)
                    {
                        3
                    } else {
                        4
                    };
                    not_kept[why] += 1;
                }
                items.push((
                    entry_key(
                        entry.ingredient_index().as_u32(),
                        entry.key_index().as_bits(),
                    ),
                    memo,
                    clean,
                ));
                names.push(entry.key_index().as_bits());
                if clean {
                    continue;
                }
                let lap = std::time::Instant::now();
                let flat = flat_of(memo, &mut flattener);
                looking[0] += lap.elapsed();
                let (Flat::Derived(sets, own) | Flat::DerivedUntracked(sets, own)) = &flat else {
                    continue;
                };
                if let Some(saved) = keeping {
                    for (number, set) in &flattener.restored_made()[made_seen..] {
                        if let Some(local) = saved.local(*number) {
                            numbers.entry(Arc::as_ptr(set)).or_insert(local);
                        }
                    }
                    made_seen = flattener.restored_made().len();
                }
                own_edges += own.len() as u64;
                if own.len() > 12
                    && crate::tracing::diag_enabled!(DEBUG, target: "salsa::own_edges")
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
                    crate::tracing::diag!(DEBUG, target: "salsa::own_edges", ingredient = C::DEBUG_NAME, edges = own.len() as u64, by = ?by, "what a saved memo keeps of its own, by ingredient");
                }
                for set in sets {
                    numbers.entry(Arc::as_ptr(set)).or_insert_with(|| {
                        if tally_kinds {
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
                        }
                        added.push(Arc::clone(set));
                        u32::try_from(restored_count + added.len() - 1)
                            .expect("fewer than 2^32 sets")
                    });
                }
                if explain {
                    let reaches = sets
                        .iter()
                        .flat_map(|set| flattener.edges_of(set))
                        .chain(own.iter().copied())
                        .any(|edge| crate::flatten::is_low_crate_data(zalsa, edge));
                    if reaches
                        && let Some(path) = crate::flatten::explain_low_crate_data(
                            &reader,
                            memo.header.origin().edges(),
                        )
                    {
                        crate::tracing::diag!(DEBUG, target: "salsa::explain",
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
            // Each memo is saved next to the memos it reads, so that a tool that cuts the entries into chunks as they
            // come keeps together what is read together (see `chunks::dependency_order`). What a memo reads of
            // other queries' memos is not part of that: only its own query's are entries of this map.
            let after_looking = started.elapsed();
            let items = {
                let mut reads = crate::chunks::Reads::new(&names);
                for (_, memo, _) in &items {
                    reads.next_entry();
                    for edge in memo.header.origin().edges() {
                        if !edge.is_summary() && edge.key().ingredient_index() == ingredient.index {
                            reads.reads(edge.key().key_index().as_bits());
                        }
                    }
                }
                let order = crate::chunks::dependency_order(reads);
                let mut items: Vec<Option<_>> = items.into_iter().map(Some).collect();
                order
                    .into_iter()
                    .map(|entry| items[entry].take().expect("each entry is placed once"))
                    .collect::<Vec<_>>()
            };
            let after_memos = started.elapsed();
            let ordering = after_memos - after_looking;
            if counting_use {
                crate::tracing::diag!(INFO, target: "salsa::restored_use",
                    ingredient = C::DEBUG_NAME,
                    saved = count as u64,
                    restored = used[0],
                    decoded = used[1],
                    verified = used[2],
                    made = used[3],
                    "what of the memos a state restored this run used"
                );
            }
            // The table of sets is the last state's when no set is new: the sets it had, in the order it had them, are what its universe was made from. It is taken
            // with the chunk it is in, and not made and written again, when that chunk is the plan's first and the memos that share it hold.
            let mut table_why = "taken";
            let (mut sharing_memos, mut sharing_not_kept) = (0u64, 0u64);
            // The chunks of the last file that are its table of sets, and the memos the first has with it: `universe` and `sets`
            // at first, and each time sets were added since, a piece with the list of edges they added and the sets.
            let table_taken: Option<(Vec<usize>, usize)> = 'table: {
                let Some(plan) = plan.as_ref() else {
                    table_why = "the last file did not have this ingredient cut";
                    break 'table None;
                };
                let Some(restored) = keeping else {
                    table_why = "the ingredient restored no sets";
                    break 'table None;
                };
                if restored.count() == 0 && !added.is_empty() {
                    table_why = "the last table had no sets to add to";
                    break 'table None;
                }
                let chunks: Vec<usize> = plan
                    .iter()
                    .enumerate()
                    .filter(|(_, chunk)| crate::chunks::is_table_key(&chunk.first_key))
                    .map(|(index, _)| index)
                    .collect();
                let Some(&first) = chunks.first() else {
                    table_why = "the plan has no chunk of sets";
                    break 'table None;
                };
                let chunk = &plan[first];
                if chunk.first_key != "universe" {
                    table_why = "the table of the last file does not begin with the list of edges";
                    break 'table None;
                }
                // What was added is a piece of a list of edges and the sets, and nothing else.
                if chunks[1..].iter().enumerate().any(|(piece, &index)| {
                    plan[index].first_key != format!("universe+{}", piece + 1)
                        || plan[index].entries != 2
                }) {
                    table_why = "a piece added to the table is not as it was made";
                    break 'table None;
                }
                let Some(memos) = chunk
                    .entries
                    .checked_sub(2)
                    .and_then(|memos| usize::try_from(memos).ok())
                else {
                    table_why = "the chunk of sets is cut short";
                    break 'table None;
                };
                let Some(sharing) = items.get(..memos) else {
                    table_why = "the chunk of sets has more memos than there are";
                    break 'table None;
                };
                sharing_memos = memos as u64;
                sharing_not_kept = sharing.iter().filter(|item| !item.2).count() as u64;
                if sharing_not_kept > 0 {
                    table_why = "a memo in the chunk of the sets is not as it was";
                    break 'table None;
                }
                if crate::chunks::key_digest(
                    ["universe", "sets"]
                        .into_iter()
                        .chain(sharing.iter().map(|item| item.0.as_str())),
                ) != chunk.keys
                {
                    table_why =
                        "the memos in the chunk of the sets are not those the last file had";
                    break 'table None;
                }
                Some((chunks, memos))
            };
            // The sets there are now that the last table did not have are added to it, as a piece.
            let appended = table_taken.as_ref().filter(|_| !added.is_empty()).map(|_| {
                let base: Vec<QueryEdge> = keeping
                    .and_then(|sets| sets.ids().next())
                    .map(|id| crate::flatten::shared_set(id).listed().to_vec())
                    .unwrap_or_default();
                flattener.localize_extending(&base, &added)
            });
            crate::tracing::diag!(INFO, target: "salsa::save_reuse",
                ingredient = C::DEBUG_NAME,
                memos = count as u64,
                kept = count as u64 - not_kept.iter().sum::<u64>(),
                not_kept_no_sets = not_kept[0],
                not_kept_replay = not_kept[1],
                not_kept_not_the_restored_bytes = not_kept[2],
                not_kept_out_of_date = not_kept[3],
                not_kept_bytes_of_another_revision = not_kept[4],
                restored_sets = keeping.map_or(0, |sets| u64::from(sets.count())),
                sets = (restored_count + added.len()) as u64,
                table = table_why,
                sets_added = added.len() as u64,
                memos_with_the_table = sharing_memos,
                of_them_not_kept = sharing_not_kept,
                "why a save of the memos of an ingredient encodes what it does"
            );
            // A table that is made again is made of all the sets there are: the restored ones, which are made as sets now, and the new.
            let table = table_taken.is_none().then(|| {
                let mut distinct: Vec<LeafSet> = Vec::with_capacity(restored_count + added.len());
                if let Some(saved) = keeping {
                    distinct.extend(saved.ids().map(|id| flattener.restored_set(id)));
                    for (number, set) in &flattener.restored_made()[made_seen..] {
                        if let Some(local) = saved.local(*number) {
                            numbers.entry(Arc::as_ptr(set)).or_insert(local);
                        }
                    }
                }
                distinct.extend(added.iter().cloned());
                flattener.localize(&distinct)
            });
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
                .layers
                .cold
                .held
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut map = serializer.serialize_map(Some(count + 2 + kept.len() + held.len()))?;
            // The list of edges the sets are positions in, then the sets.
            match (&table, &table_taken) {
                (Some((universe, table)), _) => {
                    // As bytes of their own, as the memos are: read from them with the format, and not an element at a time
                    // through the erasure of the restore.
                    crate::blob::serialize_entry(
                        &mut map,
                        blobs,
                        "universe",
                        universe,
                        serde::ser::Error::custom,
                    )?;
                    crate::blob::serialize_entry(
                        &mut map,
                        blobs,
                        "sets",
                        &crate::set_table::Table {
                            sets: table,
                            packed: blobs,
                        },
                        serde::ser::Error::custom,
                    )?;
                }
                (None, Some((chunks, _))) => {
                    for index in chunks {
                        map.serialize_entry(
                            &format!("{}{index}", crate::chunks::REUSED_PREFIX),
                            &(),
                        )?;
                    }
                    if let Some((universe, table)) = &appended {
                        crate::blob::serialize_entry(
                            &mut map,
                            blobs,
                            &format!("universe+{}", chunks.len()),
                            universe,
                            serde::ser::Error::custom,
                        )?;
                        crate::blob::serialize_entry(
                            &mut map,
                            blobs,
                            &format!("sets+{}", chunks.len()),
                            &crate::set_table::Table {
                                sets: table,
                                packed: blobs,
                            },
                            serde::ser::Error::custom,
                        )?;
                    }
                }
                (None, None) => {}
            }
            let after_table = started.elapsed();
            // Second pass: each memo, with its origin as the sets are numbered, and for each run of
            // memos that is a chunk of the last state and as it was, the chunk and not the memos.
            // The rows the values of these memos may name parts as: the database's, which is saved after them.
            let rows = crate::rows::RowsIngredient::table_of(zalsa);
            let mut reused_chunks = table_taken
                .as_ref()
                .map_or(0, |(chunks, _)| chunks.len() as u64);
            let mut reused_memos = table_taken.as_ref().map_or(0, |(_, memos)| *memos as u64);
            // Flattening a memo that is written, making its origin, and encoding and writing the entry.
            let mut writing = [std::time::Duration::ZERO; 3];
            let mut write = |map: &mut S::SerializeMap,
                             key: &str,
                             memo: &Memo<C>,
                             clean: bool|
             -> Result<(), S::Error> {
                // A memo as the last state had it is written with the numbers of the sets it refers to, which are what its
                // edges say: it is not flattened, which would make each of those sets as a set to find them again.
                let kept = if clean {
                    keeping.and_then(|saved| kept_origin(zalsa, memo, saved))
                } else {
                    None
                };
                let origin = match kept {
                    Some(origin) => origin,
                    None => {
                        let lap = std::time::Instant::now();
                        let flat = flat_of(memo, &mut flattener);
                        writing[0] += lap.elapsed();
                        // A memo that was restored and is written again with the ones near it refers to a set the last table had, which
                        // is made as a set by this, if it was not before.
                        if let Some(saved) = keeping {
                            for (number, set) in &flattener.restored_made()[made_seen..] {
                                if let Some(local) = saved.local(*number) {
                                    numbers.entry(Arc::as_ptr(set)).or_insert(local);
                                }
                            }
                            made_seen = flattener.restored_made().len();
                        }
                        let number = |set: &LeafSet| numbers[&Arc::as_ptr(set)];
                        match flat {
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
                        }
                    }
                };
                let lap = std::time::Instant::now();
                let replay = memo.accumulator_replay_for_save(&reader, &mut flattener);
                let mapped = memo.with_origin(
                    origin,
                    memo.counts_as_current(zalsa),
                    replay.is_some(),
                    *errors,
                    Some(&rows),
                );
                #[cfg(feature = "accumulator")]
                let mapped = {
                    // A saved query keeps its ordered contributors only for what it reads through queries that are
                    // not saved: without one the snapshot would be made and dropped.
                    let contributors = (!C::PERSIST
                        || crate::function::accumulator_graph::reads_unsaved_query(
                            zalsa,
                            memo.header.revisions.accumulator_origin(),
                        ))
                    .then(|| {
                        flattener
                            .accumulator_graph
                            .snapshot_inputs(&reader, &memo.header)
                    })
                    .flatten()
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
                writing[1] += lap.elapsed();
                let lap = std::time::Instant::now();
                let written = crate::blob::serialize_entry(map, blobs, key, &mapped, |source| {
                    crate::save::encode_error(
                        *errors,
                        crate::SaveErrorKind::Memo {
                            query: C::DEBUG_NAME,
                        },
                        source,
                    )
                });
                writing[2] += lap.elapsed();
                written
            };
            if let Some(plan) = plan.as_ref().filter(|_| keeping.is_some()) {
                let first: FxHashMap<&str, (usize, &crate::chunks::PlannedChunk)> = plan
                    .iter()
                    .enumerate()
                    .map(|(index, chunk)| (chunk.first_key.as_str(), (index, chunk)))
                    .collect();
                let mut at = table_taken.as_ref().map_or(0, |(_, memos)| *memos);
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
                    write(&mut map, key, memo, *clean)?;
                    at += 1;
                }
            } else {
                for (key, memo, clean) in &items {
                    write(&mut map, key, memo, *clean)?;
                }
            }

            let after_written = started.elapsed();

            // The kept results (see `crate::variants`), an entry for each key and in the order of the keys, so that they are cut and taken from the last state as the
            // memos are. Each result is the bytes it has, and is encoded only when it has none.
            let mut keys: Vec<Id> = kept.keys().copied().collect();
            crate::chunks::sort_ids(&mut keys);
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
                    let memo = memo.as_ref();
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
                    // A kept variant is decoded when its key is looked at, apart from the table: it is written in full.
                    let memo = memo.with_origin(
                        PersistentQueryOrigin::shared_derived(Vec::new(), edges),
                        memo.counts_as_current(zalsa),
                        memo.accumulator_replay_for_variant(zalsa, read).is_some(),
                        *errors,
                        None,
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
                sort_by_bytes(&mut results);
                map.serialize_entry(&format!("{KEPT}{}", id.as_bits()), &results)?;
            }

            // The held structs (see `held`), an entry for each key in the order of the keys.
            let mut keys: Vec<Id> = held.keys().copied().collect();
            crate::chunks::sort_ids(&mut keys);
            for id in keys {
                let of_key: Vec<(&crate::tracked_struct::Identity, u64)> = held[&id]
                    .iter()
                    .map(|(identity, made)| (identity, made.as_bits()))
                    .collect();
                map.serialize_entry(&format!("{HELD}{}", id.as_bits()), &of_key)?;
            }
            let after_kept = started.elapsed();
            if count > 0 {
                let (mut clean_memos, mut not_clean_in_memory, mut not_clean_other) = (0, 0, 0);
                for (_, memo, clean) in &items {
                    if *clean {
                        clean_memos += 1;
                    } else if memo.in_memory() {
                        not_clean_in_memory += 1;
                    } else {
                        not_clean_other += 1;
                    }
                }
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
            crate::statistics::note_breadth(ingredient, flattener.breadth(12));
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
    fn kept_origin<C: Configuration>(
        zalsa: &Zalsa,
        memo: &Memo<C>,
        saved: crate::flatten::SavedSets,
    ) -> Option<PersistentQueryOrigin> {
        let (edges, untracked) = match memo.header.origin() {
            QueryOriginRef::Derived(edges) => (edges, false),
            QueryOriginRef::DerivedUntracked(edges) => (edges, true),
            QueryOriginRef::Assigned(_) => return None,
        };
        let mut sets: Vec<u32> = Vec::new();
        let mut own: crate::hash::FxIndexSet<QueryEdge> = Default::default();
        for edge in edges {
            if edge.is_watermark() {
                own.insert(edge);
            } else if let Some(id) = edge.restored_set() {
                let local = saved.local(id.number())?;
                if !sets.contains(&local) {
                    sets.push(local);
                }
            } else {
                let dependency = zalsa.lookup_ingredient(edge.key().ingredient_index());
                if !dependency.is_persistable() {
                    return None;
                }
                own.insert(
                    if dependency
                        .as_persist()
                        .watermarked(zalsa, edge.key().key_index())
                    {
                        QueryEdge::watermark()
                    } else {
                        edge
                    },
                );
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
    fn flatten_memo(
        reader: &crate::zalsa::MemoReader<'_>,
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
                own.insert(
                    if dependency
                        .as_persist()
                        .watermarked(zalsa, edge.key().key_index())
                    {
                        QueryEdge::watermark()
                    } else {
                        edge
                    },
                );
            } else if dependency.as_function().is_some() {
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
                dependency.collect_minimum_serialized_edges(reader, edge, &mut own, flattener);
            }
        }

        closure.merge(std::mem::replace(
            &mut flattener.carried,
            crate::flatten::Closure::nothing(),
        ));
        if std::mem::take(&mut flattener.met_no_memo) {
            closure.trusted = false;
        }
        let edges = own.drain(..).collect();
        flattener.own = own;
        (sets, edges, closure)
    }

    /// Verify the persisted memos of `ingredient` that what flattening them sees is enough to
    /// verify: none of the inputs in their sets, and none of the queries between, changed after
    /// they were verified, and what they read could all be seen. It is the walk the save does to
    /// flatten, once, in place of a walk through everything each memo reads for every memo.
    pub(super) fn verify_by_closure<C: Configuration>(
        ingredient: &IngredientImpl<C>,
        database: &dyn crate::Database,
    ) {
        if !C::PERSIST {
            return;
        }
        let reader = crate::zalsa::MemoReader::current(database);
        let zalsa = reader.storage();
        let started = std::time::Instant::now();
        let current = zalsa.current_revision();
        let mut flattener = EdgeFlattener::default();
        flattener.owner = Some(ingredient.index);
        // Whether each set has an edge that may have changed after a revision: found once for all
        // the memos that share the set.
        let mut unchanged: FxHashMap<(*const Runs, crate::Revision), bool> = FxHashMap::default();
        // And of the edges of the sets, which are in many.
        let mut known = crate::flatten::UnchangedSince::default();
        let (mut memos, mut by_closure) = (0u64, 0u64);
        let (mut walking, mut checking) = (std::time::Duration::ZERO, std::time::Duration::ZERO);
        for key in reader.keys(ingredient.index) {
            let Some(memo) = reader.get(ingredient.database_key_index(key)) else {
                continue;
            };
            let memo = memo.downcast::<C>();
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
            let lap = std::time::Instant::now();
            let (sets, own, closure) = flatten_memo(&reader, edges, &mut flattener, false);
            walking += lap.elapsed();
            if !closure.trusted || closure.changed > verified_at {
                continue;
            }
            let lap = std::time::Instant::now();
            if !own
                .iter()
                .all(|edge| crate::flatten::edge_unchanged(database, *edge, verified_at))
            {
                continue;
            }
            let sets_unchanged = sets.iter().all(|set| {
                *unchanged
                    .entry((Arc::as_ptr(set), verified_at))
                    .or_insert_with(|| {
                        flattener.all_hold_since(set, verified_at, &mut known, |edge| {
                            crate::flatten::edge_unchanged(database, edge, verified_at)
                        })
                    })
            });
            checking += lap.elapsed();
            if sets_unchanged {
                memo.header.mark_verified_now(zalsa);
                by_closure += 1;
            }
        }
        if memos > 0 {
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
    const HELD: &str = "held:";

    /// The start of the key of an entry that holds the kept results of a key.
    const KEPT: &str = "kept:";

    /// Bytes written as a byte string.
    struct AsBytes<'a>(&'a [u8]);

    /// `results` in the order of their bytes: not compiled for each query.
    #[inline(never)]
    fn sort_by_bytes(results: &mut [(Option<u64>, AsBytes<'_>)]) {
        results.sort_unstable_by_key(|result| result.1.0);
    }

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
        #[cold]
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
                            crate::tracing::diag!(WARN, target: "salsa::variants", query = C::DEBUG_NAME, %error, "a kept contribution graph has the wrong root");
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
                                crate::tracing::diag!(WARN, target: "salsa::variants", query = C::DEBUG_NAME, "a kept result has an invalid output guard count");
                                return false;
                            };
                            read.outputs = Some(outputs);
                        }
                        crate::variants::DECODED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        result.held = Some((
                            read,
                            crate::function::delete::SharedBox::from_box(Box::new(memo)),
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
        C: Configuration,
    {
        pub zalsa: &'db mut Zalsa,
        pub ingredient: &'db mut IngredientImpl<C>,
        /// Whether the memos are saved as bytes of their own: set from the deserializer that reads them.
        pub blobs: bool,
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
            let blobs = crate::blob::reading();
            deserializer.deserialize_map(Self { blobs, ..self })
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
            let DeserializeIngredient {
                zalsa,
                ingredient,
                blobs,
            } = self;

            // The sets the memos' dependencies are saved as, until the last memo is read.
            let _sets = crate::flatten::RestoringSets::enter();
            let mut restored_sets = None;
            // The table: the list of edges and the sets, then what was added to them each time a save added sets to the table of
            // the one before. It is installed when the first thing that is not of it is read, or the map ends.
            let mut universe: Option<Vec<QueryEdge>> = None;
            let mut sets: Option<Vec<Vec<(u32, u32)>>> = None;
            let mut saw_memo = false;

            let mut key = std::borrow::Cow::Borrowed("");
            while access.next_key_seed(IngredientKey(&mut key))?.is_some() {
                if !crate::chunks::is_table_key(&key) && restored_sets.is_none() && sets.is_some() {
                    restored_sets = Some(
                        crate::flatten::SavedSets::install(
                            universe.take().unwrap_or_default(),
                            sets.take().unwrap_or_default(),
                            &mut zalsa.restored_dependency_sets,
                        )
                        .map_err(crate::restore::dependency_error)?,
                    );
                }
                if key == "universe" {
                    if universe.is_some() || restored_sets.is_some() || saw_memo {
                        return Err(crate::restore::dependency_error(
                            crate::DependencyRestoreError::InvalidFieldOrder { field: "universe" },
                        ));
                    }
                    universe = Some(crate::blob::next_value(&mut access, blobs)?);
                    continue;
                }
                if key.starts_with("universe+") {
                    let Some(universe) = universe
                        .as_mut()
                        .filter(|_| sets.is_some() && restored_sets.is_none() && !saw_memo)
                    else {
                        return Err(crate::restore::dependency_error(
                            crate::DependencyRestoreError::InvalidFieldOrder { field: "universe+" },
                        ));
                    };
                    let added: Vec<QueryEdge> = crate::blob::next_value(&mut access, blobs)?;
                    universe.extend(added);
                    continue;
                }
                if key.starts_with("sets+") {
                    let Some(sets) = sets
                        .as_mut()
                        .filter(|_| restored_sets.is_none() && !saw_memo)
                    else {
                        return Err(crate::restore::dependency_error(
                            crate::DependencyRestoreError::InvalidFieldOrder { field: "sets+" },
                        ));
                    };
                    let added = crate::blob::next_runs(&mut access, blobs)?;
                    sets.extend(added);
                    continue;
                }
                if let Some(id) = key.strip_prefix(HELD) {
                    let id = Id::try_from_bits(id.parse::<u64>().map_err(de::Error::custom)?)
                        .ok_or_else(|| de::Error::custom("invalid held memo ID"))?;
                    let of_key: Vec<(crate::tracked_struct::Identity, u64)> =
                        access.next_value()?;
                    let of_key = of_key
                        .into_iter()
                        .map(|(identity, made)| {
                            Id::try_from_bits(made)
                                .map(|made| (identity, made))
                                .ok_or_else(|| de::Error::custom("invalid held output ID"))
                        })
                        .collect::<Result<_, M::Error>>()?;
                    ingredient
                        .layers
                        .cold
                        .held
                        .get_mut()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .insert(id, of_key);
                    ingredient
                        .layers
                        .has_held
                        .store(true, std::sync::atomic::Ordering::Release);
                    continue;
                }
                if let Some(id) = key.strip_prefix(KEPT) {
                    // Left as it is saved: decoded when its key is looked at.
                    let id = Id::try_from_bits(id.parse::<u64>().map_err(de::Error::custom)?)
                        .ok_or_else(|| de::Error::custom("invalid kept memo ID"))?;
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
                        .layers
                        .has_variants
                        .store(true, std::sync::atomic::Ordering::Release);
                    continue;
                }
                if key == "sets" {
                    if sets.is_some() || restored_sets.is_some() || saw_memo {
                        return Err(crate::restore::dependency_error(
                            crate::DependencyRestoreError::InvalidFieldOrder { field: "sets" },
                        ));
                    }
                    sets = Some(crate::blob::next_runs(&mut access, blobs)?);
                    continue;
                }
                saw_memo = true;
                let memo: Memo<C> = crate::blob::next_value(&mut access, blobs)?;
                let (ingredient_index, id) = key
                    .split_once(':')
                    .ok_or_else(|| de::Error::custom("invalid database key"))?;

                let ingredient_index =
                    ingredient_index.parse::<u32>().map_err(de::Error::custom)?;

                let id = Id::try_from_bits(id.parse::<u64>().map_err(de::Error::custom)?)
                    .ok_or_else(|| de::Error::custom("invalid memo ID"))?;

                #[cfg(feature = "accumulator")]
                if let Some(snapshot) = memo.header.revisions.contribution_snapshot() {
                    snapshot
                        .validate_root(ingredient.database_key_index(id))
                        .map_err(crate::restore::dependency_error)?;
                }

                zalsa
                    .exclusive_memos()
                    .restore_memo(ingredient, ingredient_index, id, memo)
                    .map_err(crate::restore::state_error)?;
            }

            // A map with a table and nothing after it.
            if restored_sets.is_none() && sets.is_some() {
                restored_sets = Some(
                    crate::flatten::SavedSets::install(
                        universe.take().unwrap_or_default(),
                        sets.take().unwrap_or_default(),
                        &mut zalsa.restored_dependency_sets,
                    )
                    .map_err(crate::restore::dependency_error)?,
                );
            }
            ingredient.restored_sets = restored_sets;
            Ok(())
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
