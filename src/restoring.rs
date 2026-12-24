//! The proof that a value is being restored into a memo or the fields of an interned value.
//!
//! A memo that holds a handle is kept right by the collection's walk of the memos, which finds the handles
//! that each [`Trace`](crate::Trace)s. A value that is read back from what was saved builds its handles as it
//! is decoded, and is then the value of a memo, so the walk finds them from there. [`Restoring`] is what the
//! decoding code is given to say so: it can be made only while salsa is decoding a memo's value, so a
//! handle that is made with it is one that a memo is about to hold. It says which storage the value is restored into, which is
//! the one that the handles are of.

use std::cell::Cell;
use std::marker::PhantomData;

use crate::database::Epoch;

thread_local! {
    static DECODING: Cell<Option<Epoch>> = const { Cell::new(None) };
}

/// Evidence that the value that is being decoded on this thread is the value of a memo, or the fields of an
/// interned value: the walk of the database says the handles of both.
///
/// It is not `Send`: it says something of the thread that made it.
#[derive(Clone, Copy)]
pub struct Restoring(Epoch, PhantomData<*const ()>);

impl Restoring {
    /// The evidence, while a memo's value is decoded on this thread, and `None` anywhere else.
    pub fn current() -> Option<Self> {
        DECODING
            .with(Cell::get)
            .map(|epoch| Self(epoch, PhantomData))
    }

    /// The storage that what is decoded is restored into.
    #[doc(hidden)]
    pub fn epoch(self) -> Epoch {
        self.0
    }
}

/// For as long as it is held, [`Restoring::current`] gives the evidence.
#[must_use = "the evidence is given for as long as this is held"]
pub(crate) struct Decoding(Option<Epoch>);

impl Decoding {
    /// A value that the walk of the memos keeps is decoded, into the storage of `epoch`.
    pub(crate) fn of_a_value_the_walk_keeps(epoch: Epoch) -> Self {
        Self(DECODING.with(|it| it.replace(Some(epoch))))
    }

    /// The slots of a struct ingredient are being restored into the storage of `epoch`: the saved state has the structs that their fields
    /// name, which it kept as it saved them.
    pub(crate) fn of_the_slots_of_a_saved_state(epoch: Epoch) -> Self {
        Self(DECODING.with(|it| it.replace(Some(epoch))))
    }
}

impl Drop for Decoding {
    fn drop(&mut self) {
        // The thread may be ending: then there is nothing to put back.
        let _ = DECODING.try_with(|it| it.set(self.0));
    }
}
