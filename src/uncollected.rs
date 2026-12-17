//! The proof that what a collection frees is not freed for as long as a lifetime.
//!
//! A collection of what the database does not own (a store that every database of the process interns into, which
//! is freed by walking what the databases keep) runs with [`Exclusive`](crate::Exclusive), which is a mutable borrow
//! of the database, and with [`Sole`](crate::Sole), which says that no other database exists and none can be made. So
//! while a database is borrowed, and while any database exists that could hold what is freed, nothing is freed, and what
//! is read from it for the length of the borrow is alive for it.
//!
//! [`Uncollected`] is that, as a value: a collection's handles are read at a lifetime that only this can say, so the
//! code that makes a handle live for `'db` takes one and has no `unsafe trait` of its own to say it with.

use std::marker::PhantomData;

use crate::Database;

/// Evidence that no collection frees what the database keeps for `'db`.
///
/// It is made from a shared borrow of a database ([`Self::of_database`]), or while a value is restored into a memo
/// ([`Self::of_restoring`]), and in no other way.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Uncollected<'db>(PhantomData<&'db ()>);

impl<'db> Uncollected<'db> {
    /// Evidence for the length of a shared borrow of a database.
    ///
    /// A collection needs the database exclusively, and no database is exclusively borrowed or dropped while
    /// another borrow of it is alive. A collection frees nothing while more than one database exists, so a borrow of
    /// any of them, whichever store the handles are of, is evidence for what it is a borrow of.
    ///
    /// ```compile_fail
    /// use salsa::Database;
    /// let mut db = salsa::DatabaseImpl::new();
    /// let evidence = salsa::Uncollected::of_database(&db);
    /// // A collection needs the database exclusively, which the evidence's borrow prevents.
    /// let exclusive = db.exclusive();
    /// let _ = (evidence, exclusive);
    /// ```
    #[inline]
    pub fn of_database(_database: &'db dyn Database) -> Self {
        Self(PhantomData)
    }

    /// Evidence for the value that is being restored on this thread.
    ///
    /// The value is that of a memo, or the fields of an interned value, which salsa decodes with the database
    /// borrowed, and holds afterwards: the walk of what the database keeps says the handles in it, as it does for any
    /// memo, and a collection frees only what it was not told of. No collection runs while it is decoded.
    #[cfg(feature = "persistence")]
    #[inline]
    pub fn of_restoring(_restoring: crate::Restoring) -> Self {
        Self(PhantomData)
    }
}

/// Evidence that the value that a handle names is alive for `'db`, which the handle carries.
///
/// A handle of a store that a collection frees is minted with it, and a handle that says it is of `'db` is the
/// proof that what it names is alive for `'db`, and so is what that holds: the collection keeps whatever is
/// reachable from a value that it keeps ([`Retained`](crate::Retained) is the walk of it). The proof is
/// [`Erasure::restore_held`](crate::Erasure::restore_held)'s.
///
/// It says something of one value, and so is made for that value only: by [`Self::of`], where nothing is
/// freed, or by [`Self::counting`], where the value is held by a count that only a collection lowers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Held<'db>(PhantomData<&'db ()>);

/// What holds a count of a value: the value is alive while a borrow of the holder is, because only a collection lowers
/// the count, and the collection keeps what the value reaches.
///
/// # Safety
///
/// The implementor holds, for as long as it exists, a count of the value that it is the holder of, which nothing but a
/// collection lowers, and which a collection that sees it keeps the value (and so what it reaches) for.
pub unsafe trait Counted {}

impl<'db> Held<'db> {
    /// Evidence for any value, for as long as no collection frees anything.
    #[inline]
    pub fn of(_evidence: Uncollected<'db>) -> Self {
        Self(PhantomData)
    }

    /// Evidence for the value that `holder` holds a count of, for as long as `holder` is borrowed.
    #[inline]
    pub fn counting<C: Counted>(_holder: &'db C) -> Self {
        Self(PhantomData)
    }
}
