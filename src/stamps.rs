//! How the revisions in a saved state are written, so that a state saved again is the same where
//! nothing changed and a memo that is out of date is still found to be.
//!
//! A stamp a dependency check compares (when a field or a memo last changed) is written as it is.
//! When a memo was last shown current moves with every revision for a memo that is current: that one
//! is written as 0, which a restore gives the revision it restores, and a memo that is not current at
//! the save is written with the revision it was last shown to be, so that what has been written since
//! is newer and the memo is verified when something asks. Bytes that say a memo is current are not
//! kept once it has stopped being.
//!
//! A stamp that only says when something was last used (when an interned value was last interned,
//! when a tracked struct was last made) is compared with nothing: it is written as the first revision,
//! and a restore gives it the revision it restores.

use std::cell::Cell;

use crate::Revision;

thread_local! {
    /// Whether the ingredients being written are written with their stamps as the first revision.
    static CANONICAL: Cell<bool> = const { Cell::new(false) };
    /// The revision a restore gives the stamps that stand for "valid as of the save", when the state
    /// being restored was written with them as the first revision.
    static RESTORED: Cell<Option<usize>> = const { Cell::new(None) };
}

/// Writes ingredients with canonical stamps while it lives.
pub(crate) struct Canonical {
    before: bool,
}

impl Canonical {
    pub(crate) fn enter(on: bool) -> Self {
        Self {
            before: CANONICAL.with(|canonical| canonical.replace(on)),
        }
    }
}

impl Drop for Canonical {
    fn drop(&mut self) {
        CANONICAL.with(|canonical| canonical.set(self.before));
    }
}

/// The stamp a save writes for `value`, a revision as a number (0 stands for none, and the largest
/// number for a value that never expires: both are kept).
pub(crate) fn stamp(value: usize) -> usize {
    if value == 0 || value == usize::MAX || !CANONICAL.with(Cell::get) {
        value
    } else {
        1
    }
}

/// Restores the stamps of a state written with canonical stamps while it lives.
pub(crate) struct Restoring {
    before: Option<usize>,
}

impl Restoring {
    /// `current` is the revision the state was saved at, or `None` for a state with its own stamps.
    pub(crate) fn enter(current: Option<Revision>) -> Self {
        Self {
            before: RESTORED.with(|restored| restored.replace(current.map(Revision::as_usize))),
        }
    }
}

impl Drop for Restoring {
    fn drop(&mut self) {
        RESTORED.with(|restored| restored.set(self.before));
    }
}

/// The revision a stamp that stands for "valid as of the save" is restored as, when the state being
/// restored was written with canonical stamps.
pub(crate) fn restored_current() -> Option<Revision> {
    RESTORED.with(Cell::get).map(Revision::from)
}
