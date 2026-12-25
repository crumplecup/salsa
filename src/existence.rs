//! Whether the id of a tracked struct still names it.

/// What became of the id of a tracked struct, found without reading the struct: a struct that is gone has
/// fields that cannot be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Existence {
    /// The id names a struct that exists. Everything that is not a tracked struct is here: nothing else is
    /// deleted while a database is used.
    Exists,
    /// The query that made the struct ran again and did not make it again: it is deleted, and its slot waits to
    /// be reused.
    Deleted,
    /// The slot was reused for another struct: the id is an earlier generation of it.
    Replaced,
}

/// Why the memos of the slot that an id names cannot be had: the id does not name what is in the slot now.
///
/// It is what a read of the memos of a tracked struct gives in place of a panic, for a caller that may hold a stale id: a
/// memo that depends on a query of a struct that is gone is verified through the id of that struct. Nothing is read of the
/// slot, so there is no memo table to give.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum Gone {
    /// The query that made the struct ran again and did not make it again.
    Deleted,
    /// The slot was reused for another struct, with the next generation.
    Replaced,
    /// The slot still holds the struct, but nothing has retained it in this revision, so it may be reused while it is read: a link that
    /// is to be used is first read through what makes it (the query that interned it), which retains it.
    Unretained,
    /// The key names no slot of this kind at all: a key that a saved state held, which the state's own pages do not have.
    Absent,
}

impl From<Gone> for Existence {
    fn from(gone: Gone) -> Self {
        match gone {
            Gone::Deleted => Existence::Deleted,
            Gone::Replaced => Existence::Replaced,
            // Not proved to be the struct it was: as a reused slot is.
            Gone::Unretained => Existence::Replaced,
            Gone::Absent => Existence::Deleted,
        }
    }
}
