//! The proof that a value is being restored into a memo or the fields of an interned value.
//!
//! A memo that holds a handle is kept right by the collection's walk of the memos, which finds the handles
//! that each [`Trace`](crate::Trace)s. A value that is read back from what was saved builds its handles as it
//! is decoded, and is then the value of a memo, so the walk finds them from there. [`Restoring`] is what the
//! decoding code is given to say so: it is made only by the reader a restore decodes with ([`RowReader::evidence`]
//! (crate::RowReader)), so a handle that is made with it is one that a memo is about to hold. There is one storage
//! in the process, so the storage that the handles are of is not said.

use std::marker::PhantomData;

/// Evidence that the value that is being decoded is the value of a memo, or the fields of an interned value: the walk of the database
/// says the handles of both.
///
/// It is not `Send`: it says something of the thread that made it.
#[derive(Clone, Copy)]
pub struct Restoring(PhantomData<*const ()>);

impl Restoring {
    /// The evidence of a reader that a restore made: the reader says that a value read with it is the value of a memo, or the fields of an
    /// interned value, which the walk of the database finds the handles of.
    pub(crate) const fn of_a_reader() -> Self {
        Self(PhantomData)
    }
}
