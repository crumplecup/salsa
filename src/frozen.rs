//! The proof that a value cannot be written through a shared reference to it.
//!
//! A value of a family of a lifetime may be read at a shorter lifetime than it was stored at, unless a shorter-lived
//! value could be written into it through the shorter view: that is what interior mutability is, and it is why a type with
//! it is invariant in its lifetime. [`NoInteriorMutability`] is the evidence that it has none. It is a unit type that can
//! be made only by exchange, from the evidence of its parts, and so the compiler is the proof:
//!
//! - a type with no lifetime, which is `Copy` (and `Copy` is not a type that holds a `Cell`), has it: [`plain`];
//! - a shared reference to a type that has it, has it: [`shared`];
//! - a tuple, an array, a slice or an option of types that have it, has it: [`pair`], [`array`], [`slice`], [`option`].
//!
//! What this cannot make is the evidence of a struct or an enum from the evidence of its fields: nothing that a function
//! can say ties the fields it names to the type, so that wants a derive that destructures every field (and so a new
//! field is a compile error), which is not here yet.

use std::marker::PhantomData;

use crate::Family;

/// The evidence that `T` has no interior mutability: that a shared reference to it cannot be used to write.
pub struct NoInteriorMutability<T: ?Sized>(PhantomData<fn() -> *const T>);

impl<T: ?Sized> Clone for NoInteriorMutability<T> {
    #[inline]
    fn clone(&self) -> Self {
        *self
    }
}

impl<T: ?Sized> Copy for NoInteriorMutability<T> {}

impl<T: ?Sized> NoInteriorMutability<T> {
    #[inline]
    const fn made() -> Self {
        NoInteriorMutability(PhantomData)
    }
}

/// A type with no lifetime, which is `Copy`: the types that hold interior mutability (`Cell`, `RefCell`, the atomics,
/// `UnsafeCell`) are not `Copy`, and one that has no lifetime cannot be written with a value of a shorter one.
#[inline]
pub const fn plain<T: Copy + 'static>() -> NoInteriorMutability<T> {
    NoInteriorMutability::made()
}

/// A shared reference to a type that has none: it can be read, and not written through.
#[inline]
pub const fn shared<'a, T: ?Sized + 'a>(
    _target: NoInteriorMutability<T>,
) -> NoInteriorMutability<&'a T> {
    NoInteriorMutability::made()
}

/// Two types that have none.
#[inline]
pub const fn pair<A, B>(
    _a: NoInteriorMutability<A>,
    _b: NoInteriorMutability<B>,
) -> NoInteriorMutability<(A, B)> {
    NoInteriorMutability::made()
}

/// An array of a type that has none.
#[inline]
pub const fn array<T, const N: usize>(
    _element: NoInteriorMutability<T>,
) -> NoInteriorMutability<[T; N]> {
    NoInteriorMutability::made()
}

/// A slice of a type that has none.
#[inline]
pub const fn slice<T>(_element: NoInteriorMutability<T>) -> NoInteriorMutability<[T]> {
    NoInteriorMutability::made()
}

/// An option of a type that has none.
#[inline]
pub const fn option<T>(_value: NoInteriorMutability<T>) -> NoInteriorMutability<Option<T>> {
    NoInteriorMutability::made()
}

/// A family whose value at every lifetime has no interior mutability, which the implementation says by returning the
/// evidence: the compiler accepts it only if it is made from the evidence of the parts.
pub trait Frozen: Family {
    /// The evidence for the value at `'a`.
    fn frozen<'a>() -> NoInteriorMutability<Self::At<'a>>;
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Borrowing;

    impl Family for Borrowing {
        type At<'a> = (&'a u32, Option<[u32; 2]>);
    }

    impl Frozen for Borrowing {
        fn frozen<'a>() -> NoInteriorMutability<(&'a u32, Option<[u32; 2]>)> {
            pair(shared(plain::<u32>()), option(array(plain::<u32>())))
        }
    }

    #[test]
    fn the_evidence_of_a_family_is_made_from_the_evidence_of_its_parts() {
        let _ = Borrowing::frozen();
        let _ = slice(plain::<u8>());
    }
}
