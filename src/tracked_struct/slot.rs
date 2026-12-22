//! Projections that leave the mutable contents of a tracked slot unborrowed.

use crate::Database;
use std::sync::atomic::AtomicBool;
use crate::storage_layout::Jars;
use std::sync::atomic::{AtomicU32, Ordering};

use super::{Configuration, IngredientImpl, Value};
use crate::revision::OptionalAtomicRevision;
#[cfg(feature = "persistence")]
use crate::table::RestoreAllocationError;
use crate::table::{SlotPtr, Table};
use crate::zalsa::Zalsa;
use crate::{Durability, Existence, Id, IngredientIndex};

/// These atomic objects and the revision array stay in place until the table
/// drops. Slot reuse updates their contents without replacing their storage.
pub(super) struct SlotMetadata<'db, C: Configuration> {
    pub updated_at: &'db OptionalAtomicRevision,
    pub generation: &'db AtomicU32,
    #[cfg(feature = "persistence")]
    pub changed: &'db AtomicBool,
    #[cfg(feature = "persistence")]
    pub dormant: &'db AtomicBool,
    pub revisions: &'db C::Revisions,
}

impl<'db, C: Configuration> SlotMetadata<'db, C> {
    pub fn new(table: &'db Table, id: Id) -> Self {
        Self::of(table.get_raw::<Value<C>>(id))
    }

    /// The metadata of the slot `data` points to.
    pub(super) fn of(data: SlotPtr<'db, Value<C>>) -> Self {
        let data = data.as_ptr();
        // SAFETY: `data` is an initialized slot of this type that lives for `'db`, which is what a `SlotPtr` says. These
        // fields are never exclusively borrowed or replaced during shared database access,
        // including deletion and free-list reuse.
        unsafe {
            Self {
                updated_at: &(*data).updated_at,
                generation: &(*data).generation,
                #[cfg(feature = "persistence")]
                changed: &(*data).changed,
                #[cfg(feature = "persistence")]
                dormant: &(*data).dormant,
                revisions: &(*data).revisions,
            }
        }
    }

    pub fn matches(&self, id: Id) -> bool {
        self.generation.load(Ordering::Acquire) == id.generation()
    }

    pub fn existence(&self, id: Id) -> Existence {
        let updated = self.updated_at.load();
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
        let (ingredient_index, data) = zalsa.table().get_raw_with_ingredient_index::<Value<C>>(id);
        let metadata = SlotMetadata::<C>::of(data);
        let data = data.as_ptr();
        if !metadata.matches(id) {
            return None;
        }
        loop {
            let updated = metadata.updated_at.load()?;
            if updated == zalsa.current_revision()
                || metadata
                    .updated_at
                    .compare_exchange(Some(updated), Some(zalsa.current_revision()))
                    .is_ok()
            {
                break;
            }
        }
        // A stale ID may have raced with reuse before the read lock was taken.
        if !metadata.matches(id) {
            return None;
        }
        // SAFETY: The revision read lock excludes field writes, deletion and
        // reuse until the database borrow ends. Configuration guarantees lifetime
        // restoration. Project only the protected fields, never the whole slot.
        Some(unsafe {
            Self {
                ingredient_index,
                fields: C::fields_erasure().restore(&(*data).fields),
                revisions: metadata.revisions,
                durability: (*data).durability,
                #[cfg(feature = "persistence")]
                dormant: metadata.dormant,
            }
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
    data: *mut Value<C>,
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
    pub durability: &'guard mut Durability,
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
        let Some(data) = zalsa.table().get_raw_of::<Value<C>>(
            id,
            ingredient.ingredient_index,
            &ingredient.columns,
        ) else {
            return Err(WriteSlotError::Missing);
        };
        let metadata = SlotMetadata::<C>::of(data);
        let data = data.as_ptr();
        loop {
            if !metadata.matches(id) {
                return Err(WriteSlotError::Replaced);
            }
            let last_updated = metadata
                .updated_at
                .load()
                .ok_or(WriteSlotError::DeletedOrLocked)?;
            if last_updated == zalsa.current_revision() {
                return Err(if metadata.matches(id) {
                    WriteSlotError::ReadLocked
                } else {
                    WriteSlotError::Replaced
                });
            }
            // A reader winning the race keeps its revision read lock. Never
            // overwrite that lock with an unconditional swap before checking it.
            if metadata
                .updated_at
                .compare_exchange(Some(last_updated), None)
                .is_err()
            {
                continue;
            }
            if !metadata.matches(id) {
                metadata
                    .updated_at
                    .compare_exchange(None, Some(last_updated))
                    .unwrap();
                return Err(WriteSlotError::Replaced);
            }
            return Ok(Self {
                ingredient,
                zalsa,
                id,
                metadata,
                data,
            });
        }
    }

    pub fn data(&mut self) -> WriteSlotData<'_, 'db, C> {
        // SAFETY: Construction claimed the slot for this ingredient and checked
        // its generation after acquiring the write lock. No fields or memos can
        // be read until this guard publishes. Atomic metadata stays in place.
        // Configuration guarantees that restoring the fields' lifetime is valid.
        unsafe {
            WriteSlotData {
                fields: C::fields_erasure().restore_mut(&mut (*self.data).fields),
                durability: &mut (*self.data).durability,
                revisions: self.metadata.revisions,
            }
        }
    }

    #[cfg(feature = "persistence")]
    pub fn clone_fields(
        &self,
        cloner: fn(&C::Fields<'static>) -> C::Fields<'static>,
    ) -> C::Fields<'static> {
        // SAFETY: The write lock excludes other field access, and this shared
        // guard borrow excludes mutable projections obtained through `data`.
        cloner(unsafe { &(*self.data).fields })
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
        self.metadata
            .updated_at
            .compare_exchange(None, Some(self.zalsa.current_revision()))
            .expect("the write guard owns this slot's lock");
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
        let deleted = value.updated_at.load().is_none();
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
        let Some(data) = zalsa.table().get_raw_of::<Value<C>>(
            self.id,
            ingredient.ingredient_index,
            &ingredient.columns,
        ) else {
            return Err(ReuseSlotError::InvalidSlot);
        };
        let metadata = SlotMetadata::<C>::of(data);
        let data = data.as_ptr();
        if !metadata.matches(self.id) || metadata.updated_at.load().is_some() {
            return Err(ReuseSlotError::InvalidSlot);
        }
        let id = self.next_id().ok_or(ReuseSlotError::InvalidReplacement)?;
        if replacement.generation.load(Ordering::Acquire) != id.generation()
            || replacement.updated_at.load() != Some(zalsa.current_revision())
        {
            return Err(ReuseSlotError::InvalidReplacement);
        }
        // SAFETY: This unique capability came from completed retirement or
        // exclusive initialization. It binds this deleted incarnation to its
        // storage, excluding field/memo borrowers and competing reuse. Project
        // individual fields so shared atomic metadata remains borrowed in place.
        unsafe {
            #[cfg(feature = "persistence")]
            {
                (*data).identity = replacement.identity;
            }
            (*data).durability = replacement.durability;
            (*data).fields = replacement.fields;
        }
        for index in 0..C::TRACKED_FIELD_INDICES.len() {
            metadata.revisions[index].store(replacement.revisions[index].load());
        }
        metadata
            .generation
            .store(id.generation(), Ordering::Release);
        #[cfg(feature = "persistence")]
        {
            metadata.changed.store(true, Ordering::Release);
            metadata.dormant.store(false, Ordering::Release);
        }
        // Publish only after every protected field has been initialized.
        metadata
            .updated_at
            .compare_exchange(None, Some(zalsa.current_revision()))
            .expect("the free-slot owner excludes writers");
        Ok(id)
    }
}
