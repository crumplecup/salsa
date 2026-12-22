//! Projections that leave the mutable contents of a tracked slot unborrowed.

use crate::Database;
#[cfg(feature = "persistence")]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicU32, Ordering};

use super::protected::{Claim, ClaimError, ReuseRight};
use super::{Configuration, IngredientImpl, State, Value};
use crate::durability::AtomicDurability;
use crate::revision::Revision;
#[cfg(feature = "persistence")]
use crate::table::RestoreAllocationError;
use crate::table::Table;
use crate::zalsa::Zalsa;
use crate::{Durability, Existence, Id, IngredientIndex};

/// What of a slot is read without taking its lock: the atomic parts of it, which stay in place until the table
/// drops. Slot reuse updates their contents without replacing their storage.
pub(super) struct SlotMetadata<'db, C: Configuration> {
    value: &'db Value<C>,
    pub generation: &'db AtomicU32,
    #[cfg(feature = "persistence")]
    pub changed: &'db AtomicBool,
    #[cfg(feature = "persistence")]
    pub dormant: &'db AtomicBool,
    pub revisions: &'db C::Revisions,
}

impl<'db, C: Configuration> SlotMetadata<'db, C> {
    pub fn new(table: &'db Table, id: Id) -> Self {
        Self::of(table.get::<Value<C>>(id))
    }

    /// The metadata of the slot `value`.
    pub(super) fn of(value: &'db Value<C>) -> Self {
        Self {
            value,
            generation: &value.generation,
            #[cfg(feature = "persistence")]
            changed: &value.changed,
            #[cfg(feature = "persistence")]
            dormant: &value.dormant,
            revisions: &value.revisions,
        }
    }

    /// The revision that the slot was last held in: none while it is deleted or held by a writer.
    pub fn updated_at(&self) -> Option<Revision> {
        self.value.updated_at()
    }

    pub fn matches(&self, id: Id) -> bool {
        self.generation.load(Ordering::Acquire) == id.generation()
    }

    pub fn existence(&self, id: Id) -> Existence {
        let updated = self.updated_at();
        if !self.matches(id) {
            Existence::Replaced
        } else if updated.is_none() {
            Existence::Deleted
        } else {
            Existence::Exists
        }
    }

    #[cfg(feature = "persistence")]
    pub fn is_dormant(&self, id: Id) -> bool {
        self.matches(id) && self.dormant.load(Ordering::Acquire)
    }

    /// Whether the slot's struct, whichever generation it is, is dormant.
    #[inline(always)]
    pub fn holds_dormant(&self) -> bool {
        #[cfg(feature = "persistence")]
        return self.dormant.load(Ordering::Acquire);
        #[cfg(not(feature = "persistence"))]
        false
    }

    /// Only a layer makes a struct dormant.
    #[cfg(not(feature = "persistence"))]
    #[inline(always)]
    pub fn is_dormant(&self, _id: Id) -> bool {
        false
    }

    pub fn is_present(&self, id: Id) -> bool {
        self.existence(id) == Existence::Exists && !self.is_dormant(id)
    }
}

/// Construction read-locks the slot for this database's actual revision and
/// checks its generation after locking. References cannot outlive that revision.
pub(super) struct ReadSlot<'db, C: Configuration> {
    /// The ingredient of the page the slot is in: what a read of a field names as the dependency, with no ingredient looked up.
    pub ingredient_index: IngredientIndex,
    pub fields: &'db C::Fields<'db>,
    pub revisions: &'db C::Revisions,
    pub durability: Durability,
    #[cfg(feature = "persistence")]
    dormant: &'db AtomicBool,
}

impl<C: Configuration> Clone for ReadSlot<'_, C> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<C: Configuration> Copy for ReadSlot<'_, C> {}

impl<'db, C: Configuration> ReadSlot<'db, C> {
    #[inline]
    pub fn new<Db: Database>(zalsa: &'db Zalsa<Db>, id: Id) -> Option<Self> {
        let (ingredient_index, value) = zalsa.table().get_with_ingredient_index::<Value<C>>(id);
        if !value.matches(id) {
            return None;
        }
        // The read lock excludes field writes, deletion and reuse until the database borrow ends.
        let state = value.state.read(zalsa.current_revision_of_storage()).ok()?;
        // A stale ID may have raced with reuse before the read lock was taken.
        if !value.matches(id) {
            return None;
        }
        Some(Self {
            ingredient_index,
            fields: C::fields_erasure().restore(&state.fields),
            revisions: &value.revisions,
            durability: value.durability.load(),
            #[cfg(feature = "persistence")]
            dormant: &value.dormant,
        })
    }

    /// Whether the struct was not made again by its query since a layer took it out: a read of it
    /// is a read of a struct that is gone, which is said but allowed.
    #[inline(always)]
    pub fn is_dormant(&self) -> bool {
        #[cfg(feature = "persistence")]
        return self.dormant.load(Ordering::Relaxed);
        #[cfg(not(feature = "persistence"))]
        false
    }
}

/// A failed write acquisition never changes the slot's lock or fields.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum WriteSlotError {
    Missing,
    Replaced,
    DeletedOrLocked,
    ReadLocked,
}

/// Owns the transition from an older revision to a write-locked slot. Mutable
/// projections borrow this guard, so publishing or retiring it excludes them.
/// Dropping it without completing leaves the slot locked: a panicking field
/// update must not publish partially updated data to readers.
pub(super) struct WriteSlot<'db, C: Configuration, Db: Database> {
    ingredient: &'db IngredientImpl<C>,
    zalsa: &'db Zalsa<Db>,
    id: Id,
    metadata: SlotMetadata<'db, C>,
    /// The write lock of the slot, which only a successful claim of it has.
    claim: Claim<'db, State<C>>,
}

/// The guard holds the write lock of the slot, which it took after checking the generation (`WriteSlot::new`): no
/// reference to a memo of the slot is live, and none can be made, until it is published or retired.
impl<C: Configuration, Db: Database> crate::table::SlotExclusion for WriteSlot<'_, C, Db> {
    fn slot(&self) -> Id {
        self.id
    }
}

pub(super) struct WriteSlotData<'guard, 'db, C: Configuration> {
    pub fields: &'guard mut C::Fields<'db>,
    pub durability: &'db AtomicDurability,
    pub revisions: &'db C::Revisions,
}

impl<'db, C: Configuration, Db: Database> WriteSlot<'db, C, Db> {
    /// The slot must be one that the ingredient made: it is looked up by the ingredient's index and
    /// its list of memo types, which is what the guard's memo clearing uses, so an id of a slot that is
    /// another ingredient's gets [`WriteSlotError::Missing`]. Retirement relies on the ingredient being
    /// the storage's own, which the `Bound` says: nothing is checked.
    #[inline]
    pub fn new(
        bound: crate::ingredient_cache::Bound<'db, IngredientImpl<C>, Db>,
        id: Id,
    ) -> Result<Self, WriteSlotError> {
        let (ingredient, zalsa) = (bound.ingredient(), bound.zalsa());
        let Some(value) =
            zalsa
                .table()
                .get_of::<Value<C>>(id, ingredient.ingredient_index, &ingredient.columns)
        else {
            return Err(WriteSlotError::Missing);
        };
        let metadata = SlotMetadata::<C>::of(value);
        if !metadata.matches(id) {
            return Err(WriteSlotError::Replaced);
        }
        let claim = value
            .state
            .claim(zalsa.current_revision_of_storage())
            .map_err(|error| match error {
                ClaimError::Held => WriteSlotError::DeletedOrLocked,
                ClaimError::ReadLocked if metadata.matches(id) => WriteSlotError::ReadLocked,
                ClaimError::ReadLocked => WriteSlotError::Replaced,
            })?;
        // The generation is checked again once the slot is held, which is when it cannot change.
        if !metadata.matches(id) {
            claim.give_up();
            return Err(WriteSlotError::Replaced);
        }
        Ok(Self {
            ingredient,
            zalsa,
            id,
            metadata,
            claim,
        })
    }

    pub fn data(&mut self) -> WriteSlotData<'_, 'db, C> {
        // The claim excludes every other access to the contents, and the generation was checked after it was taken. Configuration
        // guarantees that restoring the fields' lifetime is valid.
        let state = self.claim.contents_mut();
        WriteSlotData {
            fields: C::fields_erasure().restore_mut_in(&mut state.fields),
            durability: &self.metadata.value.durability,
            revisions: self.metadata.revisions,
        }
    }

    #[cfg(feature = "persistence")]
    pub fn clone_fields(
        &self,
        cloner: fn(&C::Fields<'static>) -> C::Fields<'static>,
    ) -> C::Fields<'static> {
        cloner(&self.claim.contents().fields)
    }

    /// Wake a dormant struct that its maker made again.
    #[inline(always)]
    pub fn revive(&mut self) {
        #[cfg(feature = "persistence")]
        if self.metadata.dormant.swap(false, Ordering::AcqRel) {
            self.mark_changed();
        }
    }

    /// What a save would write of this slot differs from what was restored.
    #[inline(always)]
    pub fn mark_changed(&self) {
        #[cfg(feature = "persistence")]
        self.metadata.changed.store(true, Ordering::Release);
    }

    pub fn advance_generation(&mut self) -> Option<Id> {
        self.id = self.id.next_generation()?;
        self.metadata
            .generation
            .store(self.id.generation(), Ordering::Release);
        Some(self.id)
    }

    /// Discard this incarnation's memos and the outputs they created.
    pub fn clear_memos(&mut self) {
        let zalsa = self.zalsa;
        let id = self.id;
        // The guard is the claim on the slot's memos, which the write guard of the slot is.
        let columns = &self.ingredient.columns;
        let mut guard = zalsa.table().exclusive_guard(self);
        columns.discard_slot(&mut guard, |ingredient_index, memo| {
            let executor = crate::DatabaseKeyIndex::new(ingredient_index, id);
            zalsa.event(&|| crate::Event::new(crate::EventKind::DidDiscard { key: executor }));
            if let Some(header) = memo.header() {
                header.remove_outputs(zalsa, executor);
            }
        });
    }

    pub fn publish(self) -> Id {
        self.claim.publish(self.zalsa.current_revision_of_storage());
        self.id
    }

    pub fn retire(mut self) {
        self.clear_memos();
        self.mark_changed();
        // Cleanup is complete and the revision stamp remains None. Publishing
        // the free-list entry transfers the sole right to reuse this slot.
        self.ingredient.free_list.push(RetiredSlot {
            id: self.id,
            configuration: std::marker::PhantomData,
        });
    }
}

/// A deleted slot that waits in the free list of its ingredient: only the id, which is all that the list holds. The right to reuse it is
/// a [`FreeSlot`], which the list gives to the ingredient in its own storage (see [`IngredientImpl::pop_free`]).
pub(super) struct RetiredSlot<C: Configuration> {
    id: Id,
    configuration: std::marker::PhantomData<fn() -> C>,
}

/// The sole right to reuse a deleted slot. Only a pop of the free list of an ingredient that is `Bound` to its storage makes one, and it
/// holds that `Bound`: what it is reused in is the ingredient it came out of, in the storage that has the ingredient, so there is no other
/// ingredient or storage to give it, and nothing to check. Consuming it prevents duplicate reuse.
pub(super) struct FreeSlot<'z, C: Configuration, Db: Database> {
    id: Id,
    bound: crate::ingredient_cache::Bound<'z, IngredientImpl<C>, Db>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ReuseSlotError {
    InvalidSlot,
    InvalidReplacement,
}

#[cfg(feature = "persistence")]
#[derive(Debug, PartialEq, Eq)]
pub(super) enum RestoreSlotError {
    PageOutOfRange,
    PageFull,
    PageOfOtherType,
    OutOfOrder(Id),
}

impl<C: Configuration> RetiredSlot<C> {
    /// The right to reuse this slot in `bound`'s ingredient, which the list that held it is the free list of.
    pub(super) fn into_free<'z, Db: Database>(
        self,
        bound: crate::ingredient_cache::Bound<'z, IngredientImpl<C>, Db>,
    ) -> FreeSlot<'z, C, Db> {
        FreeSlot { id: self.id, bound }
    }

    /// Initialize a fresh restored slot before minting any reuse capability.
    /// Accepting the value by ownership and allocating it here prevents callers
    /// from constructing multiple capabilities for an existing deleted ID.
    #[cfg(feature = "persistence")]
    pub fn restore(
        ingredient: &mut IngredientImpl<C>,
        zalsa: &mut crate::zalsa::Decoding<'_>,
        id: Id,
        value: Value<C>,
    ) -> Result<(), RestoreSlotError> {
        let deleted = value.updated_at().is_none();
        let (allocated, _) = zalsa
            .table_mut()
            .allocate_restored::<Value<C>>(id, value)
            .map_err(|error| match error {
                RestoreAllocationError::OutOfRange => RestoreSlotError::PageOutOfRange,
                RestoreAllocationError::Full => RestoreSlotError::PageFull,
                RestoreAllocationError::OtherType => RestoreSlotError::PageOfOtherType,
            })?;
        if allocated.index() != id.index() {
            return Err(RestoreSlotError::OutOfOrder(allocated.erase()));
        }
        if deleted {
            ingredient.free_list.push(Self {
                id,
                configuration: std::marker::PhantomData,
            });
        }
        Ok(())
    }
}

impl<C: Configuration, Db: Database> FreeSlot<'_, C, Db> {
    pub fn retired_id(&self) -> Id {
        self.id
    }

    pub fn next_id(&self) -> Option<Id> {
        self.id.next_generation()
    }

    /// Put `replacement` in this free slot, of the ingredient that it came out of the free list of.
    pub fn reuse(self, replacement: Value<C>) -> Result<Id, ReuseSlotError> {
        let ingredient = self.bound.ingredient();
        let zalsa = self.bound.zalsa();
        // One checked lookup: the slot is initialized and belongs to this ingredient, so it
        // holds a `Value<C>`.
        let Some(value) = zalsa.table().get_of::<Value<C>>(
            self.id,
            ingredient.ingredient_index,
            &ingredient.columns,
        ) else {
            return Err(ReuseSlotError::InvalidSlot);
        };
        if !value.matches(self.id) || value.updated_at().is_some() {
            return Err(ReuseSlotError::InvalidSlot);
        }
        let id = self.next_id().ok_or(ReuseSlotError::InvalidReplacement)?;
        if replacement.generation.load(Ordering::Acquire) != id.generation()
            || replacement.updated_at() != Some(zalsa.current_revision())
        {
            return Err(ReuseSlotError::InvalidReplacement);
        }
        // This unique right came from completed retirement or exclusive initialization. It binds this deleted incarnation to its
        // storage, excluding field/memo borrowers and competing reuse.
        let mut claim = value
            .state
            .claim_deleted(ReuseRight::of(&self))
            .map_err(|_| ReuseSlotError::InvalidSlot)?;
        let Value {
            revisions: new_revisions,
            durability: new_durability,
            state: new_state,
            ..
        } = replacement;
        let (_, new_state) = new_state.into_parts();
        *claim.contents_mut() = new_state;
        value.durability.store(new_durability.load());
        for index in 0..C::TRACKED_FIELD_INDICES.len() {
            value.revisions[index].store(new_revisions[index].load());
        }
        value.generation.store(id.generation(), Ordering::Release);
        #[cfg(feature = "persistence")]
        {
            value.changed.store(true, Ordering::Release);
            value.dormant.store(false, Ordering::Release);
        }
        // Publish only after every protected field has been initialized.
        claim.publish(zalsa.current_revision_of_storage());
        Ok(id)
    }
}
