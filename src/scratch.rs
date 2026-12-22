//! What a database handle keeps for a stretch of the database, one typed place for each kind the database names.
//!
//! The kinds are a closed list, written on the database (`#[salsa::db(.., scratch(A, B))]`), as its jars are: each is a field of the
//! handle's storage, reached through `HasScratch<S>`, which the database has for the kinds that it names and for no other. There is no
//! table of kinds to search, no type that is checked when a value is taken, and a kind that the database does not name is refused when
//! the code is built.

use std::cell::Cell;

/// A kind of value that a handle keeps while the database is not reached by mutable access, and that what borrows the database may
/// use: a cache of what is interned outside the database, say.
///
/// `At<'db>` is that value as it is for the borrow `'db` of the database. It is made fresh (`Default`) when the handle first asks, and
/// again after the database was reached by mutable access (a new revision, or [`Database::exclusive`](crate::Database::exclusive)),
/// which is when what `'db` values refer to may have been freed. [`ScratchExt::with_scratch`](crate::ScratchExt::with_scratch) is the
/// only way to it.
pub trait Scratch: 'static {
    /// The value, for a borrow of the database that lasts `'db`.
    type At<'db>: Default + Send;
}

/// The place of a kind of scratch in a handle: the value, and the epoch it was made in.
pub struct ScratchCell<S: Scratch> {
    /// The epoch of the value: it is the same only while no mutable access has been had (see `Zalsa::scratch_epoch`). No epoch is
    /// `u64::MAX`, so a cell that was never used is of an epoch that ended.
    epoch: Cell<u64>,
    /// A value for `'static`, which is what it is stored as. It is out of the cell while a call of [`Self::with`] has it: a cell with no
    /// value, in the epoch that it is asked in, is one that a call has, and a second call cannot have it, since it is borrowed mutably.
    value: Cell<Option<Box<S::At<'static>>>>,
}

impl<S: Scratch> Default for ScratchCell<S> {
    fn default() -> Self {
        Self {
            epoch: Cell::new(u64::MAX),
            value: Cell::new(None),
        }
    }
}

/// Puts the value back when the call that had it is over, by return or by unwinding.
struct Returned<'a, S: Scratch> {
    cell: &'a ScratchCell<S>,
    value: Option<Box<S::At<'static>>>,
}

impl<S: Scratch> Drop for Returned<'_, S> {
    fn drop(&mut self) {
        self.cell.value.set(self.value.take());
    }
}

impl<S: Scratch> ScratchCell<S> {
    /// Runs `f` with the value, for the borrow `'db` of the database whose epoch is `epoch`.
    ///
    /// # Panics
    ///
    /// If `f` asks for the same kind of scratch again.
    #[inline]
    pub(crate) fn with<'db, R>(&self, epoch: u64, f: impl FnOnce(&mut S::At<'db>) -> R) -> R {
        let kept = self.value.take();
        let value = if self.epoch.get() == epoch {
            kept.expect("this scratch is already in use")
        } else {
            self.epoch.set(epoch);
            // A value of an epoch that ended is replaced, and is dropped here: nothing of it is used again.
            kept.map_or_else(Box::default, |mut old| {
                *old = Default::default();
                old
            })
        };
        let mut returned = Returned {
            cell: self,
            value: Some(value),
        };
        let Some(value) = returned.value.as_deref_mut() else {
            // `value` was just put there.
            return f(&mut S::At::<'db>::default());
        };
        // SAFETY: `At<'static>` and `At<'db>` are one type, apart from the lifetime. The value was made, or reset, in the epoch of the
        // database, which ends when the database is reached by mutable access, and `'db` (a borrow of it) excludes that while `f` runs:
        // whatever `f` puts in the value that is of `'db` is gone, with the value, before anything that it refers to is freed. The value
        // is out of its cell until `f` is done, and an empty cell refuses a second call, so this is the only reference to it.
        let value = unsafe { &mut *std::ptr::from_mut(value).cast::<S::At<'db>>() };
        f(value)
    }
}

/// A database that names the scratch kind `S`: the place of the kind in its handle's storage.
pub trait HasScratch<S: Scratch>: crate::Database {
    fn scratch_cell(&self) -> &ScratchCell<S>;
}
