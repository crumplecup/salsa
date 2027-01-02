//! The sizes the errors of this crate may have, checked when it is compiled: a size that is not the one it is held to is a type error that says both sizes.
//!
//! An error is returned through `?` beside a value, and a `Result<T, E>` is as large as the larger of the two: a large `E` makes every
//! return larger, in registers or in memory, and every frame that passes it on, whether or not an error ever happens. That is paid in
//! instructions and in cache, on the path of the result and not of the error. So an error that is returned by value is one pointer
//! (`Box` of what it holds, which is made in a `#[cold]` place), and one that is a kind or a payload is held to the size it has, so
//! that it cannot grow without the one who grows it reading this.
//!
//! A new error type of this crate goes in the list with its ceiling; the ceiling is the size it has when it is added.

use crate::layout::{size_at_most, size_is};
use std::mem::size_of;

/// The result of an operation that gives nothing back and may fail is one word, and one that gives a word back is two: the pointer
/// of the error is its tag.
macro_rules! returned_by_pointer {
    ($($error:ty),* $(,)?) => {$(
        // An error returned by value is one pointer, its result has no tag of its own, and beside a word it is two.
        size_is!($error, size_of::<usize>());
        size_is!(Result<(), $error>, size_of::<usize>());
        size_at_most!(Result<u64, $error>, 2 * size_of::<usize>());
    )*};
}

/// Held to the size it has (in bytes): it is not returned beside a value on a path that is warm, or is a payload. An error that has
/// grown: box it, or read this file.
macro_rules! held_to {
    ($($error:ty => $bytes:expr),* $(,)?) => {$(
        size_at_most!($error, $bytes);
    )*};
}

returned_by_pointer!(crate::Failed);

#[cfg(feature = "persistence")]
returned_by_pointer!(
    crate::SpillError,
    crate::SpillWriteError,
    crate::RestoreError,
    crate::SaveError,
    crate::restore::Refusal,
);

held_to!(
    // Returned by the door of a detached handle, which is cold.
    crate::AttachError => 1,
    crate::UnknownStruct => 1,
    // Returned beside the setter of a field, when it is asked for: a unit, and the field's setter is not made.
    crate::NeverChanges => 0,
    crate::SingletonMade => 0,
    crate::OwnershipRegistrationError => 1,
    // Kinds and payloads: `Copy` descriptions that an error holds or gives out by `kind()`, never returned beside a value.
    crate::SpillErrorKind => 1,
    crate::SpillWriteErrorKind => 40,
    crate::SaveErrorKind => 24,
    crate::RestoreErrorKind => 40,
    crate::RestoreStateError => 24,
    // Returned by the validation of one saved memo, which is cold next to reading it.
    crate::DependencyRestoreError => 40,
    // Returned by opening and reading a file.
    crate::container::ContainerError => 64,
    // Returned by swapping a layer of memos and by retiring an owner: operations of a whole storage.
    crate::MemoLayerSwapError<crate::DatabaseImpl<crate::storage_layout::Empty>> => 88,
    crate::OwnerRetirementError => 72,
);

// Returned by an accumulated read that already decodes a codec.
#[cfg(feature = "accumulator")]
held_to!(crate::AccumulatorReadError => 56);
