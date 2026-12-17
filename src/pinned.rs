//! Values that a table keeps by a count, and the one rule by which a collection keeps them.
//!
//! A table of interned values holds one count of each (its entry), and whatever holds the value holds another. A
//! collection frees an entry, and what it reaches, only when nothing else holds a count of it. The rule is made
//! here, with the type that holds the count, so that what a holder says (`Pinned::held`) is true by how the two are
//! written and not by what a caller says of them:
//!
//! - [`Pinned`] is a holder: it is made by taking a count of an entry ([`Pinned::of_entry`], or a clone of a holder),
//!   so it is a count that the entry does not have.
//! - [`retain`] is the only way to decide whether to free an entry, and it frees nothing that a [`Pinned`] holds.
//!   A holder is a root of the collection: [`is_pinned`] says so, which is what a walk marks from.

use std::ffi::c_void;

use triomphe::{Arc, ThinArc};

use crate::Held;

mod sealed {
    pub trait Sealed {}
}

/// A shared pointer whose count a table and its holders share: [`Arc`] and [`ThinArc`]. It is sealed, so what it says of
/// the counts is what is written here.
pub trait Shared: sealed::Sealed + Clone {
    /// What [`Self::from_raw`] takes back.
    type Raw: Copy;

    /// How many counts there are of the value: the table's entry, and each holder.
    fn count(&self) -> usize;

    /// Where the value is.
    fn address(&self) -> usize;

    /// The pointer of `arc` taken back.
    ///
    /// # Safety
    ///
    /// `raw` must come from `into_raw` of a count that the caller owns, which this takes over.
    unsafe fn from_raw(raw: Self::Raw) -> Self;
}

impl<T: ?Sized> sealed::Sealed for Arc<T> {}

impl<T: ?Sized> Shared for Arc<T> {
    type Raw = *const T;

    #[inline]
    fn count(&self) -> usize {
        Arc::count(self)
    }

    #[inline]
    fn address(&self) -> usize {
        Arc::as_ptr(self).addr()
    }

    #[inline]
    unsafe fn from_raw(raw: *const T) -> Self {
        // SAFETY: By the contract.
        unsafe { Arc::from_raw(raw) }
    }
}

impl<H, S> sealed::Sealed for ThinArc<H, S> {}

impl<H, S> Shared for ThinArc<H, S> {
    type Raw = *const c_void;

    #[inline]
    fn count(&self) -> usize {
        ThinArc::strong_count(self)
    }

    #[inline]
    fn address(&self) -> usize {
        ThinArc::as_ptr(self).addr()
    }

    #[inline]
    unsafe fn from_raw(raw: *const c_void) -> Self {
        // SAFETY: By the contract.
        unsafe { ThinArc::from_raw(raw) }
    }
}

/// A holder of a count of the value that a table keeps an entry of.
///
/// While it exists the entry has a count that is not the table's, so [`is_pinned`] says that it is held and [`retain`]
/// keeps it. What it says of the value is so for as long as it is borrowed: the value is alive for that long.
pub struct Pinned<A: Shared> {
    arc: A,
}

impl<A: Shared> Pinned<A> {
    /// A holder of a new count of the value that `entry` is the table's count of.
    #[inline]
    pub fn of_entry(entry: &A) -> Self {
        Self { arc: entry.clone() }
    }

    /// The count that this holds.
    #[inline]
    pub fn arc(&self) -> &A {
        &self.arc
    }

    /// The evidence that the value is alive for as long as this is borrowed, and that a collection that walks
    /// from what it keeps keeps what the value reaches: this is held by a count, and a held entry is a root.
    #[inline]
    pub fn held(&self) -> Held<'_> {
        Held::pinned()
    }

    /// A holder that takes over the count that `raw` stands for.
    ///
    /// # Safety
    ///
    /// `raw` must come from `into_raw` of a count that the caller owns: a holder's, and not an entry's.
    #[inline]
    pub unsafe fn from_raw(raw: A::Raw) -> Self {
        // SAFETY: By the contract: `raw` is a count that is owned, which this takes over.
        let arc = unsafe { A::from_raw(raw) };
        Self { arc }
    }
}

impl<A: Shared> Clone for Pinned<A> {
    #[inline]
    fn clone(&self) -> Self {
        Self {
            arc: self.arc.clone(),
        }
    }
}

/// Whether something other than the table holds a count of `entry`: it is a root of a collection, which keeps it
/// and what it reaches.
#[inline]
pub fn is_pinned<A: Shared>(entry: &A) -> bool {
    entry.count() > 1
}

/// An entry that nothing holds.
pub struct Unheld<'a, A: Shared> {
    entry: &'a A,
}

impl<A: Shared> Unheld<'_, A> {
    /// Where the value is, which is what a walk names a value by.
    #[inline]
    pub fn address(&self) -> usize {
        self.entry.address()
    }
}

/// Whether the collection keeps `entry`, of a table that is locked for writing: an entry that a [`Pinned`] holds is
/// kept, and for one that nothing holds, `reached` says whether a walk reached it. It is the only way to free an
/// entry, so what is held is never freed.
///
/// `_sole` is the proof that an entry that nothing holds cannot become held while it is decided: no other database
/// exists and none can be made, and the one that does is exclusively borrowed, so nothing makes a holder from a value
/// that it does not hold.
#[inline]
pub fn retain<A: Shared>(
    entry: &A,
    _sole: &crate::Sole<'_>,
    reached: impl FnOnce(Unheld<'_, A>) -> bool,
) -> bool {
    is_pinned(entry) || reached(Unheld { entry })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_held_entry_is_kept_and_an_unheld_one_is_decided_by_the_walk() {
        let mut database = crate::DatabaseImpl::new();
        let exclusive = crate::Database::exclusive(&mut database);
        let sole = exclusive.sole().expect("the only database");
        let entry = Arc::new(7u32);
        assert!(!is_pinned(&entry));
        assert!(retain(&entry, &sole, |_| true));
        assert!(!retain(&entry, &sole, |_| false));

        let holder = Pinned::of_entry(&entry);
        assert!(is_pinned(&entry));
        assert!(retain(&entry, &sole, |_| unreachable!(
            "a held entry is not asked of the walk"
        )));
        let second = holder.clone();
        drop(holder);
        assert!(retain(&entry, &sole, |_| unreachable!(
            "a clone of a holder still holds"
        )));
        drop(second);
        assert!(!retain(&entry, &sole, |_| false));
    }
}
