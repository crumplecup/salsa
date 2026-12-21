//! The sizes the errors of this crate may have, checked by a test that says which one is too large and by how much.
//!
//! An error is returned through `?` beside a value, and a `Result<T, E>` is as large as the larger of the two: a large `E` makes every
//! return larger, in registers or in memory, and every frame that passes it on, whether or not an error ever happens. That is paid in
//! instructions and in cache, on the path of the result and not of the error. So an error that is returned by value is one pointer
//! (`Box` of what it holds, which is made in a `#[cold]` place), and one that is a kind or a payload is held to the size it has, so
//! that it cannot grow without the one who grows it reading this.
//!
//! A new error type of this crate goes in the list with its ceiling; the ceiling is the size it has when it is added.

#![cfg(feature = "persistence")]

use crate::layout::LayoutErrors;

/// The result of an operation that gives nothing back and may fail is one word, and one that gives a word back is two: the pointer
/// of the error is its tag.
macro_rules! returned_by_pointer {
    ($errors:ident: $($error:ty),* $(,)?) => {$(
        // An error returned by value is one pointer, its result has no tag of its own, and beside a word it is two.
        $errors.exactly::<$error>(size_of::<usize>());
        $errors.exactly::<Result<(), $error>>(size_of::<usize>());
        $errors.at_most::<Result<u64, $error>>(2 * size_of::<usize>());
    )*};
}

/// Held to the size it has (in bytes): it is not returned beside a value on a path that is warm, or is a payload. An error that has
/// grown: box it, or read this file.
macro_rules! held_to {
    ($errors:ident: $($error:ty => $bytes:expr),* $(,)?) => {$(
        $errors.at_most::<$error>($bytes);
    )*};
}

use std::mem::size_of;

/// Every error of the crate is the size it is held to; a failure lists all that are not, with their sizes.
#[test]
fn errors_are_the_sizes_they_are_held_to() -> Result<(), LayoutErrors> {
    let mut errors = LayoutErrors::default();

    returned_by_pointer!(errors:
        crate::SpillError,
        crate::SpillWriteError,
        crate::RestoreError,
        crate::SaveError,
    );

    held_to!(errors:
        // Returned by the door of a detached handle, which is cold.
        crate::AttachError => 1,
        crate::OtherStorage => 1,
        crate::UnknownStruct => 1,
        crate::NoQueryRunning => 1,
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
        crate::MemoLayerSwapError => 88,
        crate::OwnerRetirementError => 72,
    );

    #[cfg(feature = "accumulator")]
    held_to!(errors: crate::AccumulatorReadError => 56);

    errors.into_result()
}
