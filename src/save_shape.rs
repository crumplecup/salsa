//! How a save writes what it writes, for measuring what each way is worth: a value of the storage that is saved, changed only by
//! the exclusive access that the host has of it, and read by the saves that run after.
//!
//! What is chosen changes the bytes of a state and not what it says: a state written any of these ways restores as any other.

use crate::Database;

/// Whether the tables of sets of the states that are saved are packed as bytes, which they are, or written as lists of lists, which
/// is what a state saved before packing was (and what a person reads). To measure what packing is worth, the same state is saved
/// either way. What reads a state takes either.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Packing {
    /// The table is a value of bytes.
    #[default]
    Packed,
    /// The table is a list of lists.
    Lists,
}

/// Whether the saves make rows (they do), or write each value that would name a row in full. For measuring what rows cost and save,
/// as the same work with and without them; the state it leaves has no rows, which restores as any other.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Rows {
    /// A value names the rows it shares.
    #[default]
    Made,
    /// A value is written in full.
    InFull,
}

/// How the saves of a storage write: what [`set_packing`] and [`set_rows`] chose.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SaveShape {
    pub(crate) packing: Packing,
    pub(crate) rows: Rows,
}

impl SaveShape {
    /// Whether the tables of sets are packed when the entries are bytes of their own.
    pub(crate) const fn packing(self) -> Packing {
        self.packing
    }

    /// Whether the table of rows is given to the values that a save writes.
    pub(crate) const fn rows(self) -> Rows {
        self.rows
    }
}

/// Chooses how the tables of sets of the states that `db` saves are written.
pub fn set_packing<Db: Database>(outside: &mut crate::Outside<Db>, db: &mut Db, packing: Packing) {
    db.zalsa_mut_for_inspection(outside)
        .save_shape_mut()
        .packing = packing;
}

/// Chooses whether the states that `db` saves have rows.
pub fn set_rows<Db: Database>(outside: &mut crate::Outside<Db>, db: &mut Db, rows: Rows) {
    db.zalsa_mut_for_inspection(outside).save_shape_mut().rows = rows;
}
