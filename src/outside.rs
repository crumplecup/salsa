//! That the holder is not in a query, as a value.
//!
//! What opens a session takes an [`Outside`] exclusively, and only borrows the database shared, so what was made of the database
//! (a struct's handle) stands while sessions come and go. An `Outside` is born with a storage ([`Storage::open`](crate::Storage::open)),
//! and more are made only from one that is held ([`Outside::another`]). A query is given its database shared and no `Outside`: a
//! clone of the database is another handle and comes with none.

use std::marker::PhantomData;

use crate::{Cancelled, Database, Session};

/// Proof that the holder is outside every query of the database `Db`. It has no size and is not copied.
pub struct Outside<Db>(PhantomData<fn() -> Db>);

impl<Db> Outside<Db> {
    /// The first of a storage, which only the storage's own making gives.
    pub(crate) fn born() -> Self {
        Self(PhantomData)
    }

    /// Another, for another thread of the same storage.
    pub fn another(&mut self) -> Self {
        Self(PhantomData)
    }

    /// Runs `job` with a session on `db`, which is attached to this thread for as long. What is given back is the result of the job,
    /// or the cancellation that ended it: see [`with_session`](crate::with_session), which this replaces.
    pub fn session<'s, D, R>(
        &mut self,
        db: &'s D,
        job: impl for<'b> FnOnce(&Session<'s, 'b, D>) -> R,
    ) -> Result<R, Cancelled>
    where
        D: Database + crate::Identity<Is = Db>,
    {
        crate::session::open_session(db, job)
    }
}

impl<Db> std::fmt::Debug for Outside<Db> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Outside")
    }
}
