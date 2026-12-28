//! The proof that what a memo holds in the pools of its storage can be read.
//!
//! A memo that is published holds, besides its words, a tag for the lists in the pools of the storage it was made in (its edges, and its
//! extra header: see `wishing_tree`). The tag is an index, and an index means something only beside the pool it indexes. A reader gets
//! the pool from the one thing it already has to hold to read a memo: the borrow of the storage. [`Reading`] is that borrow, taken once
//! for a fetch, a verify or an execute and passed to what reads, so that a reader cannot be called without the storage the memo's lists
//! are in, and no reader looks for it.
//!
//! The brand is the storage's: a `Reading` of one storage is not accepted for a memo of another (see `Zalsa::reading`).
use std::marker::PhantomData;

/// The storage `'z` is borrowed shared, so its pools are not changed but by granting and publishing, which no reader of a published list
/// sees. Copy, and as large as nothing.
#[derive(Clone, Copy)]
pub struct Reading<'z> {
    _storage: PhantomData<&'z ()>,
}

impl<Db: crate::Database> crate::zalsa::Zalsa<Db> {
    /// The proof that this storage's pools can be read, for as long as the storage is borrowed.
    #[inline(always)]
    pub(crate) const fn reading(&self) -> Reading<'_> {
        Reading {
            _storage: PhantomData,
        }
    }
}
