//! That the holder is not in a query, as a value.
//!
//! What opens a session takes an [`Outside`] exclusively, and only borrows the database shared, so what was made of the database
//! (a struct's handle) stands while sessions come and go. The state of a session (the queries it runs, what they claim and read) is the
//! `Outside`'s, which lends it to the session: nothing else holds it, and nothing reaches it from a database. An `Outside` is born with a storage ([`Storage::open`](crate::Storage::open)),
//! and more are made only from one that is held ([`Outside::another`]). A query is given its database shared and no `Outside`: a
//! clone of the database is another handle and comes with none.

use crate::storage_layout::HasJars;
use crate::zalsa_local::{DbLocal, Local};
use crate::{Cancelled, Database, Session};

/// Proof that the holder is outside every query of the database `Db`, and the state of what runs there: the queries that a session runs, what
/// they claim and read. It is lent to a session, which is why only one runs on it at a time.
pub struct Outside<Db: HasJars> {
    local: DbLocal<Db>,
}

impl<Db: HasJars> Outside<Db> {
    /// The first of a storage, which only the storage's own making gives.
    pub(crate) fn born() -> Self {
        Self {
            local: DbLocal::new(),
        }
    }

    /// Another, for another thread of the same storage.
    pub fn another(&mut self) -> Self {
        Self::born()
    }
}

impl<Db: HasJars> Outside<Db> {
    /// Runs `job` with a session on `db`, which is attached to this thread for as long. What is given back is the result of the job,
    /// or the cancellation that ended it. The result is one or the other: `Ok` says no cancellation was raised on this thread while the job ran, even when the job caught an unwind of its own and went on. Whatever the job captured by mutable reference may be half-updated when this is `Err`, as after any caught unwind. A panic that is not a cancellation is not caught. Cancellation is an unwind, so this cannot be had with `panic = "abort"`.
    pub fn session<'s, D, R>(
        &'s mut self,
        db: &'s D,
        job: impl for<'b> FnOnce(&mut Session<'s, 'b, '_, D>) -> R,
    ) -> Result<R, Cancelled>
    where
        D: Database + crate::Identity<Is = Db>,
    {
        crate::session::open_session(self.lend(db), job)
    }

    #[cfg(any(feature = "persistence", test))]
    /// Runs `root` with the state of this `Outside`, lent for as long, for what the host asks of the engine that is not a session: it
    /// reads what a session reads, and is not cancelled by being asked.
    pub(crate) fn root<'s, D, R>(
        &'s mut self,
        db: &'s D,
        root: impl for<'q> FnOnce(Local<'q, 'q, D>) -> R,
    ) -> R
    where
        D: Database + crate::Identity<Is = Db>,
    {
        let mut lent = self.lend(db);
        root(lent.local())
    }

    /// The state of this `Outside`, lent to what runs on `db`.
    pub(crate) fn lend<'s, D>(&'s mut self, db: &'s D) -> Lent<'s, D>
    where
        D: Database + crate::Identity<Is = Db>,
    {
        Lent::begin(db, D::of_is(&mut self.local))
    }
}

/// What it is to be a session: the state of an [`Outside`], with what the handle has of the pools lent to it, which is given back to
/// the handle when this is dropped, however the session ends.
pub(crate) struct Lent<'s, Db: Database> {
    db: &'s Db,
    local: &'s mut DbLocal<Db>,
    /// The number of the task that runs in this session, which the storage gave for as long as it runs.
    lease: crate::task::Lease<'s>,
}

impl<'s, Db: Database> Lent<'s, Db> {
    pub(crate) fn begin(db: &'s Db, local: &'s mut DbLocal<Db>) -> Self {
        let parked = db.parked();
        local.lend(parked.lend(), parked.cancelled());
        let lease = db.zalsa().runtime().tasks().lease();
        Self { db, local, lease }
    }

    pub(crate) fn local(&mut self) -> Local<'_, 's, Db> {
        Local::of(&mut *self.local, self.lease.task())
    }

    pub(crate) fn db(&self) -> &'s Db {
        self.db
    }
}

impl<Db: Database> Drop for Lent<'_, Db> {
    fn drop(&mut self) {
        let zalsa = self.db.zalsa();
        self.db.parked().take_back(
            self.local.give_back(),
            zalsa.table(),
            zalsa.reading().pools(),
            zalsa.jars(),
        );
    }
}

impl<Db: HasJars> std::fmt::Debug for Outside<Db> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Outside")
    }
}
