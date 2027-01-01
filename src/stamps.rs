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
//!
//! Every state is written so: there is no other format to read.

/// The stamp a save writes for `value`, a revision as a number (0 stands for none, and the largest
/// number for a value that never expires: both are kept).
pub(crate) fn stamp(value: usize) -> usize {
    if value == 0 || value == usize::MAX {
        value
    } else {
        1
    }
}
