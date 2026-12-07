//! Projections that leave the mutable contents of a tracked slot unborrowed.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use super::{Configuration, Value};
use crate::revision::OptionalAtomicRevision;
use crate::table::Table;
use crate::zalsa::Zalsa;
use crate::{Durability, Existence, Id};

/// These atomic objects and the revision array stay in place until the table
/// drops. Slot reuse updates their contents without replacing their storage.
pub(super) struct SlotMetadata<'db, C: Configuration> {
    pub updated_at: &'db OptionalAtomicRevision,
    pub generation: &'db AtomicU32,
    pub changed: &'db AtomicBool,
    pub dormant: &'db AtomicBool,
    pub revisions: &'db C::Revisions,
}

impl<'db, C: Configuration> SlotMetadata<'db, C> {
    pub fn new(table: &'db Table, id: Id) -> Self {
        assert!(
            table.initialized_ingredient_index(id).is_some(),
            "uninitialized tracked slot {id:?}"
        );
        // The table checks the page's concrete type before returning its pointer.
        let data = table.get_raw::<Value<C>>(id);
        // SAFETY: The slot is initialized with this type and lives for the table
        // borrow. These fields are never exclusively borrowed or replaced during
        // shared database access, including deletion and free-list reuse.
        unsafe {
            Self {
                updated_at: &(*data).updated_at,
                generation: &(*data).generation,
                changed: &(*data).changed,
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

    pub fn is_dormant(&self, id: Id) -> bool {
        self.matches(id) && self.dormant.load(Ordering::Acquire)
    }

    pub fn is_present(&self, id: Id) -> bool {
        self.existence(id) == Existence::Exists && !self.is_dormant(id)
    }
}

/// Construction read-locks the slot for this database's actual revision and
/// checks its generation after locking. References cannot outlive that revision.
pub(super) struct ReadSlot<'db, C: Configuration> {
    pub fields: &'db C::Fields<'db>,
    pub revisions: &'db C::Revisions,
    pub durability: Durability,
}

impl<'db, C: Configuration> ReadSlot<'db, C> {
    pub fn new(zalsa: &'db Zalsa, id: Id) -> Option<Self> {
        let metadata = SlotMetadata::<C>::new(zalsa.table(), id);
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
        let data = zalsa.table().get_raw::<Value<C>>(id);
        // SAFETY: The revision read lock excludes field writes, deletion and
        // reuse until the database borrow ends. Configuration guarantees lifetime
        // restoration. Project only the protected fields, never the whole slot.
        Some(unsafe {
            Self {
                fields: std::mem::transmute::<&C::Fields<'static>, &C::Fields<'db>>(
                    &(*data).fields,
                ),
                revisions: metadata.revisions,
                durability: (*data).durability,
            }
        })
    }
}
