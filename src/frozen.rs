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
//! The evidence of a struct or an enum of one's own is made by `#[derive(Immutable)]`, which asks for the evidence of every
//! field by name: a field that is added is a compile error until it has some. A type of another crate cannot derive it,
//! and has no evidence yet.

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

    /// For the code that `derive(Immutable)` writes, which has asked for the evidence of every field of the type.
    #[doc(hidden)]
    #[inline]
    pub const fn __of_every_field() -> Self {
        Self::made()
    }
}

/// A type that has evidence that it has no interior mutability: made by `derive(Immutable)` from the evidence of each of
/// its fields, and here for the types that have none to ask.
///
/// A field that can be written through a shared reference has no evidence, and so the type cannot derive it:
///
/// ```compile_fail
/// #[derive(salsa::Immutable)]
/// struct Counter {
///     seen: std::cell::Cell<u32>,
/// }
/// ```
///
/// A type of another crate is restated, and the restatement is checked against the real type: a field of another type,
///
/// ```compile_fail
/// pub struct Foreign { pub id: u32 }
///
/// #[derive(salsa::Immutable)]
/// #[immutable(remote = "Foreign")]
/// struct ForeignDef { id: u64 }
/// ```
///
/// or a variant that the restatement does not have, is an error:
///
/// ```compile_fail
/// pub enum Foreign { Id(u32), Unit }
///
/// #[derive(salsa::Immutable)]
/// #[immutable(remote = "Foreign")]
/// enum ForeignDef { Id(u32) }
/// ```
pub trait Immutable {
    /// The evidence.
    fn immutable() -> NoInteriorMutability<Self>;
}

macro_rules! plain_types {
    ($($ty:ty),* $(,)?) => {
        $(impl Immutable for $ty {
            #[inline]
            fn immutable() -> NoInteriorMutability<Self> {
                plain::<$ty>()
            }
        })*
    };
}
plain_types!(
    (),
    bool,
    char,
    u8,
    u16,
    u32,
    u64,
    u128,
    usize,
    i8,
    i16,
    i32,
    i64,
    i128,
    isize,
    f32,
    f64
);

impl Immutable for crate::Id {
    #[inline]
    fn immutable() -> NoInteriorMutability<Self> {
        plain::<crate::Id>()
    }
}

/// A marker holds nothing, and so nothing can be written through it.
impl<T: ?Sized> Immutable for PhantomData<T> {
    #[inline]
    fn immutable() -> NoInteriorMutability<Self> {
        NoInteriorMutability::made()
    }
}

/// A proof holds nothing, and so nothing can be written through it.
impl Immutable for crate::Held<'_> {
    #[inline]
    fn immutable() -> NoInteriorMutability<Self> {
        NoInteriorMutability::made()
    }
}

impl<T: Immutable + ?Sized> Immutable for &T {
    #[inline]
    fn immutable() -> NoInteriorMutability<Self> {
        shared(T::immutable())
    }
}

impl<T: Immutable + ?Sized> Immutable for Box<T> {
    #[inline]
    fn immutable() -> NoInteriorMutability<Self> {
        NoInteriorMutability::made()
    }
}

impl<K: Immutable, V: Immutable, S: 'static> Immutable for std::collections::HashMap<K, V, S> {
    #[inline]
    fn immutable() -> NoInteriorMutability<Self> {
        NoInteriorMutability::made()
    }
}

impl<T: Immutable> Immutable for Vec<T> {
    #[inline]
    fn immutable() -> NoInteriorMutability<Self> {
        NoInteriorMutability::made()
    }
}

impl<A: Immutable, B: Immutable, C: Immutable> Immutable for (A, B, C) {
    #[inline]
    fn immutable() -> NoInteriorMutability<Self> {
        NoInteriorMutability::made()
    }
}

impl<A: Immutable, B: Immutable> Immutable for (A, B) {
    #[inline]
    fn immutable() -> NoInteriorMutability<Self> {
        pair(A::immutable(), B::immutable())
    }
}

impl<T: Immutable, const N: usize> Immutable for [T; N] {
    #[inline]
    fn immutable() -> NoInteriorMutability<Self> {
        array(T::immutable())
    }
}

impl<T: Immutable> Immutable for [T] {
    #[inline]
    fn immutable() -> NoInteriorMutability<Self> {
        slice(T::immutable())
    }
}

impl<T: Immutable> Immutable for Option<T> {
    #[inline]
    fn immutable() -> NoInteriorMutability<Self> {
        option(T::immutable())
    }
}

/// A type with no lifetime, which is `Copy`: the types that hold interior mutability (`Cell`, `RefCell`, the atomics,
/// `UnsafeCell`) are not `Copy`, and one that has no lifetime cannot be written with a value of a shorter one.
#[inline]
pub const fn plain<T: Copy + 'static>() -> NoInteriorMutability<T> {
    NoInteriorMutability::made()
}

/// A type that holds no lifetime: whatever it has inside, nothing of a shorter lifetime can be written into it, because
/// there is no place in it for one.
#[inline]
pub const fn static_type<T: ?Sized + 'static>() -> NoInteriorMutability<T> {
    NoInteriorMutability::made()
}

/// A shared reference to a type that has none: it can be read, and not written through.
#[inline]
pub const fn shared<'a, T: ?Sized + 'a>(
    _target: NoInteriorMutability<T>,
) -> NoInteriorMutability<&'a T> {
    NoInteriorMutability::made()
}

/// A shared reference to a type that holds no lifetime: what is behind it cannot be written with a value of a shorter
/// lifetime than the reference has, whatever it has inside, because it holds none. (What it names is read at the
/// shorter lifetime, which is what a reference to `'static` data is for.)
#[inline]
pub const fn static_ref<'a, T: ?Sized + 'static>() -> NoInteriorMutability<&'a T> {
    NoInteriorMutability::made()
}

/// As [`static_ref`], for the borrow of a count (`triomphe::ArcBorrow`), which is a shared reference to what the count holds.
#[cfg(feature = "triomphe")]
#[inline]
pub const fn arc_borrow<'a, T: ?Sized + 'static>()
-> NoInteriorMutability<triomphe::ArcBorrow<'a, T>> {
    NoInteriorMutability::made()
}

/// As [`shared`], for the borrow of a count (`triomphe::ArcBorrow`) of a value that holds a lifetime.
#[cfg(feature = "triomphe")]
#[inline]
pub const fn arc_borrowed<'a, T: ?Sized + 'a>(
    _target: NoInteriorMutability<T>,
) -> NoInteriorMutability<triomphe::ArcBorrow<'a, T>> {
    NoInteriorMutability::made()
}

/// A value of a [`Frozen`] family, read at a shorter lifetime than it was made at.
///
/// A type whose parameter is invariant (as `rustc_type_ir`'s aggregates are in their interner) cannot be shortened by
/// coercion, because the compiler cannot tell that nothing is written through it. [`Frozen`] says that: a value of the
/// family at any lifetime has no interior mutability, so nothing of the shorter lifetime can be put where a value of the
/// longer is expected, and what is read at the shorter lifetime is read at one that the longer value outlives.
#[inline]
pub fn shrink<'s, 'l: 'd, 'd: 's, F: Frozen>(value: &'s F::At<'l>) -> &'s F::At<'d> {
    // The evidence is for every lifetime, so it is for both of these.
    let _: (
        NoInteriorMutability<F::At<'l>>,
        NoInteriorMutability<F::At<'d>>,
    ) = (F::frozen(), F::frozen());
    // SAFETY: The family is `Frozen`: `F::At<'l>` and `F::At<'d>` are the same type but for lifetimes, so they have one
    // layout, and neither can be written through a shared reference, which is the only way that a value read at the
    // shorter lifetime could be put where the longer is expected. `'l: 'd` says that what the value holds outlives
    // what it is read at.
    unsafe { std::mem::transmute::<&'s F::At<'l>, &'s F::At<'d>>(value) }
}

/// As [`shrink`], for a slice of values of a [`Frozen`] family.
#[inline]
pub fn shrink_slice<'s, 'l: 'd, 'd: 's, F: Frozen>(value: &'s [F::At<'l>]) -> &'s [F::At<'d>] {
    // The evidence is for every lifetime, so it is for both of these.
    let _: (
        NoInteriorMutability<F::At<'l>>,
        NoInteriorMutability<F::At<'d>>,
    ) = (F::frozen(), F::frozen());
    // SAFETY: As in `shrink`, for each element: they are the same type but for lifetimes, so one layout, neither can be
    // written through a shared reference, and `'l: 'd`.
    unsafe { std::mem::transmute::<&'s [F::At<'l>], &'s [F::At<'d>]>(value) }
}

/// The evidence that two types are the same size, which is checked when it is made, by the compiler: `same_size!(T, U)`.
pub struct SameSize<T, U>(PhantomData<fn() -> (T, U)>);

impl<T, U> SameSize<T, U> {
    /// For the code of `same_size!`, which has made the compiler compare the sizes.
    #[doc(hidden)]
    #[inline]
    pub const fn __checked() -> Self {
        SameSize(PhantomData)
    }
}

/// `same_size!(T, U)`: the evidence [`SameSize`] that `T` and `U` are the same size, or a compile error when the type is
/// made (a generic `T` is checked for each type it is made with).
///
/// ```compile_fail
/// let _ = salsa::same_size!(u32, u64);
/// ```
#[macro_export]
macro_rules! same_size {
    ($t:ty, $u:ty $(,)?) => {{
        const {
            ::core::assert!(
                ::core::mem::size_of::<$t>() == ::core::mem::size_of::<$u>(),
                "the two types are not the same size",
            );
        }
        $crate::frozen::SameSize::<$t, $u>::__checked()
    }};
}

/// A type of another crate that has two fields, which are private, and that are read by `a` and `b`: the evidence of
/// each, and that the type is no larger than the two, which is as much as can be checked of fields that cannot be named.
/// A field that is added is a field that makes the type larger, and so is a compile error; one that has no size is not.
#[inline]
pub const fn of_parts<T, A, B>(
    _a: NoInteriorMutability<A>,
    _b: NoInteriorMutability<B>,
    _size: SameSize<T, (A, B)>,
) -> NoInteriorMutability<T> {
    NoInteriorMutability::made()
}

/// As [`of_parts`], for a type of another crate that has one field that is private and is read by `a`.
#[inline]
pub const fn of_part<T, A>(
    _a: NoInteriorMutability<A>,
    _size: SameSize<T, A>,
) -> NoInteriorMutability<T> {
    NoInteriorMutability::made()
}

/// A vector of a type that has none.
#[inline]
pub const fn vec<T>(_element: NoInteriorMutability<T>) -> NoInteriorMutability<Vec<T>> {
    NoInteriorMutability::made()
}

/// A box of a type that has none.
#[inline]
pub const fn boxed<T: ?Sized>(_target: NoInteriorMutability<T>) -> NoInteriorMutability<Box<T>> {
    NoInteriorMutability::made()
}

/// The evidence of a type that is a part of itself (`And(Box<[Self]>)`), for the code that `#[immutable(recursive)]` writes:
/// what is being made is assumed for the occurrence inside it, and the match that makes it names every other field.
#[doc(hidden)]
#[inline]
pub const fn __recursive<T: ?Sized>() -> NoInteriorMutability<T> {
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
/// evidence: the compiler accepts it only if it is made from the evidence of the parts (or, of a type that derives
/// `Immutable`, the type's own).
pub trait Frozen: Family {
    /// The evidence for the value at `'a`.
    fn frozen<'a>() -> NoInteriorMutability<Self::At<'a>>;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A type that is invariant in its lifetime, as an aggregate of `rustc_type_ir` is in its interner: it cannot be shortened by
    /// a coercion.
    struct Invariant<'a> {
        number: &'a u32,
        _invariant: PhantomData<fn(&'a ()) -> &'a ()>,
    }

    struct InvariantFamily;

    impl Family for InvariantFamily {
        type At<'a> = Invariant<'a>;
    }

    impl Frozen for InvariantFamily {
        fn frozen<'a>() -> NoInteriorMutability<Invariant<'a>> {
            of_parts(
                static_ref::<u32>(),
                <PhantomData<fn(&'a ()) -> &'a ()>>::immutable(),
                same_size!(Invariant<'a>, (&'a u32, PhantomData<fn(&'a ()) -> &'a ()>)),
            )
        }
    }

    #[test]
    fn a_value_of_a_frozen_family_is_read_at_a_shorter_lifetime() {
        static NUMBER: u32 = 7;
        let long: Invariant<'static> = Invariant {
            number: &NUMBER,
            _invariant: PhantomData,
        };
        let short: &Invariant<'_> = shrink::<InvariantFamily>(&long);
        assert_eq!(*short.number, 7);
    }

    #[test]
    fn a_slice_of_a_frozen_family_is_read_at_a_shorter_lifetime() {
        static NUMBER: u32 = 7;
        let long: [Invariant<'static>; 2] = [
            Invariant {
                number: &NUMBER,
                _invariant: PhantomData,
            },
            Invariant {
                number: &NUMBER,
                _invariant: PhantomData,
            },
        ];
        let short: &[Invariant<'_>] = shrink_slice::<InvariantFamily>(&long);
        assert_eq!(short.len(), 2);
        assert_eq!(*short[1].number, 7);
    }

    #[derive(salsa::Immutable)]
    #[allow(dead_code)]
    struct Point {
        x: u32,
        y: u32,
    }

    #[derive(salsa::Immutable)]
    #[allow(dead_code)]
    enum Shape<'a> {
        Dot(Point),
        Line { from: &'a Point, to: &'a Point },
        Nothing,
    }

    /// A type of "another crate": it is restated, and the evidence of it is made from a match on the real one.
    #[allow(dead_code)]
    enum Foreign<'a> {
        Id(u32),
        Pair(&'a u32, Option<u32>),
        Named { low: u8, high: u8 },
        Unit,
    }

    #[derive(salsa::Immutable)]
    #[immutable(remote = "Foreign<'a>")]
    #[allow(dead_code)]
    enum ForeignDef<'a> {
        Id(u32),
        Pair(&'a u32, Option<u32>),
        Named { low: u8, high: u8 },
        Unit,
    }

    /// A struct with a private field, as another crate has.
    mod elsewhere {
        pub struct Inner {
            pub level: u8,
        }

        pub struct Placed<T> {
            pub universe: u32,
            pub bound: T,
            _marker: std::marker::PhantomData<fn() -> T>,
        }

        impl<T> Placed<T> {
            pub fn new(universe: u32, bound: T) -> Self {
                Placed {
                    universe,
                    bound,
                    _marker: std::marker::PhantomData,
                }
            }
        }
    }

    #[derive(salsa::Immutable)]
    #[immutable(remote = "elsewhere::Placed<elsewhere::Inner>", rest)]
    #[allow(dead_code)]
    struct PlacedDef {
        #[immutable(plain)]
        universe: u32,
        #[immutable(with = "InnerDef::immutable_of")]
        bound: elsewhere::Inner,
    }

    #[derive(salsa::Immutable)]
    #[immutable(remote = "elsewhere::Inner")]
    #[allow(dead_code)]
    struct InnerDef {
        level: u8,
    }

    mod sealed {
        pub struct Pair {
            first: u32,
            second: u16,
        }

        impl Pair {
            pub fn new(first: u32, second: u16) -> Self {
                Pair { first, second }
            }

            pub fn first(&self) -> u32 {
                self.first
            }

            pub fn second(&self) -> u16 {
                self.second
            }
        }
    }

    #[test]
    fn a_type_with_private_fields_has_the_evidence_of_what_it_reads_and_the_same_size() {
        let _: NoInteriorMutability<sealed::Pair> = of_parts(
            plain::<u32>(),
            plain::<u16>(),
            crate::same_size!(sealed::Pair, (u32, u16)),
        );
        let pair = sealed::Pair::new(1, 2);
        assert_eq!((pair.first(), pair.second()), (1, 2));
    }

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
        let _ = <Shape<'_> as Immutable>::immutable();
        let _: NoInteriorMutability<Foreign<'_>> = ForeignDef::immutable_of();
        let _: NoInteriorMutability<elsewhere::Placed<elsewhere::Inner>> =
            PlacedDef::immutable_of();
        let _ = elsewhere::Placed::new(0, elsewhere::Inner { level: 0 });
    }
}
