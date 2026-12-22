//! What a tracked struct's slot protects with its revision stamp, and the one place that the protection is.
//!
//! A slot's fields are read by shared reference for the whole revision and replaced, when the struct is made again, by a mutable one.
//! What says which of them there may be is the revision stamp: a stamp that is the current revision is a read lock that holds until the
//! revision ends, a stamp that is none is a write lock (or a slot that was deleted, which is a write lock that nothing releases until the
//! slot is reused), and any other stamp is a slot that no one holds.
//!
//! The stamp and what it protects are one value, so the way to the contents is the way past the stamp: [`Protected::read`] and
//! [`Protected::claim`] are the only ways in, and each takes the lock its reference is for. The references are not checked at
//! each use. They are shown by the guard that a lock made.

use std::cell::UnsafeCell;

use crate::Gone;
use crate::revision::{OptionalAtomicRevision, Revision};
use crate::zalsa::CurrentRevision;

/// `T`, and the revision stamp that is its lock.
pub(super) struct Protected<T> {
    stamp: OptionalAtomicRevision,
    contents: UnsafeCell<T>,
}

// SAFETY: A shared reference to the contents is made only while the stamp is the current revision, and an exclusive one only by the
// holder of the stamp's none, which the one that took it holds alone: at no time are there both, in this or another thread.
unsafe impl<T: Send + Sync> Sync for Protected<T> {}

/// Why a slot cannot be claimed to be written.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum ClaimError {
    /// The slot is deleted, or another writer holds it.
    Held,
    /// The slot was read in this revision, so its fields are not to change in it.
    ReadLocked,
}

/// The sole right to reuse a deleted slot, which is made when the slot was deleted and handed on by the list that holds it.
pub(super) struct ReuseRight(());

impl ReuseRight {
    /// The right that the holder of a free slot has: the list that it came out of gave it to no one else.
    pub(super) fn of<C: super::Configuration, Db: crate::Database>(
        _free: &super::slot::FreeSlot<'_, C, Db>,
    ) -> Self {
        Self(())
    }
}

impl<T> Protected<T> {
    pub(super) fn new(stamp: Option<Revision>, contents: T) -> Self {
        Self {
            stamp: OptionalAtomicRevision::new(stamp),
            contents: UnsafeCell::new(contents),
        }
    }

    /// The stamp: the revision that the slot was last held in, and none while it is deleted or held by a writer.
    #[inline]
    pub(super) fn stamp(&self) -> Option<Revision> {
        self.stamp.load()
    }

    /// The contents of the slot, to read for as long as the borrow of the table that it is in: the slot is read-locked for the
    /// revision, which a borrow of the storage does not let end. A deleted or write-locked slot has none to give.
    #[inline]
    pub(super) fn read(&self, current: CurrentRevision) -> Result<&T, Gone> {
        let current = current.revision();
        if self.stamp.load() != Some(current) {
            self.lock_for(current)?;
        }
        // SAFETY: The stamp is `current`, which is a read lock: it is taken from an older revision only, so no writer holds the slot
        // (a writer holds it as none), and no writer can until the revision is over, which needs the storage exclusively. The borrow
        // of `self` is of the table, which is borrowed shared from the storage.
        Ok(unsafe { &*self.contents.get() })
    }

    #[cold]
    fn lock_for(&self, current: Revision) -> Result<(), Gone> {
        loop {
            match self.stamp.load() {
                None => return Err(Gone::Deleted),
                // The read lock was taken by someone else, so this one is too.
                Some(r) if r == current => return Ok(()),
                Some(r) => {
                    if self.stamp.compare_exchange(Some(r), Some(current)).is_ok() {
                        return Ok(());
                    }
                }
            }
        }
    }

    /// Hold the slot to write it: its stamp becomes none, which keeps readers out, unless it was read in `current`.
    #[inline]
    pub(super) fn claim(&self, current: CurrentRevision) -> Result<Claim<'_, T>, ClaimError> {
        let current = current.revision();
        loop {
            let held = self.stamp.load().ok_or(ClaimError::Held)?;
            if held == current {
                return Err(ClaimError::ReadLocked);
            }
            // A reader that wins the race keeps its read lock: the stamp is exchanged, never overwritten.
            if self.stamp.compare_exchange(Some(held), None).is_ok() {
                return Ok(Claim {
                    slot: self,
                    held: Some(held),
                });
            }
        }
    }

    /// Hold a deleted slot to reuse it. The right is the proof that no one else holds it, which the stamp being none cannot say.
    pub(super) fn claim_deleted(&self, right: ReuseRight) -> Result<Claim<'_, T>, ClaimError> {
        let ReuseRight(()) = right;
        if self.stamp.load().is_some() {
            return Err(ClaimError::Held);
        }
        Ok(Claim {
            slot: self,
            held: None,
        })
    }

    /// The contents, for as long as the token is held, which is what says that no one writes them: it is not a read lock, and it
    /// does not change the stamp, so that what looks at a slot (a save, an inspection) leaves it as it was.
    #[cfg(any(feature = "persistence", feature = "salsa_unstable"))]
    #[inline]
    pub(super) fn peek<'a>(&'a self, _quiet: &'a impl crate::table::Quiescent) -> &'a T {
        // SAFETY: A `Quiescent` is held only while nothing writes any slot (it excludes query execution and slot reuse), so there is
        // no exclusive reference to the contents, and none is made while the token, which the borrow is of, is held.
        unsafe { &*self.contents.get() }
    }

    /// The contents, to change, while the token is held: it is the exclusive borrow of the table, so there is no other reference to any slot.
    #[cfg(feature = "persistence")]
    pub(super) fn exclusive<'a>(
        &'a self,
        _exclusive: &'a mut impl crate::table::Exclusive,
    ) -> &'a mut T {
        // SAFETY: An `Exclusive` is held only while the table is borrowed exclusively, which no reference to a slot's contents outlives.
        unsafe { &mut *self.contents.get() }
    }

    /// The contents, and what they were stamped with, of a slot that is given up.
    pub(super) fn into_parts(self) -> (Option<Revision>, T) {
        (self.stamp.load(), self.contents.into_inner())
    }
}

/// The write lock of a slot: the contents, to read and to change, until it is published, or given up.
///
/// Dropped, it leaves the slot locked: an update that was cut short must not be seen by readers.
pub(super) struct Claim<'a, T> {
    slot: &'a Protected<T>,
    /// The stamp that the slot had, to put back if the claim is given up.
    held: Option<Revision>,
}

impl<T> Claim<'_, T> {
    #[cfg(feature = "persistence")]
    #[inline]
    pub(super) fn contents(&self) -> &T {
        // SAFETY: The stamp is none because of this claim, which is the only one: there is no other reference to the contents.
        unsafe { &*self.slot.contents.get() }
    }

    #[inline]
    pub(super) fn contents_mut(&mut self) -> &mut T {
        // SAFETY: As `contents`, and the borrow of the claim is exclusive.
        unsafe { &mut *self.slot.contents.get() }
    }

    /// Let the contents be read in `current`, which the write of them was for.
    pub(super) fn publish(self, current: CurrentRevision) {
        self.slot
            .stamp
            .compare_exchange(None, Some(current.revision()))
            .expect("the claim holds the slot's lock");
    }

    /// Put the stamp back as it was: nothing was changed.
    pub(super) fn give_up(self) {
        self.slot
            .stamp
            .compare_exchange(None, self.held)
            .expect("the claim holds the slot's lock");
    }
}
