pub(crate) use maybe_changed_after::VerifyResult;
pub(crate) use memo::ErasedMemo;
#[cfg(feature = "persistence")]
pub(crate) use memo::MemoHeader;
pub(crate) use sync::{ClaimGuard, ClaimResult, Reentrancy, SyncGuard, SyncOwner, SyncTable};

use std::any::Any;
use std::fmt;
use std::sync::OnceLock;
use std::sync::atomic::Ordering;

use crate::cycle::{CycleRecoveryStrategy, IterationStamp, ProvisionalStatus};
#[cfg(feature = "persistence")]
use crate::flatten::EdgeFlattener;
use crate::function::delete::DeletedEntries;
use crate::hash::{FxHashSet, FxIndexSet};
use crate::ingredient::Ingredient;
use crate::ingredient_cache::Bound;
use crate::key::DatabaseKeyIndex;
use crate::plumbing;
use crate::salsa_struct::SalsaStructInDb;
use crate::table::Table;
use crate::table::memo::TypedSlot;
use crate::views::DatabaseDownCaster;
use crate::zalsa::{IngredientIndex, JarKind, Zalsa};
use crate::zalsa_local::QueryEdge;
use crate::{Cycle, Id, Revision};

#[cfg(feature = "accumulator")]
mod accumulated;
#[cfg(all(feature = "accumulator", feature = "persistence"))]
pub(crate) mod accumulator_graph;
mod backdate;
#[cfg(all(feature = "accumulator", feature = "persistence"))]
pub(crate) mod contribution_snapshot;
pub(crate) mod delete;
mod diff_outputs;
mod eviction;
mod execute;
mod fetch;
#[cfg(feature = "persistence")]
mod keep;
#[cfg(feature = "persistence")]
mod layer_slots;
#[cfg(feature = "persistence")]
mod layers;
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
pub use eviction::{
    EvictionPolicy, HasCapacity, Lru, NoopEviction, cap_capacities, lift_capacities,
};

pub type Memo<C> = memo::Memo<C>;

/// Configuration for a Salsa function ingredient.
///
/// What may be held at `'static` is not promised by the implementor: [`Self::output_erasure`] is the proof of it.
pub trait Configuration: Any {
    const DEBUG_NAME: &'static str;
    const LOCATION: crate::ingredient::Location;
    const PERSIST: bool;

    /// The database that this function is associated with.
    type DbView: ?Sized + crate::Database;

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
    type Output<'db>: Send + Sync;

    /// The proof that what the function returns may be held by its memos at `'static`, and read at the lifetime of the
    /// borrow of a memo (see [`Erasure`](crate::erasure::Erasure)): the macros make it, from what the output is.
    fn output_erasure() -> crate::erasure::Erasure<crate::erasure::OutputOf<Self>>
    where
        Self: Sized;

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

    /// Says every handle that `output` holds to `tracer`. There is no default: a query that keeps handles
    /// has to say them, and the macros generate this from the output's type, so none is left out.
    fn trace_output(output: &Self::Output<'_>, tracer: &mut dyn crate::Tracer);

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

    /// See [`FunctionIngredient::accumulated_revisions`].
    #[cfg(all(feature = "accumulator", feature = "persistence"))]
    #[allow(private_interfaces)]
    pub(crate) fn accumulated_revisions(
        &self,
        db: crate::ingredient::OwnDatabase<'db>,
        key_index: Id,
    ) -> &'db crate::zalsa_local::QueryRevisions {
        self.ingredient.accumulated_revisions(db, key_index)
    }

    /// See [`FunctionIngredient::mark_validated_output`].
    pub(crate) fn mark_validated_output(
        &self,
        zalsa: &Zalsa,
        executor: DatabaseKeyIndex,
        output_key: Id,
    ) {
        self.ingredient
            .mark_validated_output(zalsa, executor, output_key);
    }

    pub(crate) fn memo(&self, zalsa: &'db Zalsa, input: Id) -> Option<ErasedMemo<'db>> {
        self.ingredient.memo(zalsa, input)
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn sync_table(&self) -> &'db SyncTable {
        self.ingredient.sync_table()
    }

    /// Whether the query at `key` is claimed, as [`SyncTable::peek_claim`] says: a struct that is gone has no claim.
    pub(crate) fn peek_claim(
        &self,
        zalsa: &'db Zalsa,
        key: Id,
        reentrant: Reentrancy,
    ) -> ClaimResult<'db, ()> {
        self.ingredient.peek_claim(zalsa, key, reentrant)
    }

    /// Marks the query at `key` as a transfer target, and says which thread owns it: `None` if it is not claimed.
    pub(crate) fn mark_as_transfer_target(&self, zalsa: &'db Zalsa, key: Id) -> Option<SyncOwner> {
        self.ingredient.mark_as_transfer_target(zalsa, key)
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn take_erased(
        &self,
        guard: &mut crate::table::column::SlotGuardMut<'_>,
    ) -> Option<Box<dyn crate::table::memo::Memo>> {
        self.ingredient.take_erased(guard)
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn record_replaced_memos(
        &self,
        access: crate::zalsa::OwnReclamation<'_, '_>,
        on: bool,
    ) {
        self.ingredient.record_replaced_memos(access, on);
    }

    /// The memos a layer being recorded took out of their slots, as a set of the memos of this query that puts them back, with the empty
    /// slots of the keys in `emptied`; and the keys of the memos that made tracked structs and cannot be put back (see
    /// [`IngredientImpl::layer_slots`]).
    #[cfg(feature = "persistence")]
    pub(crate) fn layer_slots(
        &self,
        access: crate::zalsa::OwnReclamation<'_, '_>,
        created: &crate::hash::FxHashSet<Id>,
        emptied: Vec<Id>,
    ) -> (Option<crate::zalsa::OwnedSlots>, Vec<Id>) {
        self.ingredient.layer_slots(access, created, emptied)
    }

    /// A set of empty entries for the slots of `ids`.
    #[cfg(feature = "persistence")]
    pub(crate) fn empty_slots(
        &self,
        access: crate::zalsa::OwnReclamation<'_, '_>,
        ids: Vec<Id>,
    ) -> crate::zalsa::OwnedSlots {
        self.ingredient.empty_slots(access, ids)
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn take_created_memo_keys(&self) -> Vec<Id> {
        self.ingredient.take_created_memo_keys()
    }

    /// Returns the cached memo for `input` during exclusive inspection. Unlike [`Self::memo`],
    /// which asserts that an interned key was interned in the latest revision, this also reads
    /// the memos of idle keys: the inspection keeps their slots from being reused or freed.
    #[cfg(feature = "persistence")]
    pub(crate) fn inspected_memo(
        &self,
        inspection: crate::zalsa::IngredientInspection<'db>,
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

    /// The value specified for `output_key` is valid in the current revision, as the query `executor` that specified it was found green.
    fn mark_validated_output(&self, zalsa: &Zalsa, executor: DatabaseKeyIndex, output_key: Id);

    /// Refresh and borrow the revisions of the memo at `key_index` through its owning database, for the values that accumulated in it.
    #[cfg(all(feature = "accumulator", feature = "persistence"))]
    #[allow(private_interfaces)]
    fn accumulated_revisions<'db>(
        &'db self,
        db: crate::ingredient::OwnDatabase<'db>,
        key_index: Id,
    ) -> &'db crate::zalsa_local::QueryRevisions;

    /// The memo for `input` while `inspection` excludes writes to this ingredient's storage.
    #[cfg(feature = "persistence")]
    fn inspected_memo<'db>(
        &'db self,
        inspection: crate::zalsa::IngredientInspection<'db>,
        input: Id,
    ) -> Option<ErasedMemo<'db>>;

    #[cfg(feature = "persistence")]
    fn sync_table(&self) -> &SyncTable;

    /// As [`SyncTable::peek_claim`] for the query at `key`, whose cell is found by its slot: the key of a struct that is gone is not
    /// claimed.
    fn peek_claim<'db>(
        &'db self,
        zalsa: &'db Zalsa,
        key: Id,
        reentrant: Reentrancy,
    ) -> ClaimResult<'db, ()>;

    /// As [`SyncTable::mark_as_transfer_target`] for the query at `key`.
    fn mark_as_transfer_target<'db>(&'db self, zalsa: &'db Zalsa, key: Id) -> Option<SyncOwner>;

    /// Takes the memo of this query out of the slot that `guard` holds, as what every memo is.
    #[cfg(feature = "persistence")]
    fn take_erased(
        &self,
        guard: &mut crate::table::column::SlotGuardMut<'_>,
    ) -> Option<Box<dyn crate::table::memo::Memo>>;

    /// Start or stop keeping the memos that running a query again replaces (see `Zalsa::record_memo_layer`).
    #[cfg(feature = "persistence")]
    fn record_replaced_memos(&self, access: crate::zalsa::OwnReclamation<'_, '_>, on: bool);

    /// The memos replaced while recording, as they were, the first of each key (recording stops), and those of the keys in `emptied`, as a set of
    /// the memos of this query. The memos that made tracked structs and were replaced are in it when their run since made the same structs, of
    /// kinds whose fields are put back, and the key of any other is given to be made out of date at each swap.
    #[cfg(feature = "persistence")]
    fn layer_slots(
        &self,
        access: crate::zalsa::OwnReclamation<'_, '_>,
        created: &crate::hash::FxHashSet<Id>,
        emptied: Vec<Id>,
    ) -> (Option<crate::zalsa::OwnedSlots>, Vec<Id>);

    /// A set of empty entries for the slots of `ids`: swapping it puts what is in them in the set.
    #[cfg(feature = "persistence")]
    fn empty_slots(
        &self,
        access: crate::zalsa::OwnReclamation<'_, '_>,
        ids: Vec<Id>,
    ) -> crate::zalsa::OwnedSlots;

    /// The keys that got a memo for the first time while recording.
    #[cfg(feature = "persistence")]
    fn take_created_memo_keys(&self) -> Vec<Id>;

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
    ///
    /// Typed: this is the index of a function ingredient, and this is where one is made (see
    /// [`IngredientIndex::of_function_made_with`]).
    index: IngredientIndex<crate::zalsa::Function>,

    /// The memos of this query, as the type they are: found by the position of the slot of the struct they are of.
    ///
    /// Shared with the storage, which registers it with each struct the query is of, so that what has no memo type (taking the
    /// memos of a struct that is deleted) has it.
    column: crate::sync::Arc<crate::table::column::Column<Memo<C>, C::StructShape>>,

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

    /// The results that the sets of memos this query made for a layer took out of their slots to be kept, which are kept by the next
    /// [`LayeredIngredient::drain_kept`]. Each set holds it, so what is in it is a memo of this query without being recovered as one.
    #[cfg(feature = "persistence")]
    kept_inbox: std::sync::Arc<layer_slots::Inbox<C>>,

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
        self.deleted_entries.erased_mut().retire_recorded();
    }
}

impl<C> IngredientImpl<C>
where
    C: Configuration,
{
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
        zalsa: &mut Zalsa,
        index: IngredientIndex,
        struct_indices: crate::memo_ingredient_indices::IngredientIndices,
        eviction_capacity: usize,
    ) -> Self {
        let function_index = IngredientIndex::of_function_made_with(index);
        let column = crate::sync::Arc::new(crate::table::column::Column::new(
            index,
            struct_indices.iter(),
        ));
        for struct_index in struct_indices.iter() {
            zalsa.register_column(struct_index, index, column.clone());
        }
        Self {
            index: function_index,
            column,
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
            #[cfg(feature = "persistence")]
            kept_inbox: Default::default(),
            #[cfg(all(feature = "accumulator", feature = "persistence"))]
            contribution_reads: OnceLock::new(),
            view_caster: OnceLock::new(),
            sync_table: SyncTable::new(function_index),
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
        self.function_key(key).erase()
    }

    /// The key of this function's query for `key`, as the key of a function: its type says so.
    #[inline]
    pub(crate) fn function_key(&self, key: Id) -> DatabaseKeyIndex<crate::zalsa::Function> {
        DatabaseKeyIndex::of_function(self.index, key)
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

impl<C: Configuration> crate::table::memo::HasColumn<Memo<C>> for IngredientImpl<C> {
    type Shape = C::StructShape;

    #[inline(always)]
    fn column(&self) -> &crate::table::column::Column<Memo<C>, C::StructShape> {
        &self.column
    }

    #[inline(always)]
    fn guard_of_live<'z>(
        &self,
        zalsa: &'z Zalsa,
        id: Id,
    ) -> crate::table::column::SlotGuard<'z, C::StructShape> {
        zalsa.guard_of_live::<C::SalsaStruct<'_>>(id)
    }

    #[inline(always)]
    fn open<'z>(
        &self,
        zalsa: &'z Zalsa,
        id: Id,
    ) -> Result<crate::table::column::SlotGuard<'z, C::StructShape>, crate::Gone> {
        zalsa.open_for::<C::SalsaStruct<'_>>(id)
    }
}

impl<'db, C: Configuration> Bound<'db, IngredientImpl<C>> {
    #[cfg(feature = "persistence")]
    fn insert_memo(
        self,
        id: Id,
        memo: memo::Memo<C>,
        slot: &TypedSlot<'db, Memo<C>, C::StructShape>,
    ) -> &'db memo::Memo<C> {
        self.insert_memo_at(self.database_key_index(id), memo, slot)
    }

    /// [`Self::insert_memo`] into the table of `id`, for a caller that has it already.
    ///
    /// Publishing is the same for every query but for the type of the memo, which only makes its
    /// allocation: see `publish_memo`.
    #[cfg(feature = "persistence")]
    #[inline]
    fn insert_memo_at(
        self,
        key: DatabaseKeyIndex,
        mut memo: memo::Memo<C>,
        slot: &TypedSlot<'db, Memo<C>, C::StructShape>,
    ) -> &'db memo::Memo<C> {
        let zalsa = self.zalsa();
        let this = self.ingredient();
        memo.header.revisions.shrink_tracked_struct_ids();
        let (new, replaced) = memo::publish_typed::<C>(
            zalsa,
            slot,
            memo,
            key,
            memo::Retention {
                touched: &this.touched,
                deleted: &this.deleted_entries,
                layers: &this.layers,
            },
        );
        if let memo::Replaced::ToLayers(replaced) = replaced {
            this.retain_replaced_in_layers(key.key_index(), replaced);
        }
        new
    }

    #[cfg(not(feature = "persistence"))]
    fn insert_memo(
        self,
        id: Id,
        mut memo: memo::Memo<C>,
        slot: &TypedSlot<'db, Memo<C>, C::StructShape>,
    ) -> &'db memo::Memo<C> {
        let this = self.ingredient();
        if let Some(tracked_struct_ids) = memo.header.revisions.tracked_struct_ids_mut() {
            tracked_struct_ids.shrink_to_fit();
        }
        let (memo, replaced) = self.insert_memo_into_table_for(id, Box::new(memo), slot);
        if let Some(old_value) = replaced {
            this.deleted_entries.push_owned(old_value.into_inner());
        }
        memo
    }
}

impl<C: Configuration> IngredientImpl<C> {
    /// The memo of this query for `input`, as what it is: the column that holds it is this ingredient's own, so nothing says it
    /// again and nothing has to be checked to use it as a `Memo<C>`.
    pub(crate) fn memo_of<'db>(&'db self, zalsa: &'db Zalsa, input: Id) -> Option<&'db Memo<C>> {
        self.memo_slot(zalsa, input).ok()?.get()
    }

    /// As [`Self::memo_of`], while `inspection` excludes writes to this ingredient's storage.
    #[cfg(feature = "persistence")]
    pub(crate) fn inspected_memo_of<'db>(
        &'db self,
        inspection: crate::zalsa::IngredientInspection<'db>,
        input: Id,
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
        inspection: crate::zalsa::IngredientInspection<'db>,
        input: Id,
    ) -> Option<&'db Memo<C>> {
        inspection
            .is_memo_slot(self.database_key_index(input))
            .then_some(())?;
        self.inspected_memo_of(inspection, input)
    }

    /// The memos that made tracked structs and were replaced while recording: those whose run since made the same structs, of kinds whose
    /// fields are put back, are given to be put back with them, and the key of any other is given to be made out of date at each swap.
    #[cfg(feature = "persistence")]
    fn take_replaced_struct_makers(
        &self,
        access: crate::zalsa::OwnReclamation<'_, '_>,
    ) -> (layer_slots::Taken<C>, Vec<Id>) {
        let access = access.access();
        let of = replaced::Of {
            name: C::DEBUG_NAME,
            index: self.index.erase(),
            layers: &self.layers,
            touched: &self.touched,
        };
        let (mut put_back, mut stale) = (Vec::new(), Vec::new());
        let mut seen = rustc_hash::FxHashSet::default();
        for (id, kept) in self.deleted_entries.take_recorded_stale() {
            // The first memo replaced for a key is the one that was there before.
            if !seen.insert(id) {
                kept.release_exclusive(access);
            } else if replaced::put_back(access, &of, id, kept.header()) {
                let boxed = kept.try_reclaim_exclusive(access).unwrap_or_else(|owner| {
                    // Ingredient identity was validated before taking the log. A
                    // foreign owner means an internal ownership invariant failed;
                    // retain its allocation rather than invalidate foreign readers.
                    std::mem::forget(owner);
                    panic!("recorded memo belongs to another storage");
                });
                put_back.push((id, boxed));
            } else {
                // Freed with the next revision, as a replaced memo is: a reference to it may be out.
                self.deleted_entries.retire_logged(kept);
                stale.push(id);
            }
        }
        (put_back, stale)
    }

    /// Where a memo that a newer one replaced goes, when a layer is recorded or a kept result waits for its memo: to the
    /// layer being recorded, to the kept results when the layer that is in force read it, and otherwise to be freed.
    #[cfg(feature = "persistence")]
    #[cold]
    #[inline(never)]
    fn retain_replaced_in_layers(&self, id: Id, replaced: Option<delete::OwnedAs<memo::Memo<C>>>) {
        let replaced =
            replaced.map(|old| delete::RetireOnDrop::new(&self.deleted_entries, old.into_shared()));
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
            self.deleted_entries
                .record_or_retire(id, old_value.into_inner(), makes_structs);
        } else {
            self.deleted_entries.push_owned(old_value.into_inner());
        }
    }

    /// The view caster, taken from `zalsa`'s registered views if nothing has called this query
    /// yet: a restored memo can be verified, or its contributions walked, before then.
    #[cfg(all(feature = "accumulator", feature = "persistence"))]
    #[inline]
    fn view_caster_in(&self, zalsa: &Zalsa) -> &DatabaseDownCaster<C::DbView> {
        match self.view_caster.get() {
            Some(caster) => caster,
            None => self.init_view_caster_from(zalsa),
        }
    }

    #[cfg(feature = "persistence")]
    #[cold]
    fn init_view_caster_from(&self, zalsa: &Zalsa) -> &DatabaseDownCaster<C::DbView> {
        zalsa.assert_ingredient(self);
        match zalsa.views().try_downcaster_for::<C::DbView>() {
            Some(caster) => self.view_caster.get_or_init(|| *caster),
            None => Self::view_unregistered(),
        }
    }

    #[cfg(feature = "persistence")]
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

    fn memo<'db>(&'db self, zalsa: &'db Zalsa, input: Id) -> Option<ErasedMemo<'db>> {
        self.memo_of(zalsa, input).map(ErasedMemo::of)
    }

    /// A query that specified the value for `output_key` was found green, so the value is valid in the current revision. A query that
    /// specified it in one revision and does not in the next leaves the (now stale) memo: its `verified_at` has not changed, so it is
    /// dirty if it is read, and there is nothing to remove.
    #[cfg(all(feature = "accumulator", feature = "persistence"))]
    #[allow(private_interfaces)]
    fn accumulated_revisions<'db>(
        &'db self,
        db: crate::ingredient::OwnDatabase<'db>,
        key_index: Id,
    ) -> &'db crate::zalsa_local::QueryRevisions {
        let (zalsa, db) = (db.storage(), db.database());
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

    fn mark_validated_output(&self, zalsa: &Zalsa, executor: DatabaseKeyIndex, output_key: Id) {
        let database_key_index = self.database_key_index(output_key);
        let memo_slot = self.memo_slot(zalsa, output_key).ok();
        specify::validate_specified_value(
            zalsa,
            executor,
            database_key_index,
            memo_slot.and_then(|slot| slot.get()).map(ErasedMemo::of),
        );
    }

    #[cfg(feature = "persistence")]
    fn inspected_memo<'db>(
        &'db self,
        inspection: crate::zalsa::IngredientInspection<'db>,
        input: Id,
    ) -> Option<ErasedMemo<'db>> {
        self.inspected_memo_of(inspection, input)
            .map(ErasedMemo::of)
    }

    #[cfg(feature = "persistence")]
    fn sync_table(&self) -> &SyncTable {
        &self.sync_table
    }

    fn peek_claim<'db>(
        &'db self,
        zalsa: &'db Zalsa,
        key: Id,
        reentrant: Reentrancy,
    ) -> ClaimResult<'db, ()> {
        match self.memo_slot(zalsa, key) {
            Ok(slot) => self
                .sync_table
                .peek_claim(zalsa, key, slot.claim_cell(), reentrant),
            // A struct that is gone is not computing anything.
            Err(_) => ClaimResult::Claimed(()),
        }
    }

    fn mark_as_transfer_target<'db>(&'db self, zalsa: &'db Zalsa, key: Id) -> Option<SyncOwner> {
        let slot = self.memo_slot(zalsa, key).ok()?;
        self.sync_table
            .mark_as_transfer_target(key, slot.claim_cell())
    }

    #[cfg(feature = "persistence")]
    fn take_erased(
        &self,
        guard: &mut crate::table::column::SlotGuardMut<'_>,
    ) -> Option<Box<dyn crate::table::memo::Memo>> {
        self.column
            .take(guard)
            .map(|memo| memo as Box<dyn crate::table::memo::Memo>)
    }

    #[cfg(feature = "persistence")]
    fn record_replaced_memos(&self, access: crate::zalsa::OwnReclamation<'_, '_>, on: bool) {
        if on {
            self.deleted_entries.erased().start_recording();
        } else {
            // What was kept is freed now.
            self.deleted_entries
                .stop_recording(|memo| memo.release_exclusive(access.access()));
        }
        self.layers
            .recording
            .store(on, std::sync::atomic::Ordering::Release);
    }

    #[cfg(feature = "persistence")]
    fn layer_slots(
        &self,
        access: crate::zalsa::OwnReclamation<'_, '_>,
        created: &crate::hash::FxHashSet<Id>,
        emptied: Vec<Id>,
    ) -> (Option<crate::zalsa::OwnedSlots>, Vec<Id>) {
        self.layers
            .recording
            .store(false, std::sync::atomic::Ordering::Release);
        let mut slots = layer_slots::MemoSlots::new(
            self.index.erase(),
            self.kept_inbox.clone(),
            self.column.clone(),
        );
        // What the memos were before the flip, for a key that had one then: the first memo replaced for a key is the one that was there before,
        // and the later ones are the flipped state's own steps. A key that got its memo during the flip had none.
        let mut seen = rustc_hash::FxHashSet::default();
        for (id, kept) in self.deleted_entries.take_recorded() {
            let boxed = kept
                .try_reclaim_exclusive(access.access())
                .unwrap_or_else(|owner| {
                    // Ingredient identity was validated before taking the log. A
                    // foreign owner means an internal ownership invariant failed;
                    // retain its allocation rather than invalidate foreign readers.
                    std::mem::forget(owner);
                    panic!("recorded memo belongs to another storage");
                });
            if seen.insert(id) && !created.contains(&id) {
                slots.put(id, Some(boxed));
            }
        }
        for id in emptied {
            slots.put(id, None);
        }
        let (put_back, stale) = self.take_replaced_struct_makers(access);
        for (id, boxed) in put_back {
            if !created.contains(&id) {
                slots.put(id, Some(boxed));
            }
        }
        (Some(Box::new(slots)), stale)
    }

    #[cfg(feature = "persistence")]
    fn empty_slots(
        &self,
        _access: crate::zalsa::OwnReclamation<'_, '_>,
        ids: Vec<Id>,
    ) -> crate::zalsa::OwnedSlots {
        let mut slots = layer_slots::MemoSlots::new(
            self.index.erase(),
            self.kept_inbox.clone(),
            self.column.clone(),
        );
        for id in ids {
            slots.put(id, None);
        }
        Box::new(slots)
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
        let memo = self.get_memo_from_table_for(zalsa, input)?;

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
    fn as_dependable(&self) -> Option<&dyn crate::ingredient::Dependable> {
        Some(self)
    }

    /// The memos in the slots are said by the struct that holds the slots. What is said here is what this query holds outside them: the memos a
    /// recorded layer took out of their slots to put back, and the results kept by what they read.
    #[cfg(feature = "persistence")]
    fn trace_values(
        &self,
        _inspection: crate::zalsa::IngredientInspection<'_>,
        tracer: &mut dyn crate::Tracer,
    ) {
        use crate::table::memo::Memo as _;
        self.deleted_entries.erased().trace_recorded(tracer);
        let kept = self
            .variants
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (_, memo) in kept
            .values()
            .flatten()
            .filter_map(|kept| kept.held.as_ref())
        {
            memo.as_ref().trace_value(tracer);
        }
    }

    #[cfg(feature = "persistence")]
    fn fingerprint(&self, db: crate::ingredient::OwnDatabase<'_>, input: Id) -> Option<u64> {
        let zalsa = db.storage();
        zalsa.memo_key_input(self.database_key_index(input))?;
        if !C::PERSIST {
            return None;
        }
        // Shared dependency sets are unordered: a query can be compared before
        // the interned argument edge that originally validated its memo slot.
        // Validate here so both capture and later variant matching are safe.
        if !crate::ingredient::LinkedZalsa::new(zalsa, zalsa.ingredient_index(input))
            .key_is_there(input)
        {
            return None;
        }
        // What is compared with may never have been asked for in this process, which is what sets a query up: set up here, if its view is registered, and told nothing of
        // if not.
        Ingredient::init_view_caster(self, zalsa);
        let view = self.view_caster.get()?.try_downcast(db.database())?;
        // An empty slot (a flip's result that the swap took out) is filled from what was kept for it, if that matches: what a result read is the same whether or not
        // something else has asked for it first.
        self.give_back_into_empty_slot(view, zalsa, input);
        // Up to date first: verified, or run. Not fetched as a reader would fetch it: the one comparing holds its claim, and a fetch that runs a query which reads it
        // back is a cycle. A slot that is still empty has nothing to run from and is taken as changed.
        self.maybe_changed_after(view, input, zalsa.current_revision());
        let memo = self.get_memo_from_table_for(zalsa, input)?;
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
        self.index.erase()
    }

    fn maybe_changed_after(
        &self,
        at: crate::key::Resident<'_>,
        input: Id,
        revision: Revision,
    ) -> VerifyResult {
        let db = at.view(&self.view_caster);
        self.maybe_changed_after(db, input, revision)
    }

    fn as_function(&self) -> Option<FunctionIngredientRef<'_>> {
        Some(FunctionIngredientRef::new(self))
    }

    fn as_resettable_mut(&mut self) -> Option<&mut dyn crate::ingredient::Resettable> {
        Some(self)
    }

    #[cfg(feature = "persistence")]
    fn touch_memos(&self) {
        self.touched.touch();
    }

    #[cfg(feature = "persistence")]
    fn invalidate_memo(&self, access: crate::zalsa::MemoMutation<'_>) {
        access.with_memo(self, |memo| {
            memo.header.invalidate();
            self.touched.touch();
        });
    }

    fn debug_name(&self) -> &'static str {
        C::DEBUG_NAME
    }

    fn jar_kind(&self) -> JarKind {
        JarKind::TrackedFn
    }

    #[cfg(all(feature = "accumulator", feature = "persistence"))]
    fn accumulated_in<'db>(
        &'db self,
        db: crate::ingredient::OwnDatabase<'db>,
        key_index: Id,
    ) -> (
        Option<&'db crate::accumulator::accumulated_map::AccumulatedMap>,
        crate::accumulator::accumulated_map::InputAccumulatedValues,
    ) {
        let (zalsa, db) = (db.storage(), db.database());
        let view = self
            .view_caster_in(zalsa)
            .try_downcast(db)
            .expect("registered query view must match its owning database");
        self.accumulated_map(view, key_index)
    }

    #[cfg(feature = "accumulator")]
    fn accumulated<'db>(
        &'db self,
        db: crate::key::DbAndStorage<'db>,
        key_index: Id,
    ) -> (
        Option<&'db crate::accumulator::accumulated_map::AccumulatedMap>,
        crate::accumulator::accumulated_map::InputAccumulatedValues,
    ) {
        let db = db.view::<C::DbView>();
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
        inspection: crate::zalsa::IngredientInspection<'_>,
        inputs: Option<&FxHashSet<Id>>,
    ) -> u64 {
        let mut held = 0;
        for id in inspection.keys_matching(self.ingredient_index(), inputs) {
            if let Some(memo) = self.memo_at(inspection, id) {
                held += u64::from(memo.in_memory());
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
                    self.get_memo_from_table_for(zalsa, entry.key_index())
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
            let memo = self.get_memo_from_table_for(zalsa, entry.key_index());

            if memo.is_some_and(|memo| memo.should_serialize()) {
                return true;
            }
        }

        false
    }

    #[cfg(feature = "persistence")]
    fn serialize<'db>(
        &'db self,
        inspection: crate::zalsa::IngredientInspection<'db>,
        f: &mut dyn FnMut(&dyn erased_serde::Serialize),
    ) {
        f(&persistence::SerializeIngredient {
            inspection,
            ingredient: self,
            errors: None,
        })
    }

    #[cfg(feature = "persistence")]
    fn deserialize(
        &mut self,
        zalsa: crate::zalsa::Decoding<'_>,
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

impl<C> crate::ingredient::Dependable for IngredientImpl<C>
where
    C: Configuration,
{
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
}

impl<C> crate::ingredient::Resettable for IngredientImpl<C>
where
    C: Configuration,
{
    fn reset_for_new_revision(&mut self, table: &mut Table) {
        #[cfg(all(feature = "accumulator", feature = "persistence"))]
        if let Some(reads) = self.contribution_reads.get_mut() {
            reads.clear();
        }
        let (mut nominated, mut dropped, mut no_value, mut refused) = (0_u64, 0_u64, 0_u64, 0_u64);
        let column = &*self.column;
        self.eviction.for_each_evicted(|evict| {
            let (_, mut guard) = table.ingredient_and_guard_mut(evict);
            nominated += 1;
            match Self::evict_value_from_memo_for(column, &mut guard) {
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

    fn drain_kept(&self) {
        let taken = std::mem::take(
            &mut *self
                .kept_inbox
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        for (id, read, memo) in taken {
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
    fn keep_variants(
        &self,
        database: crate::ingredient::OwnDatabase<'_>,
        pass: &crate::variants::KeepPass,
    ) -> (u64, u64) {
        keep::keep_variants(self, database.database(), pass)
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
        let memo = self.get_memo_from_table_for(zalsa, input)?;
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
        inspection: crate::zalsa::IngredientInspection<'_>,
    ) -> Vec<Id> {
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
        inspection: crate::zalsa::IngredientInspection<'_>,
        batch: &mut crate::spill::SpillBatch<'_>,
        inputs: Option<&FxHashSet<Id>>,
    ) -> Result<(), crate::SpillWriteError> {
        self.touched.touch();
        {
            if !C::PERSIST {
                return Ok(());
            }
            let storage = inspection.storage().spill_storage();
            for id in inspection.keys_matching(self.ingredient_index(), inputs) {
                let key = self.database_key_index(id);
                if let Some(memo) = self.memo_at(inspection, id) {
                    memo.prepare_spill(key, storage, batch)?;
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
    fn verify_persisted_by_closure(&self, own: crate::ingredient::OwnDatabase<'_>) {
        let (zalsa, db) = (own.storage(), own.database());
        // Flattened value dependencies cannot update accumulator summaries. Use
        // native verification without running queries when accumulators are enabled.
        #[cfg(feature = "accumulator")]
        if zalsa.has_accumulators() {
            crate::tracing::diag!(DEBUG, target: "salsa::persistence", ingredient = C::DEBUG_NAME, strategy = "native_accumulators", "verification preserves the accumulator contributor graph");
            crate::function::maybe_changed_after::running_nothing(|| {
                crate::ingredient::PersistIngredient::verify_persisted(self, own, 0, 1);
            });
            return;
        }
        Ingredient::init_view_caster(self, zalsa);
        let Some(db) = crate::views::try_view::<C::DbView>(db) else {
            return;
        };
        persistence::verify_by_closure(self, crate::database::AsDynDatabase::as_dyn_database(db));
    }
    fn verify_persisted(&self, db: crate::ingredient::OwnDatabase<'_>, part: usize, parts: usize) {
        let (zalsa, db) = (db.storage(), db.database());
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
            let Some(memo) = self.get_memo_from_table_for(zalsa, entry.key_index()) else {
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
            if self
                .get_memo_from_table_for(zalsa, entry.key_index())
                .is_some_and(|memo| memo.should_serialize() && !memo.header.is_verified_at(current))
            {
                into.push(self.database_key_index(entry.key_index()));
            }
        }
    }
    fn verify_persisted_key(&self, db: crate::ingredient::OwnDatabase<'_>, input: Id) {
        let (zalsa, db) = (db.storage(), db.database());
        let Some(input_ingredient) = zalsa.memo_key_input(self.database_key_index(input)) else {
            return;
        };
        if !crate::ingredient::LinkedZalsa::new(zalsa, input_ingredient).prepare_memo_key(input) {
            return;
        }
        let Some(memo) = self.get_memo_from_table_for(zalsa, input) else {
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
            let memo = self.get_memo_from_table_for(zalsa, entry.key_index());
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
        inspection: crate::zalsa::IngredientInspection<'db>,
        errors: &'db crate::save::SaveContext,
        f: &mut dyn FnMut(&dyn erased_serde::Serialize),
    ) {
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
            || zalsa.cutoff_of(self.index.erase()).is_some()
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
                let Some(dependable) = ingredient.as_dependable() else {
                    debug_assert!(
                        false,
                        "an edge to {ingredient:?} that nothing can depend on"
                    );
                    continue;
                };
                dependable.flatten_cycle_head_dependencies(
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
        database_key_index: crate::cycle::FunctionKey,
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
mod save;
#[cfg(feature = "persistence")]
mod persistence {
    use super::{Configuration, IngredientImpl, Memo};
    use crate::Id;
    use crate::flatten::{EdgeFlattener, LeafSet, Runs};
    use crate::hash::FxHashMap;
    use crate::plumbing::SalsaStructInDb;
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

    pub(super) struct SerializeIngredient<'db, C>
    where
        C: Configuration,
    {
        pub inspection: crate::zalsa::IngredientInspection<'db>,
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
    pub(super) fn flat_of(
        zalsa: &Zalsa,
        reader: &crate::zalsa::MemoReader<'_>,
        header: &super::memo::MemoHeader,
        flattener: &mut EdgeFlattener,
    ) -> Flat {
        match header.origin() {
            QueryOriginRef::Derived(edges) => {
                let (sets, own, _) = flatten_memo(reader, edges, flattener, true);
                Flat::Derived(sets, own)
            }
            QueryOriginRef::DerivedUntracked(edges) => {
                let (sets, own, _) = flatten_memo(reader, edges, flattener, true);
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
        }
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

            // The memos that are saved, as the key each is saved under.
            let memo_of = |entry: &crate::key::DatabaseKeyIndex| {
                ingredient
                    .get_memo_from_table_for(zalsa, entry.key_index())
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
            for entry in <C::SalsaStruct<'_> as SalsaStructInDb>::entries(zalsa) {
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
            } = looking.finish().tabled(C::DEBUG_NAME);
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
                blobs,
                table.as_ref(),
                table_taken.as_ref(),
                appended.as_ref(),
            )?;
            let after_table = started.elapsed();
            // Second pass: each memo, with its origin as the sets are numbered, and for each run of
            // memos that is a chunk of the last state and as it was, the chunk and not the memos.
            // The rows the values of these memos may name parts as: the database's, which is saved after them.
            let rows = crate::rows::RowsIngredient::table_of(zalsa);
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
            let mut results: Vec<(Id, Vec<super::save::KeptRef<'_>>)> = kept
                .iter_mut()
                .map(|(&id, of_key)| {
                    let refs = of_key
                        .iter_mut()
                        .map(|result| super::save::KeptRef {
                            held: result.held.as_ref().map(|(read, memo)| {
                                (read, memo.as_ref() as &dyn super::save::VariantMemo)
                            }),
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

    impl<C: Configuration> super::save::VariantMemo for Memo<C> {
        fn encode(
            &self,
            zalsa: &Zalsa,
            errors: Option<&crate::save::SaveContext>,
            read: &crate::variants::Read,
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
                None,
            );
            #[cfg(feature = "accumulator")]
            let memo = memo.with_contributors(contributors);
            #[cfg(feature = "accumulator")]
            let memo = memo.with_contribution_snapshot(read.contribution_snapshot.clone());
            // Old variants use a two-element tuple. Append value guards
            // only for creators; revision stamps must not cross a restart.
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
    pub(super) fn kept_origin(
        zalsa: &Zalsa,
        header: &super::memo::MemoHeader,
        saved: crate::flatten::SavedSets,
    ) -> Option<PersistentQueryOrigin> {
        let (edges, untracked) = match header.origin() {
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
                let Some(dependable) = dependency.as_dependable() else {
                    // Nothing makes an edge to what a query cannot read: what cannot be flattened is not trusted.
                    debug_assert!(
                        false,
                        "an edge to {dependency:?} that nothing can depend on"
                    );
                    closure.trusted = false;
                    continue;
                };
                dependable.collect_minimum_serialized_edges(reader, edge, &mut own, flattener);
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
        flattener.owner = Some(ingredient.index.erase());
        // Whether each set has an edge that may have changed after a revision: found once for all
        // the memos that share the set.
        let mut unchanged: FxHashMap<(*const Runs, crate::Revision), bool> = FxHashMap::default();
        // And of the edges of the sets, which are in many.
        let mut known = crate::flatten::UnchangedSince::default();
        let (mut memos, mut by_closure) = (0u64, 0u64);
        let (mut walking, mut checking) = (std::time::Duration::ZERO, std::time::Duration::ZERO);
        for key in reader.keys(ingredient.index.erase()) {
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
                match SavedVariant::<C>::decode(saved) {
                    Ok(SavedVariant {
                        said,
                        memo,
                        output_fingerprints,
                    }) => {
                        let Some(read) = crate::function::keep::read_of_saved(
                            C::DEBUG_NAME,
                            self.database_key_index(id),
                            &memo.header,
                            said,
                            output_fingerprints,
                        ) else {
                            return false;
                        };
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

    /// What a kept result is saved as: what it read, its memo and, for one that made structs, the fingerprints of what it made. The third is not there in what was
    /// saved with only the first two.
    struct SavedVariant<C: Configuration> {
        said: Vec<(u32, u64, u64)>,
        memo: Memo<C>,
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

    impl<C: Configuration> SavedVariant<C> {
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
            let memo = Memo::deserialize(&mut de)?;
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
        C: Configuration,
    {
        pub zalsa: crate::zalsa::Decoding<'db>,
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

            let mut restoring = super::restore::Restoring::new(zalsa, blobs);
            let mut key = std::borrow::Cow::Borrowed("");
            while access.next_key_seed(IngredientKey(&mut key))?.is_some() {
                match restoring.entry(&ingredient.layers, &mut access, &key)? {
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
                        let memo: Memo<C> = crate::blob::next_value(&mut access, blobs)?;
                        let (ingredient_index, id) = super::restore::memo_key(&key)?;

                        #[cfg(feature = "accumulator")]
                        if let Some(snapshot) = memo.header.revisions.contribution_snapshot() {
                            snapshot
                                .validate_root(ingredient.database_key_index(id))
                                .map_err(crate::restore::dependency_error)?;
                        }

                        restoring
                            .zalsa()
                            .restore_memo(ingredient, ingredient_index, id, memo)
                            .map_err(crate::restore::state_error)?;
                    }
                }
            }
            ingredient.restored_sets = restoring.finish()?;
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
