//! Exclusive access to memo allocations, including those whose keys are idle this revision.
//!
//! This guard owns the storage borrow. Unlike revision read locks, it permits inspection without
//! keeping a key alive for a revision. Destructive operations need a mutable guard borrow, so a
//! reference obtained from the guard cannot overlap removal, replacement, or invalidation.

use crate::Id;
#[cfg(feature = "persistence")]
use crate::function::ErasedMemo;
#[cfg(feature = "persistence")]
use crate::function::MemoHeader;
#[cfg(feature = "persistence")]
use crate::table::memo::Memo;
#[cfg(feature = "persistence")]
use crate::{DatabaseKeyIndex, IngredientIndex, Revision};
#[cfg(feature = "persistence")]
use rustc_hash::FxHashMap;

use super::Zalsa;

/// What a layer holds of the memos of one query, for the keys it has a memo or an empty slot for.
///
/// It is made by the ingredient of the query, which knows the type of its memos and gives each entry the typed position of its slot, so
/// the set puts its memos back and says the handles they hold itself: nothing recovers a type from it, and there is no memo of another
/// query that it could be given.
#[cfg(feature = "persistence")]
pub(crate) trait MemoSlotSet: Send {
    /// The query whose memos these are.
    fn ingredient_index(&self) -> IngredientIndex;

    /// How many entries it has.
    fn len(&self) -> usize;

    /// Says every handle that the memos it holds hold.
    fn trace(&self, tracer: &mut dyn crate::Tracer);

    /// Puts each entry in its slot (an entry with no memo empties it), and keeps what was there in its place. An entry whose key is no
    /// longer a slot of a live struct is dropped.
    fn swap(&mut self, memos: &mut ExclusiveMemos<'_>);

    /// Takes the memos of the keys of `reads` out of the entries, to be kept as results of what the keys say they read; those keys are
    /// taken out of `reads`.
    fn divert_kept(&mut self, reads: &mut FxHashMap<Id, crate::variants::Read>);
}

/// A [`MemoSlotSet`], erased so that layers can hold those of every query.
#[cfg(feature = "persistence")]
pub(crate) type OwnedSlots = Box<dyn MemoSlotSet>;

/// What a layer holds of the fields of one ingredient's tracked structs, erased so that layers can hold those of every ingredient.
#[cfg(feature = "persistence")]
pub(crate) type OwnedFields = Box<dyn crate::ingredient::KeptFieldSet>;

/// A borrow of the database's memo storage that excludes query execution and storage mutation.
///
/// Constructed by [`Zalsa::exclusive_memos`]. No query-capable database reference or unchecked
/// table handle escapes this guard. Dropping it releases the exclusive borrow; it does not begin
/// a revision or change memo validity.
#[doc(hidden)]
pub struct ExclusiveMemos<'storage> {
    zalsa: &'storage mut Zalsa,
}

/// Proof that this storage cannot execute queries or replace slots during inspection.
///
/// Its private field ties the proof to one storage borrow. Inspectors return owned IDs rather
/// than borrowed fields, so enumeration does not need to keep interned keys alive this revision.
#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct MemoInspection<'storage> {
    zalsa: &'storage Zalsa,
}

/// The table of a storage, in which no slot is reused while this lives.
///
/// This is all that what reads a slot's id or generation without validating it needs: the guarantee is of the table, not of the whole
/// storage, so what holds the table and nothing else of the storage (a restore decoding one ingredient while it holds the rest in
/// pieces) can have one. Only [`MemoInspection::slots_stable`] makes one, and the field is private to this module.
#[doc(hidden)]
#[cfg(feature = "persistence")]
#[derive(Clone, Copy)]
pub struct SlotsStable<'table> {
    table: &'table crate::table::Table,
}

#[cfg(feature = "persistence")]
impl<'table> SlotsStable<'table> {
    /// The table, which the caller holds exclusively: nothing else can reuse a slot while that borrow lasts.
    #[inline]
    pub(crate) fn of_exclusive(table: &'table mut crate::table::Table) -> Self {
        Self { table }
    }

    /// The table, in which no slot is reused while `self` lives.
    #[inline]
    pub(crate) fn table(self) -> &'table crate::table::Table {
        self.table
    }
}

#[cfg(feature = "persistence")]
impl<'storage> MemoInspection<'storage> {
    /// The table of the inspected storage, as the guarantee that no slot of it is reused: the inspection excludes slot reuse, the only
    /// writer of a slot's id.
    #[inline]
    pub(crate) fn slots_stable(&self) -> SlotsStable<'storage> {
        SlotsStable {
            table: self.zalsa.table(),
        }
    }
}

/// A [`MemoInspection`] that was made for one ingredient of its storage, and is given to that ingredient only.
///
/// The ingredient methods that inspect (`serialize`, `trace_values`, ...) take this, not the inspection: they do not have to
/// check that they are of the storage that is inspected, because nothing but [`Inspected`] makes one, and it makes it
/// with the ingredient it holds. The ingredient is found in the storage (so it is its own), or checked once when it is
/// given from outside ([`MemoInspection::adopt`]).
#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct IngredientInspection<'db> {
    inspection: MemoInspection<'db>,
}

impl<'db> std::ops::Deref for IngredientInspection<'db> {
    type Target = MemoInspection<'db>;

    fn deref(&self) -> &MemoInspection<'db> {
        &self.inspection
    }
}

/// An ingredient of an inspected storage, with the inspection that was made for it: the only way to call what
/// inspects.
pub(crate) struct Inspected<'a> {
    ingredient: &'a dyn crate::ingredient::Ingredient,
    inspection: IngredientInspection<'a>,
}

impl<'a> Inspected<'a> {
    #[cfg(feature = "persistence")]
    #[inline]
    pub(crate) fn inspect_ids(&self) -> Vec<Id> {
        self.ingredient.inspect_ids(self.inspection)
    }

    #[cfg(feature = "persistence")]
    #[inline]
    pub(crate) fn inspect_slot_matches(&self, id: Id) -> bool {
        self.ingredient
            .inspect_slot_matches(self.inspection.slots_stable(), id)
    }

    #[cfg(feature = "persistence")]
    #[inline]
    pub(crate) fn validate_interned(&self, id: Id) -> bool {
        self.ingredient.validate_interned(self.inspection, id)
    }

    #[cfg(feature = "persistence")]
    #[inline]
    pub(crate) fn trace_values(&self, tracer: &mut dyn crate::Tracer) {
        self.ingredient.trace_values(self.inspection, tracer);
    }

    #[cfg(feature = "persistence")]
    #[inline]
    pub(crate) fn struct_fields_changed_after(&self, id: Id, revision: Revision) -> bool {
        self.ingredient
            .struct_fields_changed_after(self.inspection, id, revision)
    }

    #[cfg(feature = "persistence")]
    #[inline]
    pub(crate) fn values_in_memory(&self, inputs: Option<&crate::hash::FxHashSet<Id>>) -> u64 {
        self.ingredient.values_in_memory(self.inspection, inputs)
    }

    #[cfg(feature = "salsa_unstable")]
    #[inline]
    pub(crate) fn memory_usage(&self) -> Option<Vec<crate::database::SlotInfo>> {
        self.ingredient.memory_usage(self.inspection)
    }

    #[cfg(feature = "persistence")]
    #[inline]
    pub(crate) fn serialize(&self, f: &mut dyn FnMut(&dyn erased_serde::Serialize)) {
        self.ingredient.serialize(self.inspection, f);
    }

    #[cfg(feature = "persistence")]
    #[inline]
    pub(crate) fn serialize_with_errors(
        &self,
        errors: &'a crate::save::SaveContext,
        f: &mut dyn FnMut(&dyn erased_serde::Serialize),
    ) {
        self.ingredient
            .as_persist()
            .serialize_with_errors(self.inspection, errors, f);
    }

    #[cfg(feature = "persistence")]
    #[inline]
    pub(crate) fn spill_persisted(
        &self,
        batch: &mut crate::spill::SpillBatch<'_>,
        inputs: Option<&crate::hash::FxHashSet<Id>>,
    ) -> Result<(), crate::SpillWriteError> {
        self.ingredient
            .as_persist()
            .spill_persisted(self.inspection, batch, inputs)
    }

    #[cfg(all(feature = "persistence", feature = "accumulator"))]
    #[inline]
    pub(crate) fn restored_accumulator_replays(&self) -> Vec<Id> {
        self.ingredient
            .as_persist()
            .restored_accumulator_replays(self.inspection)
    }

    /// The query this ingredient is, if it is one.
    #[cfg(feature = "persistence")]
    #[inline]
    pub(crate) fn as_function(&self) -> Option<InspectedFunction<'a>> {
        Some(InspectedFunction {
            function: self.ingredient.as_function()?,
            inspection: self.inspection,
        })
    }

    /// The ingredient itself, for what does not inspect (its index, its name, its kind).
    #[inline]
    pub(crate) fn ingredient_ref(&self) -> &'a dyn crate::ingredient::Ingredient {
        self.ingredient
    }
}

/// A query of an inspected storage with the inspection made for it.
#[cfg(feature = "persistence")]
pub(crate) struct InspectedFunction<'a> {
    function: crate::function::FunctionIngredientRef<'a>,
    inspection: IngredientInspection<'a>,
}

#[cfg(feature = "persistence")]
impl<'a> InspectedFunction<'a> {
    pub(crate) fn inspected_memo(&self, input: Id) -> Option<ErasedMemo<'a>> {
        self.function.inspected_memo(self.inspection, input)
    }
}

/// A mutable borrow of the exclusive guard, permitting reclamation of allocations
/// whose published references cannot remain live. Unlike inspection, constructing
/// this proof excludes every memo reference borrowed from the guard itself.
#[cfg(feature = "persistence")]
pub(crate) struct MemoReclamation<'guard> {
    zalsa: &'guard Zalsa,
}

/// A reclamation of the storage the ingredient it is given to was found in: only [`ReclaimingFunction`] makes one.
#[cfg(feature = "persistence")]
#[derive(Clone, Copy)]
pub(crate) struct OwnReclamation<'a, 'guard> {
    access: &'a MemoReclamation<'guard>,
}

#[cfg(feature = "persistence")]
impl<'a, 'guard> OwnReclamation<'a, 'guard> {
    pub(crate) fn access(self) -> &'a MemoReclamation<'guard> {
        self.access
    }
}

/// A function ingredient with the reclamation of the storage it is found in.
#[cfg(feature = "persistence")]
pub(crate) struct ReclaimingFunction<'a, 'guard> {
    function: crate::function::FunctionIngredientRef<'a>,
    access: OwnReclamation<'a, 'guard>,
}

#[cfg(feature = "persistence")]
impl ReclaimingFunction<'_, '_> {
    pub(crate) fn record_replaced_memos(&self, on: bool) {
        self.function.record_replaced_memos(self.access, on);
    }

    /// The memos that a layer being recorded took out of their slots, and the empty slots it wants, as a set of the memos of the query: and
    /// the keys of the memos that made tracked structs and cannot be put back.
    pub(crate) fn layer_slots(
        &self,
        created: &crate::hash::FxHashSet<Id>,
        emptied: Vec<Id>,
    ) -> (Option<OwnedSlots>, Vec<Id>) {
        self.function.layer_slots(self.access, created, emptied)
    }

    /// A set of empty entries for the slots of `ids`, which swapping makes the set of what they held.
    pub(crate) fn empty_slots(&self, ids: Vec<Id>) -> OwnedSlots {
        self.function.empty_slots(self.access, ids)
    }
}

#[cfg(feature = "persistence")]
impl<'guard> MemoReclamation<'guard> {
    /// The reclamation of this storage as the own one of an ingredient that is in it, for a test of what that proves.
    #[cfg(test)]
    pub(crate) fn own_for_test(&self) -> OwnReclamation<'_, 'guard> {
        OwnReclamation { access: self }
    }

    /// The function at `index` of this storage, if it is one.
    pub(crate) fn function(
        &self,
        index: IngredientIndex,
    ) -> Option<ReclaimingFunction<'_, 'guard>> {
        Some(ReclaimingFunction {
            function: self.zalsa.lookup_ingredient(index).as_function()?,
            access: OwnReclamation { access: self },
        })
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn inspection(&self) -> MemoInspection<'_> {
        MemoInspection { zalsa: self.zalsa }
    }
}

/// Read access for dependency traversal. Snapshots borrow an exclusive inspection;
/// verification validates keys and uses ordinary revision-protected memo access.
#[cfg(feature = "persistence")]
#[doc(hidden)]
pub struct MemoReader<'db> {
    mode: MemoReadMode<'db>,
}

#[cfg(feature = "persistence")]
enum MemoReadMode<'db> {
    Snapshot(&'db MemoInspection<'db>),
    #[cfg(feature = "persistence")]
    Current(&'db dyn crate::Database),
}

#[cfg(feature = "persistence")]
impl<'db> MemoReader<'db> {
    #[cfg(feature = "persistence")]
    pub(crate) fn snapshot(inspection: &'db MemoInspection<'db>) -> Self {
        Self {
            mode: MemoReadMode::Snapshot(inspection),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn current(db: &'db dyn crate::Database) -> Self {
        Self {
            mode: MemoReadMode::Current(db),
        }
    }

    pub(crate) fn storage(&self) -> &'db Zalsa {
        match self.mode {
            MemoReadMode::Snapshot(inspection) => inspection.storage(),
            #[cfg(feature = "persistence")]
            MemoReadMode::Current(db) => db.zalsa(),
        }
    }

    pub(crate) fn get(&self, key: DatabaseKeyIndex) -> Option<ErasedMemo<'db>> {
        match self.mode {
            MemoReadMode::Snapshot(inspection) => inspection.get(key),
            #[cfg(feature = "persistence")]
            MemoReadMode::Current(db) => {
                let zalsa = db.zalsa();
                let function = zalsa
                    .lookup_ingredient(key.ingredient_index())
                    .as_function()?;
                let input = zalsa.memo_key_input(key)?;
                if !crate::ingredient::LinkedZalsa::new(zalsa, input)
                    .prepare_memo_key(key.key_index())
                {
                    return None;
                }
                // Ordinary access retains replaced allocations and locks the slot for this
                // revision. It is safe even when another reader computes a replacement.
                function.memo(zalsa, key.key_index())
            }
        }
    }

    /// As [`Self::get`], for the memo of `ingredient` at `id`: read as the `Memo<C>` that it is, which nothing has to say again, and
    /// without finding the ingredient by its index and asking it through its trait.
    pub(crate) fn get_of<C: crate::function::Configuration>(
        &self,
        ingredient: &'db crate::function::IngredientImpl<C>,
        id: Id,
    ) -> Option<&'db crate::function::Memo<C>> {
        match self.mode {
            MemoReadMode::Snapshot(inspection) => ingredient.memo_at(
                IngredientInspection {
                    inspection: *inspection,
                },
                id,
            ),
            MemoReadMode::Current(db) => {
                let zalsa = db.zalsa();
                let key = ingredient.database_key_index(id);
                let input = zalsa.memo_key_input(key)?;
                if !crate::ingredient::LinkedZalsa::new(zalsa, input).prepare_memo_key(id) {
                    return None;
                }
                ingredient.memo_of(zalsa, id)
            }
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn keys(&self, query: IngredientIndex) -> Vec<Id> {
        match self.mode {
            MemoReadMode::Snapshot(inspection) => inspection.keys(query),
            MemoReadMode::Current(db) => db
                .zalsa()
                .memo_ingredient_indices
                .iter()
                .enumerate()
                .filter(|(_, queries)| queries.contains(&query))
                .flat_map(|(input, _)| {
                    db.zalsa()
                        .lookup_ingredient(IngredientIndex::new(input as u32))
                        .as_persist()
                        .shared_memo_ids(db.zalsa())
                })
                .collect(),
        }
    }
}

impl<'storage> MemoInspection<'storage> {
    pub(crate) fn storage(&self) -> &'storage Zalsa {
        self.zalsa
    }

    /// The ingredient at `index`: found in this storage, so it is its own.
    #[cfg(feature = "persistence")]
    pub(crate) fn ingredient(&self, index: crate::IngredientIndex) -> Inspected<'storage> {
        self.inspected(self.zalsa.lookup_ingredient(index))
    }

    /// Every ingredient of this storage.
    pub(crate) fn ingredients(&self) -> impl Iterator<Item = Inspected<'storage>> + use<'storage> {
        let inspection = *self;
        self.zalsa
            .ingredients()
            .map(move |ingredient| inspection.inspected(ingredient))
    }

    /// `ingredient` must be one of this storage's: it comes from it, or was checked.
    fn inspected(
        &self,
        ingredient: &'storage dyn crate::ingredient::Ingredient,
    ) -> Inspected<'storage> {
        Inspected {
            ingredient,
            inspection: IngredientInspection { inspection: *self },
        }
    }

    /// The memory usage of each memo of the slot `slot`. The columns are this storage's own, those of the page of the slot.
    #[cfg(feature = "salsa_unstable")]
    pub(crate) fn memo_memory_usage(&self, slot: Id) -> Vec<crate::database::MemoInfo> {
        // The inspection keeps the storage exclusively borrowed, so no memo can be replaced or freed while it is measured.
        crate::table::Table::inspected_columns(self, slot)
            .memory_usage_of_slot(&crate::table::Table::inspected_guard(self, slot))
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn get(&self, key: DatabaseKeyIndex) -> Option<ErasedMemo<'storage>> {
        self.is_memo_slot(key).then_some(())?;
        let function = self.ingredient(key.ingredient_index()).as_function()?;
        function.inspected_memo(key.key_index())
    }

    /// Whether `key` is the slot of a struct that the query of `key` is of, which is a struct of the storage that is as `key` says.
    #[cfg(feature = "persistence")]
    pub(crate) fn is_memo_slot(&self, key: DatabaseKeyIndex) -> bool {
        let Some(_function) = self.ingredient(key.ingredient_index()).as_function() else {
            return false;
        };
        let input = self.zalsa.ingredient_index(key.key_index()).as_u32() as usize;
        let Some(queries) = self.zalsa.memo_ingredient_indices.get(input) else {
            return false;
        };
        queries.contains(&key.ingredient_index())
            && self
                .ingredient(IngredientIndex::new(input as u32))
                .inspect_slot_matches(key.key_index())
    }

    /// Validate an interned dependency as ordinary verification does, including keeping
    /// its live generation for this revision. Passive key enumeration does not do this.
    #[cfg(feature = "persistence")]
    pub(crate) fn validate_interned(&self, key: DatabaseKeyIndex) -> bool {
        self.ingredient(key.ingredient_index())
            .validate_interned(key.key_index())
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn certify_view(
        &self,
        key: DatabaseKeyIndex,
    ) -> Option<crate::function::CertifyView<'storage>> {
        Some(crate::function::CertifyView::new(
            self.get(key)?,
            self.zalsa,
        ))
    }

    /// Every memo of the query, with the id of its key: the slots the ids come from are the ones the memos are looked for in,
    /// so nothing is checked again that a key from `keys` followed by `get` would be.
    #[cfg(feature = "persistence")]
    pub(crate) fn for_each_memo(
        &self,
        query: IngredientIndex,
        mut each: impl FnMut(Id, ErasedMemo<'storage>),
    ) {
        let Some(function) = self.ingredient(query).as_function() else {
            return;
        };
        for (input, queries) in self.zalsa.memo_ingredient_indices.iter().enumerate() {
            if !queries.contains(&query) {
                continue;
            }
            let ingredient = self.ingredient(IngredientIndex::new(input as u32));
            for id in ingredient.inspect_ids() {
                if let Some(memo) = function.inspected_memo(id) {
                    each(id, memo);
                }
            }
        }
    }

    /// Every memo of the query, with its key, as a view for a certification.
    #[cfg(feature = "persistence")]
    pub(crate) fn for_each_certify_view(
        &self,
        query: IngredientIndex,
        mut each: impl FnMut(DatabaseKeyIndex, crate::function::CertifyView<'storage>),
    ) {
        self.for_each_memo(query, |id, memo| {
            each(
                DatabaseKeyIndex::new(query, id),
                crate::function::CertifyView::new(memo, self.zalsa),
            );
        });
    }

    /// Enumerate the registered input types, including each leaf of a supertype query.
    #[cfg(feature = "persistence")]
    pub(crate) fn keys(&self, query: IngredientIndex) -> Vec<Id> {
        let mut keys = Vec::new();
        for (input, queries) in self.zalsa.memo_ingredient_indices.iter().enumerate() {
            if queries.contains(&query) {
                keys.extend(
                    self.ingredient(IngredientIndex::new(input as u32))
                        .inspect_ids(),
                );
            }
        }
        keys
    }

    /// Select direct input IDs without enumerating slots when a filter is supplied.
    /// Consumers must check each selected key with `get` or a mutation capability.
    #[cfg(feature = "persistence")]
    pub(crate) fn keys_matching(
        &self,
        query: IngredientIndex,
        inputs: Option<&crate::hash::FxHashSet<Id>>,
    ) -> Vec<Id> {
        match inputs {
            Some(inputs) => inputs.iter().copied().collect(),
            None => self.keys(query),
        }
    }
}

/// A memo reference tied to an exclusive guard borrow, rather than to a revision read lock.
#[cfg(feature = "persistence")]
#[doc(hidden)]
pub struct ExclusiveMemo<'guard> {
    memo: ErasedMemo<'guard>,
}

/// A single mutation authorized by a mutable borrow of the exclusive guard.
/// No storage reference escapes: the callback receives only the checked memo and
/// the independent ownership index, so it cannot obtain an alias through storage.
#[cfg(feature = "persistence")]
#[doc(hidden)]
pub struct MemoMutation<'guard> {
    guard: crate::table::column::SlotGuardMut<'guard>,
    ingredient: &'guard dyn crate::ingredient::Ingredient,
    #[cfg(feature = "persistence")]
    owner_index: &'guard std::sync::Arc<crate::ownership::OwnerIndex>,
    #[cfg(feature = "persistence")]
    storage: u32,
    key: DatabaseKeyIndex,
}

/// What the ingredient of a [`MemoMutation`] is given to mutate the memo with: the same slot, and no ingredient. The ingredient that
/// receives it is the one the mutation was made for, because [`MemoMutation`]'s methods are the only way to make one and each
/// calls the ingredient it holds; so there is no ingredient to hand back and compare, as there was when the mutation was passed whole.
#[cfg(feature = "persistence")]
#[doc(hidden)]
pub struct OwnMemo<'guard> {
    guard: crate::table::column::SlotGuardMut<'guard>,
    owner_index: &'guard std::sync::Arc<crate::ownership::OwnerIndex>,
    storage: u32,
    key: DatabaseKeyIndex,
}

/// Exclusive access to the table of a storage, for the sets of fields that the storage's ingredients made to put back. It is made from the
/// exclusive borrow of the storage, so it is the table of no other database.
#[cfg(feature = "persistence")]
#[doc(hidden)]
pub struct TrackedFieldMutation<'guard> {
    table: &'guard mut crate::table::Table,
}

#[cfg(feature = "persistence")]
impl TrackedFieldMutation<'_> {
    pub(crate) fn table(&mut self) -> &mut crate::table::Table {
        self.table
    }
}

#[cfg(feature = "persistence")]
impl<'guard> MemoMutation<'guard> {
    /// Puts `memo` in the slot of the column, which is of type `M` as the column is, and gives back the memo that was there. `published`
    /// is called with the memo that is in the slot, and the one it displaced.
    pub(crate) fn replace<M: Memo, Sh: crate::table::column::Shape>(
        self,
        column: &crate::table::column::Column<M, Sh>,
        memo: Box<M>,
        published: impl FnOnce(
            &mut M,
            Option<&M>,
            &std::sync::Arc<crate::ownership::OwnerIndex>,
            DatabaseKeyIndex,
        ),
    ) -> Option<Box<M>> {
        let Self {
            mut guard,
            owner_index,
            key,
            ingredient,
            ..
        } = self;
        ingredient.touch_memos();
        let old = column.replace(&mut guard, memo);
        column.map(&mut guard, |memo| {
            published(memo, old.as_deref(), owner_index, key);
        });
        old
    }

    /// Takes the memo of the query of this mutation out of its slot, as what every memo is.
    pub(crate) fn take_erased(mut self) -> Option<Box<dyn Memo>> {
        self.ingredient.as_function()?.take_erased(&mut self.guard)
    }

    /// Takes the memo out of the slot of the column, which is of type `M` as the column is.
    pub(crate) fn take<M: Memo, Sh: crate::table::column::Shape>(
        mut self,
        column: &crate::table::column::Column<M, Sh>,
    ) -> Option<Box<M>> {
        column.take(&mut self.guard)
    }

    /// Calls `drop_value_in_memory` of the ingredient this mutation is of.
    pub(crate) fn drop_value_in_memory(self, include_persisted: bool) -> bool {
        let (ingredient, own) = self.split();
        ingredient.drop_value_in_memory(own, include_persisted)
    }

    /// Calls `invalidate_memo` of the ingredient this mutation is of.
    pub(crate) fn invalidate_memo(self) {
        let (ingredient, own) = self.split();
        ingredient.invalidate_memo(own);
    }

    /// Calls `retire_owned_value` of the ingredient this mutation is of.
    pub(crate) fn retire_owned_value(
        self,
        batch: Option<&mut crate::spill::SpillBatch<'_>>,
        report: &mut crate::OwnerRetirementReport,
    ) -> Result<(), crate::ownership::RetireError> {
        let (ingredient, own) = self.split();
        ingredient.retire_owned_value(own, batch, report)
    }

    /// Calls `commit_spill` of the ingredient this mutation is of.
    pub(crate) fn commit_spill(
        self,
        flushed: &mut crate::spill::FlushedSpills,
        counters: &crate::spill::SpillCounters,
    ) -> bool {
        let (ingredient, own) = self.split();
        ingredient.as_persist().commit_spill(own, flushed, counters)
    }

    /// The ingredient, and the slot for it to mutate: the only place that makes an [`OwnMemo`].
    fn split(self) -> (&'guard dyn crate::ingredient::Ingredient, OwnMemo<'guard>) {
        let Self {
            guard,
            ingredient,
            owner_index,
            storage,
            key,
        } = self;
        (
            ingredient,
            OwnMemo {
                guard,
                owner_index,
                storage,
                key,
            },
        )
    }
}

#[cfg(feature = "persistence")]
impl OwnMemo<'_> {
    pub(crate) fn key(&self) -> DatabaseKeyIndex {
        self.key
    }

    /// Runs `action` on the memo of the query `ingredient`, which is the ingredient that was handed this.
    pub(crate) fn with_memo<C: crate::function::Configuration, R>(
        self,
        ingredient: &crate::function::IngredientImpl<C>,
        action: impl FnOnce(&mut crate::function::Memo<C>) -> R,
    ) -> Option<R> {
        use crate::table::memo::HasColumn;
        let mut this = self;
        ingredient.column().map(&mut this.guard, action)
    }

    /// [`Self::with_memo`], with the spill storage the memo's value is spilled to.
    pub(crate) fn with_spilled_memo<C: crate::function::Configuration, R>(
        self,
        ingredient: &crate::function::IngredientImpl<C>,
        action: impl FnOnce(&mut crate::function::Memo<C>, u32) -> R,
    ) -> Option<R> {
        let storage = self.storage;
        self.with_memo(ingredient, |memo| action(memo, storage))
    }

    /// [`Self::with_memo`], with the ownership index the memo's links are in.
    pub(crate) fn with_owned_memo<C: crate::function::Configuration, R>(
        self,
        ingredient: &crate::function::IngredientImpl<C>,
        action: impl FnOnce(&mut crate::function::Memo<C>, &crate::ownership::OwnerIndex, u32) -> R,
    ) -> Option<R> {
        use crate::table::memo::HasColumn;
        let Self {
            mut guard,
            owner_index,
            storage,
            ..
        } = self;
        ingredient
            .column()
            .map(&mut guard, |memo| action(memo, owner_index, storage))
    }
}

#[cfg(feature = "persistence")]
/// Holds the exclusive guard through preparation, flushing, and payload release.
/// Prepared batches and flush tokens never escape this transaction, so neither
/// another storage nor a later memo allocation can consume them.
pub(crate) struct SpillTransaction<'guard, 'storage, 'store> {
    memos: &'guard mut ExclusiveMemos<'storage>,
    batch: Option<crate::spill::SpillBatch<'store>>,
    failure: Option<crate::SpillWriteError>,
}

#[cfg(feature = "persistence")]
pub(crate) struct SpillCommit {
    pub(crate) released: usize,
    pub(crate) report: crate::SpillReport,
}

#[cfg(feature = "persistence")]
impl SpillTransaction<'_, '_, '_> {
    pub(crate) fn prepare_all(&mut self, inputs: Option<&crate::hash::FxHashSet<Id>>) {
        let Some(batch) = self.batch.as_mut() else {
            return;
        };
        let inspection = self.memos.inspection();
        for ingredient in inspection.ingredients() {
            if let Err(error) = ingredient.spill_persisted(batch, inputs) {
                self.failure.get_or_insert(error);
                break;
            }
        }
    }

    pub(crate) fn retire(
        &mut self,
        key: DatabaseKeyIndex,
        report: &mut crate::OwnerRetirementReport,
    ) {
        let Some(access) = self.memos.mutation(key) else {
            return;
        };
        if let Err(error) = access.retire_owned_value(self.batch.as_mut(), report) {
            self.failure.get_or_insert(error);
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.batch.as_ref().map_or(0, crate::spill::SpillBatch::len)
    }

    pub(crate) fn finish(self) -> Result<SpillCommit, crate::SpillWriteError> {
        if let Some(error) = self.failure {
            return Err(error);
        }
        let counters = crate::spill::SpillCounters::default();
        let mut released = 0;
        if let Some(batch) = self.batch {
            let mut flushed = batch.flush()?;
            let keys: Vec<_> = flushed.keys().collect();
            for key in keys {
                let Some(access) = self.memos.mutation(key) else {
                    continue;
                };
                if access.commit_spill(&mut flushed, &counters) {
                    released += 1;
                }
            }
        }
        Ok(SpillCommit {
            released,
            report: counters.report(),
        })
    }
}

#[cfg(feature = "persistence")]
impl ExclusiveMemo<'_> {
    /// Whether this memo has been verified at `revision` and has not been explicitly invalidated.
    pub fn is_verified_at(&self, revision: Revision) -> bool {
        self.memo.header().is_verified_at(revision)
    }

    /// Tracked output identities, retained even when the memo needs replay or has no value in RAM.
    pub fn tracked_output_ids(&self) -> impl Iterator<Item = Id> + '_ {
        self.memo.header().tracked_output_ids()
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn header(&self) -> &MemoHeader {
        self.memo.header()
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn has_current_value(&self, revision: Revision) -> bool {
        self.memo.has_current_value(revision)
    }
}

impl<'storage> ExclusiveMemos<'storage> {
    #[cfg(feature = "persistence")]
    pub(crate) fn reclamation(&mut self) -> MemoReclamation<'_> {
        MemoReclamation { zalsa: self.zalsa }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn exchange_fields(&mut self, entries: &mut OwnedFields) {
        entries.exchange(TrackedFieldMutation {
            table: self.zalsa.store.runtime.table_mut(),
        });
    }

    pub(super) fn new(zalsa: &'storage mut Zalsa) -> Self {
        Self { zalsa }
    }

    pub(crate) fn inspection(&self) -> MemoInspection<'_> {
        MemoInspection { zalsa: self.zalsa }
    }

    #[cfg(feature = "persistence")]
    pub(super) fn count_values_in_memory(
        &self,
        query: IngredientIndex,
        inputs: Option<&crate::hash::FxHashSet<Id>>,
    ) -> u64 {
        self.inspection().ingredient(query).values_in_memory(inputs)
    }

    #[cfg(feature = "persistence")]
    pub(super) fn trace_handles(&self, tracer: &mut dyn crate::Tracer) {
        let inspection = self.inspection();
        for ingredient in inspection.ingredients() {
            ingredient.trace_values(tracer);
        }
        // The layers that are held outside the storage can be put back, so what they hold is as much in use as what is in the slots. One that
        // was dropped since is not upgraded, and holds nothing.
        for layer in self
            .zalsa
            .held_layers
            .iter()
            .filter_map(std::sync::Weak::upgrade)
        {
            let layer = layer
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            // Each says its own handles: there is no type to ask for, and no ingredient to find, that a held memo could be left out for.
            for slots in &layer.entries {
                slots.trace(tracer);
            }
            for fields in &layer.fields {
                fields.trace_fields(tracer);
            }
        }
    }

    #[cfg(feature = "persistence")]
    pub(super) fn drop_values_in_memory(
        &mut self,
        query: IngredientIndex,
        include_persisted: bool,
        inputs: Option<&crate::hash::FxHashSet<Id>>,
    ) -> u64 {
        if !include_persisted && self.zalsa.lookup_ingredient(query).is_persistable() {
            return 0;
        }
        let keys = self.inspection().keys_matching(query, inputs);
        let mut held = 0;
        for id in keys {
            let Some(access) = self.mutation(DatabaseKeyIndex::new(query, id)) else {
                continue;
            };
            held += u64::from(access.drop_value_in_memory(include_persisted));
        }
        held
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn mutation(&mut self, key: DatabaseKeyIndex) -> Option<MemoMutation<'_>> {
        if !self.is_memo_slot(key) {
            return None;
        }
        #[cfg(feature = "persistence")]
        let storage = self.zalsa.spill_storage();
        // Split the storage into independent borrows. The table's safe mutation
        // API supplies the only mutable memo reference; no raw pointer is needed.
        let Zalsa {
            store:
                super::Store {
                    runtime,
                    ingredients_vec,
                    #[cfg(feature = "persistence")]
                    owner_index,
                    ..
                },
            ..
        } = &mut *self.zalsa;
        let ingredient = &*ingredients_vec[key.ingredient_index().as_u32() as usize];
        let (_, guard) = runtime
            .table_mut()
            .ingredient_and_guard_mut(key.key_index());
        Some(MemoMutation {
            guard,
            ingredient,
            #[cfg(feature = "persistence")]
            owner_index,
            #[cfg(feature = "persistence")]
            storage,
            key,
        })
    }

    #[cfg(all(feature = "persistence", feature = "accumulator"))]
    pub(crate) fn finish_restoring_accumulators(&mut self, query: IngredientIndex) {
        let ids = self
            .inspection()
            .ingredient(query)
            .restored_accumulator_replays();
        self.invalidate(query, &ids);
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn spills<'guard, 'store>(
        &'guard mut self,
        store: Option<&'store dyn crate::SpillStore>,
        ignore_encode_errors: bool,
    ) -> SpillTransaction<'guard, 'storage, 'store> {
        SpillTransaction {
            memos: self,
            batch: store.map(|store| crate::spill::SpillBatch::new(store, ignore_encode_errors)),
            failure: None,
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn into_inspection(self) -> MemoInspection<'storage> {
        MemoInspection { zalsa: self.zalsa }
    }

    /// Inspect a memo without locking its key for a revision, decoding its value, or running a query.
    /// Non-query ingredients, stale generations, and query/input type mismatches have no memo.
    /// IDs must originate in this database, as for all Salsa handles.
    ///
    /// A memo cannot outlive its guard:
    ///
    /// ```compile_fail,E0515
    /// use salsa::plumbing::{DatabaseKeyIndex, ExclusiveMemo, Zalsa};
    /// fn escape(storage: &mut Zalsa, key: DatabaseKeyIndex) -> ExclusiveMemo<'_> {
    ///     storage.exclusive_memos().get(key).unwrap()
    /// }
    /// ```
    ///
    /// Storage cannot be changed while a memo reference is in use:
    ///
    /// ```compile_fail,E0499
    /// use salsa::plumbing::{DatabaseKeyIndex, Zalsa};
    /// fn overlap(storage: &mut Zalsa, key: DatabaseKeyIndex) {
    ///     let guard = storage.exclusive_memos();
    ///     let memo = guard.get(key).unwrap();
    ///     let revision = storage.new_revision();
    ///     assert!(memo.is_verified_at(revision));
    /// }
    /// ```
    #[cfg(feature = "persistence")]
    pub fn get(&self, key: DatabaseKeyIndex) -> Option<ExclusiveMemo<'_>> {
        let inspection = self.inspection();
        let memo = inspection.get(key)?;
        Some(ExclusiveMemo { memo })
    }

    #[cfg(feature = "persistence")]
    pub(super) fn functions(&self) -> Vec<(IngredientIndex, &'static str)> {
        self.zalsa
            .ingredients()
            .filter(|ingredient| ingredient.as_function().is_some())
            .map(|ingredient| (ingredient.ingredient_index(), ingredient.debug_name()))
            .collect()
    }

    #[cfg(feature = "persistence")]
    pub(super) fn functions_for_input(&self, index: usize) -> Vec<IngredientIndex> {
        self.zalsa
            .memo_ingredient_indices
            .get(index)
            .cloned()
            .unwrap_or_default()
    }

    #[cfg(feature = "persistence")]
    pub(super) fn ingredient_index(&self, id: Id) -> IngredientIndex {
        self.zalsa.ingredient_index(id)
    }

    #[cfg(feature = "persistence")]
    pub(super) fn debug_name(&self, index: IngredientIndex) -> &'static str {
        self.zalsa.lookup_ingredient(index).debug_name()
    }

    #[cfg(feature = "persistence")]
    pub(super) fn current_revision(&self) -> Revision {
        self.zalsa.current_revision()
    }

    #[cfg(feature = "persistence")]
    pub(super) fn is_memo_slot(&self, key: DatabaseKeyIndex) -> bool {
        self.inspection().is_memo_slot(key)
    }

    #[cfg(feature = "persistence")]
    pub(super) fn keys(&self, index: IngredientIndex) -> Vec<Id> {
        // The unique storage borrow constructs the proof; no ambient thread state is involved.
        MemoInspection { zalsa: self.zalsa }
            .keys(index)
            .into_iter()
            .filter(|&id| self.get(DatabaseKeyIndex::new(index, id)).is_some())
            .collect()
    }

    #[cfg(feature = "persistence")]
    pub(super) fn record_replaced(&mut self, index: IngredientIndex, on: bool) {
        if let Some(function) = self.reclamation().function(index) {
            function.record_replaced_memos(on);
        }
    }

    /// See [`ReclaimingFunction::layer_slots`].
    #[cfg(feature = "persistence")]
    pub(super) fn layer_slots(
        &mut self,
        index: IngredientIndex,
        created: &crate::hash::FxHashSet<Id>,
        emptied: Vec<Id>,
    ) -> (Option<OwnedSlots>, Vec<Id>) {
        let access = self.reclamation();
        let Some(function) = access.function(index) else {
            return (None, Vec::new());
        };
        function.layer_slots(created, emptied)
    }

    /// See [`ReclaimingFunction::empty_slots`].
    #[cfg(feature = "persistence")]
    pub(super) fn empty_slots(
        &mut self,
        index: IngredientIndex,
        ids: Vec<Id>,
    ) -> Option<OwnedSlots> {
        let access = self.reclamation();
        Some(access.function(index)?.empty_slots(ids))
    }

    #[cfg(feature = "persistence")]
    pub(super) fn take_created(&mut self, index: IngredientIndex) -> Vec<Id> {
        self.zalsa
            .lookup_ingredient(index)
            .as_function()
            .map(|function| function.take_created_memo_keys())
            .unwrap_or_default()
    }

    #[cfg(feature = "persistence")]
    pub(super) fn made_structs_changed_after(
        &self,
        index: IngredientIndex,
        id: Id,
        revision: Revision,
    ) -> bool {
        let inspection = self.inspection();
        self.get(DatabaseKeyIndex::new(index, id))
            .is_some_and(|memo| {
                memo.header().tracked_outputs().any(|(index, id)| {
                    inspection
                        .ingredient(index)
                        .struct_fields_changed_after(id, revision)
                })
            })
    }

    /// Require a maker to replay after restoring its fields. Retain the old value, dependencies,
    /// accumulated contributions and tracked identities to seed that replay. Invalidation does
    /// not remove outputs or advance a revision: the layer caller has already restored inputs.
    #[cfg(feature = "persistence")]
    pub(super) fn invalidate(&mut self, index: IngredientIndex, ids: &[Id]) {
        for &id in ids {
            if let Some(access) = self.mutation(DatabaseKeyIndex::new(index, id)) {
                access.invalidate_memo();
            }
        }
    }

    /// Transfer ownership out of a slot. This does not invalidate dependents or delete outputs;
    /// the caller chooses the lifecycle policy (a layer swap or forgetting in a new revision).
    #[cfg(feature = "persistence")]
    pub(super) fn take(&mut self, key: DatabaseKeyIndex) -> Option<Box<dyn Memo>> {
        self.mutation(key)?.take_erased()
    }

    /// Whether the memo at `root` read, directly or through the memos it read, something that changed after
    /// `revision`: an input written after it, or a memo whose value is not what it was. A memo whose value has not
    /// changed since is not walked into, whatever it read (it was verified and found the same), and one that is not
    /// there to be looked at, or has an untracked read, is taken to have read a change.
    ///
    /// The walk uses the memos' own records and executes nothing. `known` holds the answers for the memos already
    /// walked, which the dependencies of many memos share.
    #[cfg(feature = "persistence")]
    pub(super) fn depends_on_a_change_after(
        &self,
        root: DatabaseKeyIndex,
        revision: Revision,
        known: &mut FxHashMap<DatabaseKeyIndex, bool>,
    ) -> bool {
        use crate::zalsa_local::{QueryEdgeKind, QueryOriginRef};
        enum Look {
            Answer(bool),
            Reads(Vec<DatabaseKeyIndex>),
        }
        struct Frame {
            key: DatabaseKeyIndex,
            reads: Vec<DatabaseKeyIndex>,
            next: usize,
            found: bool,
        }
        let look = |key: DatabaseKeyIndex| -> Look {
            let ingredient = self.zalsa.lookup_ingredient(key.ingredient_index());
            // An input's or a tracked struct's field changed when its record says it did; what else is not a query
            // (an interned value) is never written.
            let Some(_) = ingredient.as_function() else {
                return Look::Answer(
                    ingredient
                        .field_changed_at(self.zalsa, key.key_index())
                        .is_some_and(|changed| changed > revision),
                );
            };
            let Some(memo) = self.get(key) else {
                return Look::Answer(true);
            };
            if memo.header().closure().changed <= revision {
                return Look::Answer(false);
            }
            match memo.header().origin() {
                QueryOriginRef::Derived(edges) => {
                    let mut reads = Vec::new();
                    for edge in edges.iter() {
                        if let Some(id) = edge.restored_set() {
                            for member in crate::flatten::shared_set(id).edges() {
                                if member.kind() == QueryEdgeKind::Input && !member.is_watermark() {
                                    reads.push(member.key());
                                }
                            }
                        } else if edge.kind() == QueryEdgeKind::Input && !edge.is_watermark() {
                            reads.push(edge.key());
                        }
                    }
                    Look::Reads(reads)
                }
                // An input field written after `revision`, a value assigned by another query, or an untracked read.
                _ => Look::Answer(true),
            }
        };
        // Look at `key`: its answer if it is known at once, and otherwise a frame for it, which makes the answer
        // one that is open (a cycle that comes back to it reads nothing that changed).
        let enter = |key: DatabaseKeyIndex,
                     stack: &mut Vec<Frame>,
                     known: &mut FxHashMap<DatabaseKeyIndex, bool>|
         -> Option<bool> {
            if let Some(found) = known.get(&key) {
                return Some(*found);
            }
            match look(key) {
                Look::Answer(found) => {
                    known.insert(key, found);
                    Some(found)
                }
                Look::Reads(reads) => {
                    known.insert(key, false);
                    stack.push(Frame {
                        key,
                        reads,
                        next: 0,
                        found: false,
                    });
                    None
                }
            }
        };
        let mut stack: Vec<Frame> = Vec::new();
        if let Some(found) = enter(root, &mut stack, known) {
            return found;
        }
        loop {
            if let Some(done) = stack.pop_if(|frame| frame.found || frame.next >= frame.reads.len())
            {
                known.insert(done.key, done.found);
                match stack.last_mut() {
                    None => return done.found,
                    Some(parent) => parent.found |= done.found,
                }
                continue;
            }
            let Some(frame) = stack.last_mut() else {
                return false;
            };
            let read = frame.reads[frame.next];
            frame.next += 1;
            if let Some(found) = enter(read, &mut stack, known)
                && let Some(parent) = stack.last_mut()
            {
                parent.found |= found;
            }
        }
    }
}

#[cfg(all(
    test,
    feature = "macros",
    feature = "inventory",
    feature = "persistence",
    not(shuttle)
))]
mod field_inspection_tests {
    use crate as salsa;
    use crate::id::AsId;
    use crate::zalsa::ZalsaDatabase;
    use crate::{Database, Setter};

    #[salsa::input]
    struct Setting {
        value: u32,
    }

    #[salsa::tracked]
    struct Output<'db> {
        #[tracked]
        value: u32,
    }

    #[salsa::tracked]
    fn make(db: &dyn Database, setting: Setting) -> Output<'_> {
        Output::new(db, *setting.value(db))
    }

    #[salsa::tracked(returns(ref))]
    fn payload(db: &dyn Database, setting: Setting) -> String {
        setting.value(db).to_string()
    }

    #[test]
    fn field_inspection_checks_changes_and_rejects_invalid_slot_identities() {
        let mut db = crate::DatabaseImpl::default();
        let setting = Setting::new(&db, 10);
        let id = make(&db, setting).as_id();
        let index = db.zalsa().ingredient_index(id);
        let before = db.zalsa().current_revision();
        {
            let memos = db.zalsa_mut_for_inspection().exclusive_memos();
            let inspection = memos.inspection();
            let ingredient = inspection.ingredient(index);
            assert!(!ingredient.struct_fields_changed_after(id, before));
            assert!(ingredient.struct_fields_changed_after(id.next_generation().unwrap(), before,));
            assert!(ingredient.struct_fields_changed_after(setting.as_id(), before));
            let missing = crate::Id::from_bits(u64::from(u32::MAX));
            assert!(ingredient.struct_fields_changed_after(missing, before));
        }
        setting.set_value(&mut db).to(20);
        assert_eq!(make(&db, setting).as_id(), id);
        let memos = db.zalsa_mut_for_inspection().exclusive_memos();
        let inspection = memos.inspection();
        let ingredient = inspection.ingredient(index);
        assert!(ingredient.struct_fields_changed_after(id, before));
        assert!(
            !ingredient.struct_fields_changed_after(id, inspection.storage().current_revision(),)
        );
    }

    /// While one ingredient is held for decoding, an index still finds the ingredient that has it: the registry does not move, the
    /// held index is the one `match` arm, and every other index finds its own.
    ///
    /// The repro of bachata step 1 (`docs/planning/bachata.md`): when decoding took the ingredient out of the vector, every later one was
    /// found one position early, and a lookup of such an index gave its neighbour without a panic.
    #[test]
    #[cfg(feature = "persistence")]
    fn an_index_finds_its_own_ingredient_while_another_is_held() {
        use crate::registry::Pick;

        let mut db = crate::DatabaseImpl::default();
        let setting = Setting::new(&db, 10);
        make(&db, setting);
        let index = db.zalsa().ingredient_index(setting.as_id());
        let storage = db.zalsa_mut_for_inspection();
        let count = storage.ingredients().count();
        assert!(
            index.as_u32() as usize + 1 < count,
            "an ingredient is registered after the setting's"
        );
        let (mut lease, others) = storage.store.ingredients_vec.split(index);
        assert_eq!(lease.ingredient().ingredient_index(), index);
        assert!(matches!(others.classify(index), Pick::Held(_)));
        for raw in (0..count as u32).filter(|raw| *raw != index.as_u32()) {
            let at = crate::IngredientIndex::new(raw);
            let Pick::Other(other) = others.classify(at) else {
                panic!("{at:?} is not the held index");
            };
            let found = others.try_get(other).expect("an index of the registry");
            assert_eq!(found.ingredient_index(), at);
        }
        let past = crate::IngredientIndex::new(count as u32);
        let Pick::Other(past) = others.classify(past) else {
            panic!("an index past the last is not the held one");
        };
        assert!(others.try_get(past).is_none());
    }

    /// An ingredient is one of the storage that holds it: its own are accepted, one of another storage is rejected.
    #[test]
    #[cfg(feature = "persistence")]
    fn the_registry_accepts_its_own_ingredients_and_rejects_a_foreign_one() {
        let mut db = crate::DatabaseImpl::default();
        let setting = Setting::new(&db, 10);
        make(&db, setting);
        let other = crate::DatabaseImpl::default();
        let other_setting = Setting::new(&other, 20);
        make(&other, other_setting);
        let foreign = Output::ingredient(&other);

        let storage = db.zalsa_mut_for_inspection();
        for ingredient in &*storage.store.ingredients_vec {
            storage.assert_ingredient(&**ingredient);
        }
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                storage.assert_ingredient(foreign as &dyn crate::ingredient::Ingredient);
            }))
            .is_err()
        );
    }
}
