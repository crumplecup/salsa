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
    /// What the sessions that ran on this counted: plain numbers, which belong to this and to no other handle of the storage. The
    /// counts of several handles are added with `+=`.
    pub const fn statistics(&self) -> &crate::statistics::Statistics {
        &self.local.statistics
    }

    /// Runs `job` with a session on `db`, which runs as a task of its own for as long (whatever thread this is, and whatever session this is opened inside: [`Session::nested`] is the one way to say that a session is inside another). What is given back is the result of the job,
    /// or the cancellation that ended it. The result is one or the other: `Ok` says no cancellation was raised in this session (or one opened inside it by `nested`) while the job ran, even when the job caught an unwind of its own and went on. Whatever the job captured by mutable reference may be half-updated when this is `Err`, as after any caught unwind. A panic that is not a cancellation is not caught. Cancellation is an unwind, so this cannot be had with `panic = "abort"`.
    pub fn session<'s, D, R>(
        &'s mut self,
        db: &'s D,
        job: impl for<'b> FnOnce(&mut Session<'s, 'b, '_, D, crate::session::Outer>) -> R,
    ) -> Result<R, Cancelled>
    where
        D: Database + crate::Identity<Is = Db>,
    {
        let _ends = crate::cancelled::Ends::of(db.cancellation());
        crate::session::open_session(self.lend(db), job)
    }

    #[cfg(any(feature = "persistence", test))]
    /// Runs `root` with the state of this `Outside`, lent for as long, for what the host asks of the engine that is not a session: it
    /// reads what a session reads, and is not cancelled by being asked.
    pub(crate) fn root<'s, D, R>(
        &'s mut self,
        db: &'s D,
        root: impl for<'q> FnOnce(
            Local<'q, 'q, D, crate::round::Beneath<'q, D>, crate::zalsa_local::Runs, ()>,
        ) -> R,
    ) -> R
    where
        D: Database + crate::Identity<Is = Db>,
    {
        let mut lent = self.lend(db);
        root(lent.local())
    }

    /// The state of this `Outside`, lent to a session that is opened inside the one that runs `task`.
    pub(crate) fn lend_inside<'s, D>(
        &'s mut self,
        db: &'s D,
        task: crate::task::Task,
    ) -> Lent<'s, D, crate::task::Task>
    where
        D: Database + crate::Identity<Is = Db>,
    {
        Lent::nested(db, D::of_is(&mut self.local), task)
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
///
/// What the task is held as is its type: a session that starts from outside every query holds the [`Lease`](crate::task::Lease) of its
/// number, and one that is opened inside another holds the [`Task`](crate::task::Task) of the other, whose lease outlives it.
pub(crate) struct Lent<'s, Db: Database, H: crate::task::Holds = crate::task::Lease<'s>> {
    db: &'s Db,
    local: &'s mut DbLocal<Db>,
    /// The task that runs in this session.
    task: H,
}

impl<'s, Db: Database> Lent<'s, Db> {
    /// A session that starts from outside every query: the storage gives it a number for as long as it runs.
    pub(crate) fn begin(db: &'s Db, local: &'s mut DbLocal<Db>) -> Self {
        let task = db.zalsa().runtime().tasks().lease();
        Lent::holding(db, local, task)
    }
}

impl<'s, Db: Database> Lent<'s, Db, crate::task::Task> {
    /// A session that is opened inside the one that runs `task`: it runs as that task.
    pub(crate) fn nested(db: &'s Db, local: &'s mut DbLocal<Db>, task: crate::task::Task) -> Self {
        Lent::holding(db, local, task)
    }
}

impl<'s, Db: Database, H: crate::task::Holds> Lent<'s, Db, H> {
    fn holding(db: &'s Db, local: &'s mut DbLocal<Db>, task: H) -> Self {
        let parked = db.parked();
        local.lend(parked.lend(), parked.cancelled());
        Self { db, local, task }
    }

    pub(crate) fn local(
        &mut self,
    ) -> Local<'_, 's, Db, crate::round::Beneath<'s, Db>, crate::zalsa_local::Runs, ()> {
        Local::of(&mut *self.local, self.task.task())
    }

    /// How many cancellations this state had raised when the session began.
    pub(crate) fn mark(&self) -> crate::cancelled::Mark {
        self.local.raised.mark()
    }

    /// The last cancellation raised in this state since `mark`.
    pub(crate) fn raised_since(&self, mark: crate::cancelled::Mark) -> Option<crate::Cancelled> {
        self.local.raised.since(mark)
    }

    pub(crate) fn db(&self) -> &'s Db {
        self.db
    }
}

impl<Db: Database, H: crate::task::Holds> Drop for Lent<'_, Db, H> {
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
