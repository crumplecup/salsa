//! Sizes that are held, checked by the compiler: a size that is not the one it is held to is a type error that says both sizes
//! ("expected an array with a size of 8, found one with a size of 24"), at the line of the check, and not a panic of a `const` block.

/// `$ty` is exactly `$bytes` bytes.
macro_rules! size_is {
    ($ty:ty, $bytes:expr) => {
        const _: [(); $bytes] = [(); ::std::mem::size_of::<$ty>()];
    };
}

/// `$ty` is at most `$bytes` bytes: the size it is, against the size it is held to, the smaller of them; they are the same array
/// only when it is not larger, and the error says the size it is (expected) and the size it is held to (found).
#[cfg(feature = "persistence")]
macro_rules! size_at_most {
    ($ty:ty, $bytes:expr) => {
        const _: [(); ::std::mem::size_of::<$ty>()] =
            [(); $crate::layout::smaller(::std::mem::size_of::<$ty>(), $bytes)];
    };
}

#[cfg(feature = "persistence")]
pub(crate) const fn smaller(a: usize, b: usize) -> usize {
    if a < b { a } else { b }
}

#[cfg(feature = "persistence")]
pub(crate) use size_at_most;
pub(crate) use size_is;
