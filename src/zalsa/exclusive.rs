//! Exclusive access to memo allocations, including those whose keys are idle this revision.
//!
//! This guard owns the storage borrow. Unlike revision read locks, it permits inspection without
//! keeping a key alive for a revision. Destructive operations need a mutable guard borrow, so a
//! reference obtained from the guard cannot overlap removal, replacement, or invalidation.

use crate::Database;
use crate::Id;
#[cfg(feature = "persistence")]
use crate::function::MemoHeader;
#[cfg(feature = "persistence")]
use crate::function::MemoRef;
#[cfg(feature = "persistence")]
use crate::ingredient::Ingredient;
#[cfg(feature = "persistence")]
use crate::storage_layout::HasJars;
#[cfg(feature = "persistence")]
use crate::table::memo::Memo;
#[cfg(feature = "persistence")]
use crate::{DatabaseKeyIndex, IngredientIndex, Revision};
#[cfg(feature = "persistence")]
use rustc_hash::FxHashMap;

use super::Zalsa;

/// What a layer holds of the memos of the queries of a database, in the shape of its jars: the sets that each query made, each of the type of
/// its memos.
///
/// A set is made by the ingredient of its query, which knows the type of its memos and gives each entry the typed position of its slot, so
/// the set puts its memos back and says the handles they hold itself: nothing recovers a type from it, and there is no memo of another
/// query that it could be given. The layer holds the sets as a nest of them that has the shape of the jars, and no set is erased.
#[cfg(feature = "persistence")]
pub trait MemoSlotSet<Db>: Send {
    /// How many entries it has.
    fn len(&self) -> usize;

    /// Puts each entry in its slot (an entry with no memo empties it), and keeps what was there in its place. An entry whose key is no
    /// longer a slot of a live struct is dropped.
    fn swap(&mut self, memos: &mut ExclusiveMemos<'_, Db>)
    where
        Db: Database;

    /// Takes the memos of the keys of `reads` out of the entries of the query `index`, to be kept as results of what the keys say they read;
    /// those keys are taken out of `reads`.
    fn divert_kept(
        &mut self,
        index: IngredientIndex<crate::zalsa::Function>,
        reads: &mut FxHashMap<Id, crate::variants::Read<Db>>,
    ) where
        Db: Database;
}

/// What an ingredient that is not a query holds of memos.
#[cfg(feature = "persistence")]
impl<Db> MemoSlotSet<Db> for () {
    fn len(&self) -> usize {
        0
    }

    fn swap(&mut self, _memos: &mut ExclusiveMemos<'_, Db>)
    where
        Db: Database,
    {
    }

    fn divert_kept(
        &mut self,
        _index: IngredientIndex<crate::zalsa::Function>,
        _reads: &mut FxHashMap<Id, crate::variants::Read<Db>>,
    ) where
        Db: Database,
    {
    }
}

/// The sets a query made, one after the other.
#[cfg(feature = "persistence")]
impl<Db, S: MemoSlotSet<Db>> MemoSlotSet<Db> for Vec<S> {
    fn len(&self) -> usize {
        self.iter().map(|set| set.len()).sum()
    }

    fn swap(&mut self, memos: &mut ExclusiveMemos<'_, Db>)
    where
        Db: Database,
    {
        for set in self {
            set.swap(memos);
        }
    }

    fn divert_kept(
        &mut self,
        index: IngredientIndex<crate::zalsa::Function>,
        reads: &mut FxHashMap<Id, crate::variants::Read<Db>>,
    ) where
        Db: Database,
    {
        for set in self {
            set.divert_kept(index, reads);
        }
    }
}

/// The sets of two parts of the layout, the first before the second.
#[cfg(feature = "persistence")]
impl<Db, A: MemoSlotSet<Db>, B: MemoSlotSet<Db>> MemoSlotSet<Db> for (A, B) {
    fn len(&self) -> usize {
        self.0.len() + self.1.len()
    }

    fn swap(&mut self, memos: &mut ExclusiveMemos<'_, Db>)
    where
        Db: Database,
    {
        self.0.swap(memos);
        self.1.swap(memos);
    }

    fn divert_kept(
        &mut self,
        index: IngredientIndex<crate::zalsa::Function>,
        reads: &mut FxHashMap<Id, crate::variants::Read<Db>>,
    ) where
        Db: Database,
    {
        self.0.divert_kept(index, reads);
        self.1.divert_kept(index, reads);
    }
}

/// What a layer holds of the memos of the queries of the database.
#[cfg(feature = "persistence")]
pub(crate) type OwnedSlots<Db> =
    <<Db as crate::storage_layout::HasJars>::Jars as crate::storage_layout::Jars<Db>>::Slots;

/// What a layer holds of the fields of the tracked structs of the database: a place for each ingredient that keeps some, in the shape of the
/// jars.
#[cfg(feature = "persistence")]
pub(crate) type OwnedFields<Db> =
    <<Db as crate::storage_layout::HasJars>::Jars as crate::storage_layout::Jars<Db>>::Kept;

/// A borrow of the database's memo storage that excludes query execution and storage mutation.
///
/// Constructed by [`Zalsa::exclusive_memos`]. No query-capable database reference or unchecked
/// table handle escapes this guard. Dropping it releases the exclusive borrow; it does not begin
/// a revision or change memo validity.
#[doc(hidden)]
pub struct ExclusiveMemos<'storage, Db: Database> {
    zalsa: &'storage mut Zalsa<Db>,
}

/// Proof that this storage cannot execute queries or replace slots during inspection.
///
/// Its private field ties the proof to one storage borrow. Inspectors return owned IDs rather
/// than borrowed fields, so enumeration does not need to keep interned keys alive this revision.
#[doc(hidden)]
pub struct MemoInspection<'storage, Db: Database> {
    zalsa: &'storage Zalsa<Db>,
}

impl<'storage, Db: Database> Clone for MemoInspection<'storage, Db> {
    #[inline(always)]
    fn clone(&self) -> Self {
        *self
    }
}

impl<'storage, Db: Database> Copy for MemoInspection<'storage, Db> {}

// The inspection excludes query execution and slot reuse (see the type), so no slot is written while it is held.
#[cfg(any(feature = "persistence", feature = "salsa_unstable"))]
impl<Db: Database> crate::table::Quiescent for MemoInspection<'_, Db> {}

/// The table of a storage, in which no slot is reused while this lives.
///
/// This is all that what reads a slot's id or generation without validating it needs: the guarantee is of the table, not of the whole
/// storage, so what holds the table and nothing else of the storage (a restore decoding one ingredient while it holds the rest in
/// pieces) can have one. Only [`MemoInspection::slots_stable`] makes one, and the field is private to this module.
#[doc(hidden)]
#[cfg(feature = "persistence")]
#[derive(Clone, Copy)]
pub struct SlotsStable<'table> {
    table: std::marker::PhantomData<&'table crate::table::Table>,
}

#[cfg(feature = "persistence")]
impl<'storage, Db: Database> MemoInspection<'storage, Db> {
    /// The table of the inspected storage, as the guarantee that no slot of it is reused: the inspection excludes slot reuse, the only
    /// writer of a slot's id.
    #[inline]
    pub(crate) fn slots_stable(&self) -> SlotsStable<'storage> {
        SlotsStable {
            table: std::marker::PhantomData,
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
pub struct IngredientInspection<'db, Db: Database> {
    inspection: MemoInspection<'db, Db>,
}

impl<'db, Db: Database> IngredientInspection<'db, Db> {
    /// What lets what the memos it inspects hold in the pools be read: the storage is borrowed, and does not run.
    #[cfg(feature = "persistence")]
    pub(crate) fn reading(&self) -> crate::reading::Reading<'db, Db> {
        self.inspection.zalsa.store.pools.reading()
    }
}

impl<'db, Db: Database> Clone for IngredientInspection<'db, Db> {
    #[inline(always)]
    fn clone(&self) -> Self {
        *self
    }
}

impl<'db, Db: Database> Copy for IngredientInspection<'db, Db> {}

// It is a [`MemoInspection`] made for one ingredient.
#[cfg(any(feature = "persistence", feature = "salsa_unstable"))]
impl<Db: Database> crate::table::Quiescent for IngredientInspection<'_, Db> {}

impl<'db, Db: Database> std::ops::Deref for IngredientInspection<'db, Db> {
    type Target = MemoInspection<'db, Db>;

    fn deref(&self) -> &MemoInspection<'db, Db> {
        &self.inspection
    }
}

/// An ingredient of an inspected storage, with the inspection that was made for it: the only way to call what
/// inspects.
pub(crate) struct Inspected<'a, Db: Database> {
    ingredient: crate::ingredient_at::IngredientAt<'a, Db>,
    inspection: IngredientInspection<'a, Db>,
}

impl<'a, Db: Database> Inspected<'a, Db> {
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
    pub(crate) fn inspected_memo(&self, id: Id) -> Option<MemoRef<'a, Db>> {
        self.ingredient.inspected_memo(self.inspection, id)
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
    pub(crate) fn serialize<S: serde::Serializer>(
        &self,
        form: crate::blob::Form,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        self.ingredient.serialize(self.inspection, form, serializer)
    }

    #[cfg(feature = "persistence")]
    #[inline]
    pub(crate) fn serialize_with_errors<S: serde::Serializer>(
        &self,
        form: crate::blob::Form,
        errors: &'a crate::save::SaveContext,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        self.ingredient
            .serialize_with_errors(self.inspection, form, errors, serializer)
    }

    #[cfg(feature = "persistence")]
    #[inline]
    pub(crate) fn spill_persisted(
        &self,
        batch: &mut crate::spill::SpillBatch<'_, <Db as crate::storage_layout::HasJars>::Spill>,
        inputs: Option<&crate::hash::FxHashSet<Id>>,
    ) -> Result<(), crate::SpillWriteError> {
        self.ingredient
            .spill_persisted(self.inspection, batch, inputs)
    }

    #[cfg(all(feature = "persistence", feature = "accumulator"))]
    #[inline]
    pub(crate) fn restored_accumulator_replays(&self) -> Vec<Id> {
        self.ingredient
            .restored_accumulator_replays(self.inspection)
    }

    /// The ingredient itself, for what does not inspect (its index, its name, its kind).
    #[inline]
    pub(crate) fn ingredient_ref(&self) -> crate::ingredient_at::IngredientAt<'a, Db> {
        self.ingredient
    }
}

/// A mutable borrow of the exclusive guard, permitting reclamation of allocations
/// whose published references cannot remain live. Unlike inspection, constructing
/// this proof excludes every memo reference borrowed from the guard itself.
#[cfg(feature = "persistence")]
pub(crate) struct MemoReclamation<'guard, Db: Database> {
    zalsa: &'guard Zalsa<Db>,
}

/// A reclamation of the storage the ingredient it is given to was found in: only [`ReclaimingFunction`] makes one.
#[cfg(feature = "persistence")]
pub struct OwnReclamation<'a, 'guard, Db: Database> {
    access: &'a MemoReclamation<'guard, Db>,
}

#[cfg(feature = "persistence")]
impl<'a, 'guard, Db: Database> Clone for OwnReclamation<'a, 'guard, Db> {
    #[inline(always)]
    fn clone(&self) -> Self {
        *self
    }
}

#[cfg(feature = "persistence")]
impl<'a, 'guard, Db: Database> Copy for OwnReclamation<'a, 'guard, Db> {}

#[cfg(feature = "persistence")]
impl<'a, 'guard, Db: Database> OwnReclamation<'a, 'guard, Db> {
    pub(crate) fn access(self) -> &'a MemoReclamation<'guard, Db> {
        self.access
    }
}

/// A function ingredient with the reclamation of the storage it is found in.
#[cfg(feature = "persistence")]
pub(crate) struct ReclaimingFunction<'a, 'guard, Db: Database> {
    function: crate::ingredient_at::IngredientAt<'a, Db>,
    access: OwnReclamation<'a, 'guard, Db>,
}

#[cfg(feature = "persistence")]
impl<Db: Database> ReclaimingFunction<'_, '_, Db> {
    pub(crate) fn start_recording_replaced_memos(&self) {
        self.function.start_recording_replaced_memos();
    }

    /// Which of the memos that made tracked structs and were replaced while a layer was recorded are put back, read from the storage as it
    /// is before any of them is taken out.
    pub(crate) fn judge_replaced_makers(&self) -> Vec<crate::ingredient::MakerVerdict> {
        self.function.judge_replaced_makers(self.access)
    }

    /// A set of empty entries for the slots of `ids`, which swapping makes the set of what they held.
    pub(crate) fn empty_slots(&self, ids: Vec<Id>) {
        self.function.empty_slots(ids);
    }
}

#[cfg(feature = "persistence")]
impl<'guard, Db: Database> MemoReclamation<'guard, Db> {
    /// The function at `index` of this storage: the index says it is one.
    pub(crate) fn function(
        &self,
        index: IngredientIndex<crate::zalsa::Function>,
    ) -> ReclaimingFunction<'_, 'guard, Db> {
        ReclaimingFunction {
            function: self.zalsa.ingredient_at_function(index),
            access: OwnReclamation { access: self },
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn inspection(&self) -> MemoInspection<'_, Db> {
        MemoInspection { zalsa: self.zalsa }
    }
}

/// Read access for dependency traversal. Snapshots borrow an exclusive inspection;
/// verification validates keys and uses ordinary revision-protected memo access.
#[cfg(feature = "persistence")]
#[doc(hidden)]
pub struct MemoReader<'db, Db: Database> {
    mode: MemoReadMode<'db, Db>,
}

#[cfg(feature = "persistence")]
enum MemoReadMode<'db, Db: Database> {
    Snapshot(&'db MemoInspection<'db, Db>),
    #[cfg(feature = "persistence")]
    Current(&'db Db),
}

#[cfg(feature = "persistence")]
impl<'db, Db: Database> MemoReader<'db, Db> {
    #[cfg(feature = "persistence")]
    pub(crate) fn snapshot(inspection: &'db MemoInspection<'db, Db>) -> Self {
        Self {
            mode: MemoReadMode::Snapshot(inspection),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn current(db: &'db Db) -> Self {
        Self {
            mode: MemoReadMode::Current(db),
        }
    }

    pub(crate) fn storage(&self) -> &'db Zalsa<Db> {
        match self.mode {
            MemoReadMode::Snapshot(inspection) => inspection.storage(),
            #[cfg(feature = "persistence")]
            MemoReadMode::Current(db) => db.zalsa(),
        }
    }

    pub(crate) fn get(&self, key: DatabaseKeyIndex) -> Option<MemoRef<'db, Db>> {
        match self.mode {
            MemoReadMode::Snapshot(inspection) => inspection.get(key),
            #[cfg(feature = "persistence")]
            MemoReadMode::Current(db) => {
                let zalsa = db.zalsa();
                let function = zalsa.ingredient_at(key.ingredient_index());
                if !function.is_function() {
                    return None;
                }
                let input = zalsa.memo_key_input(key)?;
                if !zalsa.ingredient_at(input).prepare_memo_key(key.key_index()) {
                    return None;
                }
                // Ordinary access retains replaced allocations and locks the slot for this
                // revision. It is safe even when another reader computes a replacement.
                function.memo(key.key_index())
            }
        }
    }

    /// As [`Self::get`], for the memo of `ingredient` at `id`: read as the `Memo<C>` that it is, which nothing has to say again, and
    /// without finding the ingredient by its index and asking it through its trait.
    pub(crate) fn get_of<C: crate::function::Inputs<DbView = Db>>(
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
                if !zalsa.ingredient_at(input).prepare_memo_key(id) {
                    return None;
                }
                ingredient.memo_of_erased(zalsa, id)
            }
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn keys(&self, query: IngredientIndex<crate::zalsa::Function>) -> Vec<Id> {
        match self.mode {
            MemoReadMode::Snapshot(inspection) => inspection.keys(query),
            MemoReadMode::Current(db) => db
                .zalsa()
                .struct_owners()
                .into_iter()
                .filter(|(_, columns)| columns.has_query(query))
                .flat_map(|(input, _)| db.zalsa().ingredient_at(input).shared_memo_ids())
                .collect(),
        }
    }
}

impl<'storage, Db: Database> MemoInspection<'storage, Db> {
    pub(crate) fn storage(&self) -> &'storage Zalsa<Db> {
        self.zalsa
    }

    /// The ingredient at `index`: found in this storage, so it is its own.
    #[cfg(feature = "persistence")]
    pub(crate) fn ingredient<K: crate::zalsa::Kind>(
        &self,
        index: crate::IngredientIndex<K>,
    ) -> Inspected<'storage, Db> {
        self.inspected(self.zalsa.ingredient_at(index))
    }

    /// Every ingredient of this storage.
    pub(crate) fn ingredients(
        &self,
    ) -> impl Iterator<Item = Inspected<'storage, Db>> + use<'storage, Db> {
        let inspection = *self;
        self.zalsa
            .ingredients()
            .map(move |ingredient| inspection.inspected(ingredient))
    }

    /// `ingredient` must be one of this storage's: it comes from it, or was checked.
    fn inspected(
        &self,
        ingredient: crate::ingredient_at::IngredientAt<'storage, Db>,
    ) -> Inspected<'storage, Db> {
        Inspected {
            ingredient,
            inspection: IngredientInspection { inspection: *self },
        }
    }

    /// The memory usage of each memo of the slot `slot`. The columns are this storage's own, those of the page of the slot.
    #[cfg(feature = "salsa_unstable")]
    pub(crate) fn memo_memory_usage(&self, slot: Id) -> Vec<crate::database::MemoInfo> {
        let Some((slot, _)) = self.zalsa.table().initialized_slot(slot) else {
            return Vec::new();
        };
        // The inspection keeps the storage exclusively borrowed, so no memo can be replaced or freed while it is measured.
        crate::table::Table::inspected_columns(self, slot).memory_usage_of_slot(
            self.zalsa,
            &crate::table::Table::inspected_guard(self, slot),
        )
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn get(&self, key: DatabaseKeyIndex) -> Option<MemoRef<'storage, Db>> {
        self.memo_slot_of(key)?;
        let function = self.ingredient(key.ingredient_index());
        function.inspected_memo(key.key_index())
    }

    /// The slot `key` is, if it is the slot of a struct that the query of `key` is of, which is a struct of the storage that is as `key` says.
    #[cfg(feature = "persistence")]
    pub(crate) fn memo_slot_of(
        &self,
        key: DatabaseKeyIndex,
    ) -> Option<Id<crate::table::column::Many>> {
        let (slot, input, columns) = self.zalsa.table().initialized_owner(key.key_index())?;
        // What the columns of a struct hold are functions, so a key whose ingredient is one of them is the key of a function.
        (columns.query_at(key.ingredient_index()).is_some()
            && self.ingredient(input).inspect_slot_matches(key.key_index()))
        .then_some(slot)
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
    ) -> Option<crate::function::CertifyView<'storage, Db>> {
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
        query: IngredientIndex<crate::zalsa::Function>,
        mut each: impl FnMut(Id, MemoRef<'storage, Db>),
    ) {
        let function = self.ingredient(query.erase());
        for (input, columns) in self.zalsa.struct_owners() {
            if !columns.has_query(query) {
                continue;
            }
            let ingredient = self.ingredient(input);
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
        query: IngredientIndex<crate::zalsa::Function>,
        mut each: impl FnMut(DatabaseKeyIndex, crate::function::CertifyView<'storage, Db>),
    ) {
        self.for_each_memo(query, |id, memo| {
            each(
                DatabaseKeyIndex::new(query.erase(), id),
                crate::function::CertifyView::new(memo, self.zalsa),
            );
        });
    }

    /// Enumerate the registered input types, including each leaf of a supertype query.
    #[cfg(feature = "persistence")]
    pub(crate) fn keys(&self, query: IngredientIndex<crate::zalsa::Function>) -> Vec<Id> {
        let mut keys = Vec::new();
        for (input, columns) in self.zalsa.struct_owners() {
            if columns.has_query(query) {
                keys.extend(self.ingredient(input).inspect_ids());
            }
        }
        keys
    }

    /// Select direct input IDs without enumerating slots when a filter is supplied.
    /// Consumers must check each selected key with `get` or a mutation capability.
    #[cfg(feature = "persistence")]
    pub(crate) fn keys_matching(
        &self,
        query: IngredientIndex<crate::zalsa::Function>,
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
pub struct ExclusiveMemo<'guard, Db: Database> {
    memo: MemoRef<'guard, Db>,
    /// The storage is borrowed for as long as the memo is, and nothing else runs: its pools can be read.
    reading: crate::reading::Reading<'guard, Db>,
}

/// A single mutation authorized by a mutable borrow of the exclusive guard.
/// No storage reference escapes: the callback receives only the checked memo and
/// the independent ownership index, so it cannot obtain an alias through storage.
#[cfg(feature = "persistence")]
#[doc(hidden)]
pub struct MemoMutation<'guard, Db: Database> {
    guard: crate::table::column::SlotGuardMut<'guard>,
    /// The ingredients of the storage, of which the one the mutation is of is changed: the mutation is the only borrow of them.
    jars: &'guard mut <Db as HasJars>::Jars,
    #[cfg(feature = "persistence")]
    owner_index: &'guard std::sync::Arc<crate::ownership::OwnerIndex>,
    #[cfg(feature = "persistence")]
    key: DatabaseKeyIndex,
    /// The storage is borrowed exclusively for as long as the mutation is: what its memo holds in the pools can be read.
    reading: crate::reading::Reading<'guard, Db>,
}

/// What the ingredient of a [`MemoMutation`] is given to mutate the memo with: the same slot, and no ingredient. The ingredient that
/// receives it is the one the mutation was made for, because [`MemoMutation`]'s methods are the only way to make one and each
/// calls the ingredient it holds; so there is no ingredient to hand back and compare, as there was when the mutation was passed whole.
#[cfg(feature = "persistence")]
#[doc(hidden)]
pub struct OwnMemo<'guard, Db: crate::Database> {
    guard: crate::table::column::SlotGuardMut<'guard>,
    owner_index: &'guard std::sync::Arc<crate::ownership::OwnerIndex>,
    key: DatabaseKeyIndex,
    reading: crate::reading::Reading<'guard, Db>,
}

#[cfg(feature = "persistence")]
impl<'guard, Db: crate::Database> OwnMemo<'guard, Db> {
    /// What lets what the memo holds in the pools be read.
    pub(crate) const fn reading(&self) -> crate::reading::Reading<'guard, Db> {
        self.reading
    }
}

/// Exclusive access to the table of a storage, for the sets of fields that the storage's ingredients made to put back. It is made from the
/// exclusive borrow of the storage, so it is the table of no other database.
#[cfg(feature = "persistence")]
#[doc(hidden)]
pub struct TrackedFieldMutation<'guard, Db: Database> {
    zalsa: &'guard mut Zalsa<Db>,
}

/// The exclusive borrow of a table, as the right to change the contents of its slots: nothing else reads or writes a slot while it is
/// held. Only [`TrackedFieldMutation::parts`] makes one, and it holds the borrow of the mutation for as long as it lives.
#[cfg(feature = "persistence")]
pub struct ExclusiveSlots<'guard>(std::marker::PhantomData<&'guard mut ()>);

#[cfg(feature = "persistence")]
impl crate::table::Exclusive for ExclusiveSlots<'_> {}

#[cfg(feature = "persistence")]
impl<Db: Database> TrackedFieldMutation<'_, Db> {
    /// The storage to find slots in, and the right to change what is in them: the storage is not changed while either is held.
    pub(crate) fn parts(&mut self) -> (&Zalsa<Db>, ExclusiveSlots<'_>) {
        (self.zalsa, ExclusiveSlots(std::marker::PhantomData))
    }
}

#[cfg(feature = "persistence")]
impl<'guard, Db: Database> MemoMutation<'guard, Db> {
    /// Takes the memo of the query of this mutation out of its slot and drops it, and says what it made.
    pub(crate) fn take_outputs(mut self) -> Option<crate::table::column::StaleOutputs> {
        crate::ingredient_at::Placed::new(&*self.jars, self.key.ingredient_index())
            .take_memo_outputs(&mut self.guard, self.reading)
    }

    /// Calls `drop_value_in_memory` of the ingredient this mutation is of.
    pub(crate) fn drop_value_in_memory(self, include_persisted: bool) -> bool {
        let (jars, index, own) = self.split();
        dispatch_mut(
            jars,
            index,
            DropValue {
                own,
                include_persisted,
            },
        )
    }

    /// Calls `invalidate_memo` of the ingredient this mutation is of.
    pub(crate) fn invalidate_memo(self) {
        let (jars, index, own) = self.split();
        dispatch_mut(jars, index, Invalidate { own });
    }

    /// Calls `retire_owned_value` of the ingredient this mutation is of.
    pub(crate) fn retire_owned_value(
        self,
        batch: Option<
            &mut crate::spill::SpillBatch<'_, <Db as crate::storage_layout::HasJars>::Spill>,
        >,
        report: &mut crate::OwnerRetirementReport,
    ) -> Result<(), crate::ownership::RetireError> {
        let (jars, index, own) = self.split();
        dispatch_mut(jars, index, RetireOwned { own, batch, report })
    }

    /// Calls `commit_spill` of the ingredient this mutation is of.
    pub(crate) fn commit_spill(
        self,
        flushed: &mut crate::spill::FlushedSpills,
        counters: &crate::spill::SpillCounters,
    ) -> bool {
        let (jars, index, own) = self.split();
        dispatch_mut(
            jars,
            index,
            CommitSpill {
                own,
                flushed,
                counters,
            },
        )
    }

    /// The ingredients, which of them is the one, and the slot for it to mutate: the only place that makes an [`OwnMemo`].
    fn split(
        self,
    ) -> (
        &'guard mut <Db as HasJars>::Jars,
        IngredientIndex,
        OwnMemo<'guard, Db>,
    ) {
        let Self {
            guard,
            jars,
            owner_index,
            key,
            reading,
        } = self;
        (
            jars,
            key.ingredient_index(),
            OwnMemo {
                guard,
                owner_index,
                key,
                reading,
            },
        )
    }
}

/// What is done to the ingredient at `index` of `jars`, which the caller holds exclusively, and the answer for an index that holds none.
#[cfg(feature = "persistence")]
fn dispatch_mut<Db: Database, K: crate::zalsa::Kind, V: crate::storage_layout::DispatchMut<Db>>(
    jars: &mut <Db as HasJars>::Jars,
    index: IngredientIndex<K>,
    visitor: V,
) -> V::Out {
    use crate::storage_layout::Jars as _;
    match <<Db as HasJars>::Jars as crate::storage_layout::Jars<Db>>::admit(index.erase()) {
        Some(slot) => jars.dispatch_mut(slot, visitor),
        None => visitor.absent(),
    }
}

#[cfg(feature = "persistence")]
struct DropValue<'g, Db: Database> {
    own: OwnMemo<'g, Db>,
    include_persisted: bool,
}

#[cfg(feature = "persistence")]
impl<Db: Database> crate::storage_layout::DispatchMut<Db> for DropValue<'_, Db> {
    type Out = bool;

    fn ingredient<I: Ingredient<Db>>(self, ingredient: &mut I) -> bool {
        ingredient.drop_value_in_memory(self.own, self.include_persisted)
    }

    fn absent(self) -> bool {
        false
    }
}

#[cfg(feature = "persistence")]
struct Invalidate<'g, Db: Database> {
    own: OwnMemo<'g, Db>,
}

#[cfg(feature = "persistence")]
impl<Db: Database> crate::storage_layout::DispatchMut<Db> for Invalidate<'_, Db> {
    type Out = ();

    fn ingredient<I: Ingredient<Db>>(self, ingredient: &mut I) {
        ingredient.invalidate_memo(self.own);
    }

    fn absent(self) {}
}

#[cfg(feature = "persistence")]
struct RetireOwned<'g, 'b, 's, 'r, Db: Database> {
    own: OwnMemo<'g, Db>,
    batch: Option<&'b mut crate::spill::SpillBatch<'s, <Db as HasJars>::Spill>>,
    report: &'r mut crate::OwnerRetirementReport,
}

#[cfg(feature = "persistence")]
impl<Db: Database> crate::storage_layout::DispatchMut<Db> for RetireOwned<'_, '_, '_, '_, Db> {
    type Out = Result<(), crate::ownership::RetireError>;

    fn ingredient<I: Ingredient<Db>>(self, ingredient: &mut I) -> Self::Out {
        ingredient.retire_owned_value(self.own, self.batch, self.report)
    }

    fn absent(self) -> Self::Out {
        Ok(())
    }
}

#[cfg(feature = "persistence")]
struct CommitSpill<'g, 'f, 'c, Db: Database> {
    own: OwnMemo<'g, Db>,
    flushed: &'f mut crate::spill::FlushedSpills,
    counters: &'c crate::spill::SpillCounters,
}

#[cfg(feature = "persistence")]
impl<Db: Database> crate::storage_layout::DispatchMut<Db> for CommitSpill<'_, '_, '_, Db> {
    type Out = bool;

    fn ingredient<I: Ingredient<Db>>(self, ingredient: &mut I) -> bool {
        ingredient.commit_spill(self.own, self.flushed, self.counters)
    }

    fn absent(self) -> bool {
        false
    }
}

#[cfg(feature = "persistence")]
struct StopRecording<'g, Db: Database> {
    reading: crate::reading::Reading<'g, Db>,
}

#[cfg(feature = "persistence")]
impl<Db: Database> crate::storage_layout::DispatchMut<Db> for StopRecording<'_, Db> {
    type Out = ();

    fn ingredient<I: Ingredient<Db>>(self, ingredient: &mut I) {
        ingredient.stop_recording_replaced_memos(self.reading);
    }

    fn absent(self) {}
}

#[cfg(feature = "persistence")]
struct TakeLayerSlots<'g, 'c, Db: Database> {
    reading: crate::reading::Reading<'g, Db>,
    created: &'c crate::hash::FxHashSet<Id>,
    emptied: Vec<Id>,
    verdicts: Vec<crate::ingredient::MakerVerdict>,
}

#[cfg(feature = "persistence")]
impl<Db: Database> crate::storage_layout::DispatchMut<Db> for TakeLayerSlots<'_, '_, Db> {
    type Out = Vec<Id>;

    fn ingredient<I: Ingredient<Db>>(self, ingredient: &mut I) -> Vec<Id> {
        ingredient
            .layer_slots(
                self.reading,
                &self.created.iter().map(|id| id.of_kind()).collect(),
                self.emptied.into_iter().map(Id::of_kind).collect(),
                self.verdicts,
            )
            .into_iter()
            .map(Id::erase)
            .collect()
    }

    fn absent(self) -> Vec<Id> {
        Vec::new()
    }
}

/// A mutation of the memo of a query whose type is known: the ingredient is held exclusively, so its column is, and what is done with it
/// is of the type of the memos that are in it.
#[cfg(feature = "persistence")]
pub(crate) struct TypedMutation<'guard, C: crate::function::Inputs> {
    ingredient: &'guard mut crate::function::IngredientImpl<C>,
    guard: crate::table::column::SlotGuardMut<'guard>,
    owner_index: &'guard std::sync::Arc<crate::ownership::OwnerIndex>,
    key: DatabaseKeyIndex,
    reading: crate::reading::Reading<'guard, C::DbView>,
}

#[cfg(feature = "persistence")]
impl<'guard, C: crate::function::Inputs> TypedMutation<'guard, C> {
    /// What lets what the memo holds in the pools be read, and what is given to it be put there.
    pub(crate) const fn reading(&self) -> crate::reading::Reading<'guard, C::DbView> {
        self.reading
    }

    /// Puts `memo` in the slot and gives back the memo that was there, which is the box it was made as. `published` is called with the memo
    /// that is in the slot, and the one it displaced. A pool with no slot for the memo (`Full`) gives it back, and the slot is as it was.
    pub(crate) fn replace(
        self,
        memo: Box<crate::function::Memo<C>>,
        published: impl FnOnce(
            &mut crate::function::Memo<C>,
            Option<&crate::function::Memo<C>>,
            &std::sync::Arc<crate::ownership::OwnerIndex>,
            DatabaseKeyIndex,
            crate::reading::Reading<'_, C::DbView>,
        ),
    ) -> Result<
        Option<crate::table::memo::Slotted<'guard, crate::function::Memo<C>>>,
        Box<crate::function::Memo<C>>,
    > {
        let Self {
            ingredient,
            mut guard,
            owner_index,
            key,
            reading,
        } = self;
        use crate::table::memo::HasColumn as _;
        ingredient.touch_memos();
        let column = ingredient.column_mut();
        let old = column
            .replace(&mut guard, memo)?
            .and_then(|dead| column.reclaim(dead));
        column.map(&mut guard, |memo| {
            published(memo, old.as_deref(), owner_index, key, reading);
        });
        Ok(old.map(|old| crate::table::memo::Slotted::taken(old, reading.pools())))
    }

    /// Takes the memo out of the slot, as the box it was made as.
    pub(crate) fn take(
        self,
    ) -> Option<crate::table::memo::Slotted<'guard, crate::function::Memo<C>>> {
        let Self {
            ingredient,
            mut guard,
            reading,
            ..
        } = self;
        use crate::table::memo::HasColumn as _;
        let column = ingredient.column_mut();
        let dead = column.take(&mut guard)?;
        Some(crate::table::memo::Slotted::taken(
            column.reclaim(dead)?,
            reading.pools(),
        ))
    }
}

#[cfg(feature = "persistence")]
impl<Db: crate::Database> OwnMemo<'_, Db> {
    pub(crate) fn key(&self) -> DatabaseKeyIndex {
        self.key
    }

    /// Runs `action` on the memo in the slot of `column`, which the ingredient that was handed this holds.
    pub(crate) fn with_memo<M: Memo, Sh: crate::table::column::Shape, R>(
        self,
        column: &mut crate::table::column::Column<M, Sh>,
        action: impl FnOnce(&mut M) -> R,
    ) -> Option<R> {
        let mut this = self;
        column.map(&mut this.guard, action)
    }

    /// [`Self::with_memo`], with the ownership index the memo's links are in.
    pub(crate) fn with_owned_memo<M: Memo, Sh: crate::table::column::Shape, R>(
        self,
        column: &mut crate::table::column::Column<M, Sh>,
        action: impl FnOnce(&mut M, &crate::ownership::OwnerIndex) -> R,
    ) -> Option<R> {
        let Self {
            mut guard,
            owner_index,
            ..
        } = self;
        column.map(&mut guard, |memo| action(memo, owner_index))
    }
}

#[cfg(feature = "persistence")]
/// Holds the exclusive guard through preparation, flushing, and payload release.
/// Prepared batches and flush tokens never escape this transaction, so neither
/// another storage nor a later memo allocation can consume them.
pub(crate) struct SpillTransaction<'guard, 'storage, 'store, Db: Database> {
    memos: &'guard mut ExclusiveMemos<'storage, Db>,
    batch: Option<crate::spill::SpillBatch<'store, <Db as crate::storage_layout::HasJars>::Spill>>,
    failure: Option<crate::SpillWriteError>,
}

#[cfg(feature = "persistence")]
pub(crate) struct SpillCommit {
    pub(crate) released: usize,
    pub(crate) report: crate::SpillReport,
}

#[cfg(feature = "persistence")]
impl<Db: Database> SpillTransaction<'_, '_, '_, Db> {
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
impl<Db: Database> ExclusiveMemo<'_, Db> {
    /// Whether this memo has been verified at `revision` and has not been explicitly invalidated.
    pub fn is_verified_at(&self, revision: Revision) -> bool {
        self.memo.header().is_verified_at(revision)
    }

    /// Tracked output identities, retained even when the memo needs replay or has no value in RAM.
    pub fn tracked_output_ids(&self) -> impl Iterator<Item = Id> + '_ {
        self.memo.header().tracked_output_ids(self.reading)
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn header(&self) -> &MemoHeader<Db> {
        self.memo.header()
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn has_current_value(&self, revision: Revision) -> bool {
        self.memo.has_current_value(revision)
    }
}

impl<'storage, Db: Database> ExclusiveMemos<'storage, Db> {
    /// What lets what memos hold in the pools be read: the storage is borrowed exclusively, so nothing writes them.
    #[cfg(feature = "persistence")]
    pub(crate) const fn reading(&self) -> crate::reading::Reading<'_, Db> {
        self.zalsa.store.pools.reading()
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn reclamation(&mut self) -> MemoReclamation<'_, Db> {
        MemoReclamation { zalsa: self.zalsa }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn exchange_fields(&mut self, entries: &mut OwnedFields<Db>) {
        use crate::ingredient::KeptFieldSet as _;
        entries.exchange(&mut TrackedFieldMutation {
            zalsa: &mut *self.zalsa,
        });
    }

    pub(super) fn new(zalsa: &'storage mut Zalsa<Db>) -> Self {
        Self { zalsa }
    }

    pub(crate) fn inspection(&self) -> MemoInspection<'_, Db> {
        MemoInspection { zalsa: self.zalsa }
    }

    #[cfg(feature = "persistence")]
    pub(super) fn count_values_in_memory(
        &self,
        query: IngredientIndex<crate::zalsa::Function>,
        inputs: Option<&crate::hash::FxHashSet<Id>>,
    ) -> u64 {
        self.inspection().ingredient(query).values_in_memory(inputs)
    }

    #[cfg(feature = "persistence")]
    pub(super) fn drop_values_in_memory(
        &mut self,
        query: IngredientIndex<crate::zalsa::Function>,
        include_persisted: bool,
        inputs: Option<&crate::hash::FxHashSet<Id>>,
    ) -> u64 {
        if !include_persisted && self.zalsa.ingredient_at(query).is_persistable() {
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
    pub(crate) fn mutation(&mut self, key: DatabaseKeyIndex) -> Option<MemoMutation<'_, Db>> {
        let slot = self.memo_slot_of(key)?;
        // Split the storage into independent borrows. The table's safe mutation
        // API supplies the only mutable memo reference; no raw pointer is needed.
        let Zalsa {
            store:
                super::Store {
                    runtime,
                    ingredients_vec,
                    #[cfg(feature = "persistence")]
                    owner_index,
                    pools,
                    ..
                },
            ..
        } = &mut *self.zalsa;
        let (_, guard) = runtime.table_mut().ingredient_and_guard_mut(slot);
        Some(MemoMutation {
            guard,
            jars: ingredients_vec,
            #[cfg(feature = "persistence")]
            owner_index,
            key,
            reading: pools.reading(),
        })
    }

    /// [`Self::mutation`], for the query `C`: its ingredient is held exclusively, as what is in the slot is.
    #[cfg(feature = "persistence")]
    pub(crate) fn typed_mutation<C: crate::function::Inputs<DbView = Db>>(
        &mut self,
        key: DatabaseKeyIndex,
    ) -> Option<TypedMutation<'_, C>> {
        let slot = self.memo_slot_of(key)?;
        let Zalsa {
            store:
                super::Store {
                    runtime,
                    ingredients_vec,
                    owner_index,
                    pools,
                    ..
                },
            ..
        } = &mut *self.zalsa;
        let (_, guard) = runtime.table_mut().ingredient_and_guard_mut(slot);
        Some(TypedMutation {
            ingredient: C::ingredient_in_mut(ingredients_vec),
            guard,
            owner_index,
            key,
            reading: pools.reading(),
        })
    }

    #[cfg(all(feature = "persistence", feature = "accumulator"))]
    pub(crate) fn finish_restoring_accumulators(&mut self, index: IngredientIndex) {
        // Only a function has accumulated values to replay.
        let Some(query) = self.zalsa.function_at(index) else {
            return;
        };
        let ids = self
            .inspection()
            .ingredient(query)
            .restored_accumulator_replays();
        self.invalidate(query, &ids);
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn spills<'guard, 'store>(
        &'guard mut self,
        store: Option<&'store <Db as crate::storage_layout::HasJars>::Spill>,
        ignore_encode_errors: bool,
    ) -> SpillTransaction<'guard, 'storage, 'store, Db> {
        SpillTransaction {
            memos: self,
            batch: store.map(|store| crate::spill::SpillBatch::new(store, ignore_encode_errors)),
            failure: None,
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn into_inspection(self) -> MemoInspection<'storage, Db> {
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
    /// fn escape(storage: &mut Zalsa<Db>, key: DatabaseKeyIndex) -> ExclusiveMemo<'_, Db> {
    ///     storage.exclusive_memos().get(key).unwrap()
    /// }
    /// ```
    ///
    /// Storage cannot be changed while a memo reference is in use:
    ///
    /// ```compile_fail,E0499
    /// use salsa::plumbing::{DatabaseKeyIndex, Zalsa};
    /// fn overlap(storage: &mut Zalsa<Db>, key: DatabaseKeyIndex) {
    ///     let guard = storage.exclusive_memos();
    ///     let memo = guard.get(key).unwrap();
    ///     let revision = storage.new_revision();
    ///     assert!(memo.is_verified_at(revision));
    /// }
    /// ```
    #[cfg(feature = "persistence")]
    pub fn get(&self, key: DatabaseKeyIndex) -> Option<ExclusiveMemo<'_, Db>> {
        let inspection = self.inspection();
        let memo = inspection.get(key)?;
        Some(ExclusiveMemo {
            memo,
            reading: self.reading(),
        })
    }

    #[cfg(feature = "persistence")]
    pub(super) fn functions(&self) -> Vec<(IngredientIndex<crate::zalsa::Function>, &'static str)> {
        self.zalsa
            .functions()
            .map(|index| (index, self.zalsa.ingredient_at_function(index).debug_name()))
            .collect()
    }

    #[cfg(feature = "persistence")]
    pub(super) fn functions_for_input(
        &self,
        key: Id,
    ) -> Vec<IngredientIndex<crate::zalsa::Function>> {
        // A number that names no struct of this storage has no queries.
        self.zalsa
            .table()
            .initialized_owner(key)
            .map(|(_, _, columns)| columns.queries().to_vec())
            .unwrap_or_default()
    }

    #[cfg(feature = "persistence")]
    pub(super) fn debug_name<K: crate::zalsa::Kind>(
        &self,
        index: IngredientIndex<K>,
    ) -> &'static str {
        self.zalsa.ingredient_at(index).debug_name()
    }

    #[cfg(feature = "persistence")]
    pub(super) fn current_revision(&self) -> Revision {
        self.zalsa.current_revision()
    }

    #[cfg(feature = "persistence")]
    pub(super) fn memo_slot_of(
        &self,
        key: DatabaseKeyIndex,
    ) -> Option<Id<crate::table::column::Many>> {
        self.inspection().memo_slot_of(key)
    }

    #[cfg(feature = "persistence")]
    pub(super) fn keys(&self, index: IngredientIndex<crate::zalsa::Function>) -> Vec<Id> {
        // The unique storage borrow constructs the proof; no ambient thread state is involved.
        MemoInspection { zalsa: self.zalsa }
            .keys(index)
            .into_iter()
            .filter(|&id| self.get(DatabaseKeyIndex::new(index.erase(), id)).is_some())
            .collect()
    }

    #[cfg(feature = "persistence")]
    pub(super) fn record_replaced(
        &mut self,
        index: IngredientIndex<crate::zalsa::Function>,
        on: bool,
    ) {
        if on {
            self.reclamation()
                .function(index)
                .start_recording_replaced_memos();
            return;
        }
        let Zalsa {
            store:
                super::Store {
                    ingredients_vec,
                    pools,
                    ..
                },
            ..
        } = &mut *self.zalsa;
        dispatch_mut(
            ingredients_vec,
            index,
            StopRecording {
                reading: pools.reading(),
            },
        );
    }

    /// See [`ReclaimingFunction::layer_slots`].
    #[cfg(feature = "persistence")]
    pub(super) fn layer_slots(
        &mut self,
        index: IngredientIndex<crate::zalsa::Function>,
        created: &crate::hash::FxHashSet<Id>,
        emptied: Vec<Id>,
    ) -> Vec<Id> {
        // What is put back is judged from the storage as it is, and then the memos are taken out, which the storage is borrowed exclusively for.
        let verdicts = { self.reclamation().function(index).judge_replaced_makers() };
        let Zalsa {
            store:
                super::Store {
                    ingredients_vec,
                    pools,
                    ..
                },
            ..
        } = &mut *self.zalsa;
        dispatch_mut(
            ingredients_vec,
            index,
            TakeLayerSlots {
                reading: pools.reading(),
                created,
                emptied,
                verdicts,
            },
        )
    }

    /// See [`ReclaimingFunction::empty_slots`].
    #[cfg(feature = "persistence")]
    pub(super) fn empty_slots(
        &mut self,
        index: IngredientIndex<crate::zalsa::Function>,
        ids: Vec<Id>,
    ) {
        self.reclamation().function(index).empty_slots(ids);
    }

    #[cfg(feature = "persistence")]
    pub(super) fn take_created(
        &mut self,
        index: IngredientIndex<crate::zalsa::Function>,
    ) -> Vec<Id> {
        self.zalsa
            .ingredient_at_function(index)
            .take_created_memo_keys()
    }

    #[cfg(feature = "persistence")]
    pub(super) fn made_structs_changed_after(
        &self,
        index: IngredientIndex<crate::zalsa::Function>,
        id: Id,
        revision: Revision,
    ) -> bool {
        let inspection = self.inspection();
        self.get(DatabaseKeyIndex::new(index, id))
            .is_some_and(|memo| {
                memo.header()
                    .tracked_outputs(self.reading())
                    .any(|(index, id)| {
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
    pub(super) fn invalidate(
        &mut self,
        index: IngredientIndex<crate::zalsa::Function>,
        ids: &[Id],
    ) {
        for &id in ids {
            if let Some(access) = self.mutation(DatabaseKeyIndex::new(index, id)) {
                access.invalidate_memo();
            }
        }
    }

    /// Transfer ownership out of a slot. This does not invalidate dependents or delete outputs;
    /// the caller chooses the lifecycle policy (a layer swap or forgetting in a new revision).
    #[cfg(feature = "persistence")]
    pub(super) fn take(
        &mut self,
        key: DatabaseKeyIndex,
    ) -> Option<crate::table::column::StaleOutputs> {
        self.mutation(key)?.take_outputs()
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
            let ingredient = self.zalsa.ingredient_at(key.ingredient_index());
            // An input's or a tracked struct's field changed when its record says it did; what else is not a query
            // (an interned value) is never written.
            if !ingredient.is_function() {
                return Look::Answer(
                    ingredient
                        .field_changed_at(key.key_index())
                        .is_some_and(|changed| changed > revision),
                );
            }
            let Some(memo) = self.get(key) else {
                return Look::Answer(true);
            };
            if memo.header().closure(self.reading()).changed <= revision {
                return Look::Answer(false);
            }
            match memo.header().origin(self.reading()) {
                QueryOriginRef::Derived(edges) => {
                    let mut reads = Vec::new();
                    for edge in edges.iter() {
                        match edge.dependency() {
                            crate::flatten::Dependency::Set(id) => {
                                // A set that this storage does not have says nothing: what read it is taken as changed.
                                let Some(set) = self.zalsa.restored_set(id) else {
                                    return Look::Answer(true);
                                };
                                for member in set.edges() {
                                    if let crate::flatten::Dependency::Read(member) =
                                        member.dependency()
                                        && member.kind() == QueryEdgeKind::Input
                                    {
                                        reads.push(member.key());
                                    }
                                }
                            }
                            crate::flatten::Dependency::Read(edge)
                                if edge.kind() == QueryEdgeKind::Input =>
                            {
                                reads.push(edge.key());
                            }
                            crate::flatten::Dependency::Read(_)
                            | crate::flatten::Dependency::Watermark => {}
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

#[cfg(all(test, feature = "macros", feature = "persistence", not(shuttle)))]
mod field_inspection_tests {
    use crate as salsa;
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

    trait Needs:
        Database
        + salsa::Identity<Is = TestDb>
        + salsa::Has<Setting>
        + salsa::Has<Output<'static>>
        + salsa::Has<make>
        + salsa::Has<payload>
    {
    }

    #[salsa::db(jars(Setting, Output<'static>, make, payload))]
    #[derive(Clone)]
    struct TestDb {
        storage: crate::Storage<Self>,
    }

    impl TestDb {
        fn open() -> (Self, salsa::Outside<Self>) {
            let (storage, outside) = salsa::Storage::open();
            (Self { storage }, outside)
        }
    }

    impl Database for TestDb {}

    impl Needs for TestDb {}

    #[salsa::tracked]
    fn make<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
        setting: salsa::Branded<'db, 'b, Setting>,
    ) -> Result<salsa::Detached<Output<'static>, TestDb>, salsa::Stopped> {
        let value = *Setting::value_in(query.slotted(setting), query);
        Ok({
            let made = Output::new_in(query, value).key();
            query.detach(made)
        })
    }

    /// A setting holding `value`.
    fn new_setting(
        outside: &mut salsa::Outside<TestDb>,
        db: &TestDb,
        value: u32,
    ) -> salsa::Detached<Setting, TestDb> {
        outside
            .session(db, |session| {
                let made = Setting::new_in(session, value).key();
                session.detach(made)
            })
            .unwrap()
    }

    /// What `make` gives for `setting`.
    fn made(
        outside: &mut salsa::Outside<TestDb>,
        db: &TestDb,
        setting: salsa::Detached<Setting, TestDb>,
    ) -> salsa::Detached<Output<'static>, TestDb> {
        outside
            .session(db, |session| {
                *make::in_session(session, session.attach(setting).unwrap()).unwrap()
            })
            .unwrap()
    }

    #[salsa::tracked(returns(ref))]
    fn payload<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
        setting: salsa::Branded<'db, 'b, Setting>,
    ) -> Result<String, salsa::Stopped> {
        Ok(Setting::value_in(query.slotted(setting), query).to_string())
    }

    #[test]
    fn field_inspection_checks_changes_and_rejects_invalid_slot_identities() {
        let (mut db, mut outside) = TestDb::open();
        let setting = new_setting(&mut outside, &db, 10);
        let id = made(&mut outside, &db, setting).id();
        let index = db
            .zalsa()
            .ingredient_index(id.of_kind::<crate::table::column::Many>());
        let before = db.zalsa().current_revision();
        {
            let memos = db.zalsa_mut_for_inspection(&mut outside).exclusive_memos();
            let inspection = memos.inspection();
            let ingredient = inspection.ingredient(index);
            assert!(!ingredient.struct_fields_changed_after(id, before));
            assert!(ingredient.struct_fields_changed_after(id.next_generation().unwrap(), before,));
            assert!(ingredient.struct_fields_changed_after(setting.id(), before));
            let missing = crate::Id::from_bits(u64::from(u32::MAX));
            assert!(ingredient.struct_fields_changed_after(missing, before));
        }
        Setting::set_value(&mut outside, setting, &mut db)
            .unwrap()
            .to(20);
        assert_eq!(made(&mut outside, &db, setting).id(), id);
        let memos = db.zalsa_mut_for_inspection(&mut outside).exclusive_memos();
        let inspection = memos.inspection();
        let ingredient = inspection.ingredient(index);
        assert!(ingredient.struct_fields_changed_after(id, before));
        assert!(
            !ingredient.struct_fields_changed_after(id, inspection.storage().current_revision(),)
        );
    }
}
