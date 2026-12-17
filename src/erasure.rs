//! Holding a value that has the database lifetime for longer than the lifetime that it was made at, with the
//! proof that it may be.
//!
//! The memos of a query, and the fields of an interned or a tracked struct, are kept in the tables of the
//! database for as long as the database lives, and are made at the lifetime of a borrow of it. A table can
//! only hold one type, so what it holds is the value at `'static` ([`Family::At`] of `'static`), and what is
//! read from it is given back at the lifetime of the borrow of the table.
//!
//! Which values may be held so is not a property of the table but of the type: it is what [`Retained`] says
//! (a value made in an older revision remains safe to keep and to use in a newer one; what it holds that the
//! lifetime is of is a handle, which the collection that frees it can find), and what a type that has no
//! database lifetime at all says by being `'static`. An [`Erasure`] is the proof that a family is one of the two,
//! and it can be made in no other way: the two constructors are bounded for every lifetime, so the compiler checks
//! them where the proof is made (in the `Configuration` of an ingredient, which the macros write).
//!
//! The unsafe code that changes the lifetime is the two functions of [`Erasure`], and nowhere else.

use std::marker::PhantomData;

use crate::Retained;

/// A type that has the database lifetime, and so is a type at each lifetime: `At<'db>`.
pub trait Family {
    type At<'db>;
}

/// A [`Family`] whose value at a longer lifetime is rebuilt, field by field, at a shorter one.
///
/// This is for the family that is not [`Covariant`] as a whole, because a type in it is invariant (a projection of a
/// trait, say), but whose fields are: the body is a structural map, and the compiler checks every field of it. A
/// value is made, so no evidence is needed and nothing is unsafe. It costs a read of the fields, which a read by value
/// costs anyway.
pub trait Rebuild: Family {
    /// The value at `'d`, made from the value at `'l`.
    fn rebuild<'l: 'd, 'd>(x: &Self::At<'l>) -> Self::At<'d>;
}

/// A family whose values are covariant in the lifetime: one that is held at `'static` can be read at any shorter
/// one, as a coercion.
///
/// It is a trait that anyone may implement, because the body of each method is the proof: it is `x`, which the compiler
/// accepts only if `At` is covariant (a type that is invariant in the lifetime does not coerce, and the impl does not
/// compile). And what is returned is what is given, so an impl cannot make a value up. There is no evidence to give
/// either: shortening a lifetime says nothing that is not true.
pub trait Covariant: Family {
    /// `x` at a shorter lifetime. Write it as `x`.
    fn shrink<'s, 'l: 'd, 'd: 's>(x: &'s Self::At<'l>) -> &'s Self::At<'d>;

    /// A slice of `x` at a shorter lifetime. Write it as `x`.
    fn shrink_slice<'s, 'l: 'd, 'd: 's>(x: &'s [Self::At<'l>]) -> &'s [Self::At<'d>];
}

/// The proof that the values of `F` may be held at `'static` and read at the lifetime of the borrow of what holds them.
pub struct Erasure<F: Family>(PhantomData<fn() -> F>);

impl<F: Family> Clone for Erasure<F> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<F: Family> Copy for Erasure<F> {}

impl<F: Family> Erasure<F> {
    /// The proof for a family whose values have no database lifetime: they are the same at every lifetime.
    pub const fn lifetime_free() -> Self
    where
        for<'a> F::At<'a>: 'static,
    {
        Self(PhantomData)
    }

    /// The proof, without a check.
    ///
    /// # Safety
    ///
    /// The caller asserts what the other two constructors prove: a value of the family made in an older revision is
    /// safe to hold and use in a newer one.
    pub const unsafe fn unchecked() -> Self {
        Self(PhantomData)
    }

    /// The same proof for another family whose values are the same types at every lifetime.
    ///
    /// The compiler checks that they are: [`Is`] has one impl, for a type and itself.
    pub fn retype<G: Family>(self) -> Erasure<G>
    where
        for<'a> F::At<'a>: Is<G::At<'a>>,
    {
        Erasure(PhantomData)
    }

    /// The proof for a family whose values are walked whole by a collection: each of them is
    /// [`GenericTypeVisitable<Marker>`](rustc_type_ir::GenericTypeVisitable), the contract of which is that every field
    /// is visited, so a collection that keeps a value keeps every handle that it holds. It is for what is read at the
    /// lifetime of a handle ([`Self::restore_held`]), and not for what a table of the database holds.
    #[cfg(feature = "rustc_type_ir")]
    pub const fn walked() -> Self
    where
        for<'a> F::At<'a>: rustc_type_ir::GenericTypeVisitable<crate::Marker>,
    {
        Self(PhantomData)
    }

    /// The proof for a family whose values are [`Retained`]: what the lifetime is of in them is a handle that the
    /// collection of the database can find, and which is not freed while the database holds the value.
    pub const fn retained() -> Self
    where
        for<'a> F::At<'a>: Retained,
    {
        Self(PhantomData)
    }

    /// The value, to be held at `'static`.
    ///
    /// What holds it must keep it only where it is read back at the lifetime of a borrow of it ([`Self::restore`]),
    /// and must drop it before the database does; the tables of the database are what it is made for.
    #[inline]
    pub fn erase<'db>(self, value: F::At<'db>) -> F::At<'static> {
        // SAFETY: The proof says the value is `'static` already, or `Retained`: it holds the lifetime only in handles,
        // and a handle is the same at every lifetime (its lifetime is of a borrow of the database, which is not what
        // keeps the thing it names alive: the collection that sees the value does). The layout of a type does not depend
        // on its lifetimes.
        unsafe { std::mem::transmute::<F::At<'db>, F::At<'static>>(value) }
    }

    /// What is held at `'static`, read at the lifetime of the borrow of what holds it.
    #[inline]
    pub fn restore<'a>(self, value: &'a F::At<'static>) -> &'a F::At<'a> {
        // SAFETY: As for `erase`; and the reference is for the borrow of what holds the value, which keeps it, so a
        // handle read through it is read while the value is held.
        unsafe { std::mem::transmute::<&'a F::At<'static>, &'a F::At<'a>>(value) }
    }

    /// What is held at `'static`, read at the lifetime of a handle that is alive for `'db`, for a store that is
    /// not a table of the database: a collection frees what it was not told of, and what a handle of `'db` names
    /// is not freed.
    ///
    /// `held` is the evidence of the value that holds this one, which is alive for `'db`; what this holds is alive for
    /// as long, because the collection keeps what is reachable from a value that it keeps, and the family
    /// is [`Retained`], so the handles in it are what the walk finds.
    #[inline]
    pub fn restore_held<'x, 'db>(
        self,
        value: &'x F::At<'static>,
        _held: crate::Held<'db>,
    ) -> &'x F::At<'db> {
        // SAFETY: As for `restore`: the proof says that the value holds the lifetime only in handles, which are the
        // same at every lifetime; and the handles in it are alive for `'db`, since the value is held for it and
        // what a kept value reaches is kept.
        unsafe { std::mem::transmute::<&'x F::At<'static>, &'x F::At<'db>>(value) }
    }

    /// As [`Self::restore_held`], for a slice of the values. A slice of a [`Covariant`] family has no use for it:
    /// that is read shorter with [`Covariant::shrink_slice`], with no evidence and no unsafe.
    #[inline]
    pub fn restore_held_slice<'x, 'db>(
        self,
        values: &'x [F::At<'static>],
        _held: crate::Held<'db>,
    ) -> &'x [F::At<'db>] {
        // SAFETY: As for `restore_held`, for each element: the layout of a slice of them does not depend on the
        // lifetime either.
        unsafe { std::mem::transmute::<&'x [F::At<'static>], &'x [F::At<'db>]>(values) }
    }

    /// Values to be copied into a store, which holds them at `'static`: as [`Self::erase`], for a slice. What
    /// is read of them back is read with [`Covariant::shrink_slice`].
    #[inline]
    pub fn erase_slice<'x, 'db>(self, values: &'x [F::At<'db>]) -> &'x [F::At<'static>] {
        // SAFETY: As for `erase`: the proof says that a value holds the lifetime only in handles, which are the same at
        // every lifetime, so the layout of a slice of them is the same too. The values are copied by the caller into
        // the store, and not kept at this lifetime.
        unsafe { std::mem::transmute::<&'x [F::At<'db>], &'x [F::At<'static>]>(values) }
    }

    /// What is held at `'static`, written at the lifetime of the borrow of what holds it.
    #[inline]
    pub fn restore_mut<'a>(self, value: &'a mut F::At<'static>) -> &'a mut F::At<'a> {
        // SAFETY: As for `restore`; what is written through the reference is a value of the family, and so is held as
        // one (the proof is for the values, and not for a direction in which they are read).
        unsafe { std::mem::transmute::<&'a mut F::At<'static>, &'a mut F::At<'a>>(value) }
    }
}

/// The values that a query returns, as a family.
pub struct OutputOf<C>(PhantomData<fn() -> C>);

impl<C: crate::function::Configuration> Family for OutputOf<C> {
    type At<'db> = C::Output<'db>;
}

/// The fields of an interned struct, as a family.
pub struct InternedFieldsOf<C>(PhantomData<fn() -> C>);

impl<C: crate::interned::Configuration> Family for InternedFieldsOf<C> {
    type At<'db> = C::Fields<'db>;
}

/// The fields of a tracked struct, as a family.
pub struct TrackedFieldsOf<C>(PhantomData<fn() -> C>);

impl<C: crate::tracked_struct::Configuration> Family for TrackedFieldsOf<C> {
    type At<'db> = C::Fields<'db>;
}

/// Makes the [`Erasure`] of a family that is one of the two kinds: [`Retained`] (the first impl), or without a
/// database lifetime (the fallback). A family that is neither has none, which is the compile error that says so.
pub mod dispatch {
    use std::marker::PhantomData;

    use super::{Erasure, Family};
    use crate::Retained;

    pub struct Dispatch<F>(PhantomData<fn() -> F>);

    impl<F: Family> Dispatch<F>
    where
        for<'a> F::At<'a>: Retained,
    {
        pub fn erasure() -> Erasure<F> {
            Erasure::retained()
        }
    }

    pub trait Fallback<F: Family> {
        fn erasure() -> Erasure<F>;
    }

    impl<F: Family> Fallback<F> for Dispatch<F>
    where
        for<'a> F::At<'a>: 'static,
    {
        fn erasure() -> Erasure<F> {
            Erasure::lifetime_free()
        }
    }
}

/// A type and itself: the proof that two types are the same, which is only the reflexive impl.
pub trait Is<T> {}

impl<T> Is<T> for T {}

/// The proofs of the parts of a tuple, which are the proof of the tuple: it is held when each of its parts is.
pub trait Erasures {
    type Of: Family;

    /// What the macros write for the parts of an argument list: the tuple of them, but for one part, that part.
    type Written: Family;

    fn all(self) -> Erasure<Self::Of>;

    fn written(self) -> Erasure<Self::Written>;
}

macro_rules! tuple_erasures {
    ($($t:ident),*) => {
        tuple_erasures!(@impl Self::Of; $($t),*);
    };
    (@unary $t:ident) => {
        tuple_erasures!(@impl $t; $t);
    };
    (@impl $written:ty; $($t:ident),*) => {
        impl<$($t: Family),*> Family for ($($t,)*) {
            type At<'db> = ($($t::At<'db>,)*);
        }

        impl<$($t: Family),*> Erasures for ($(Erasure<$t>,)*) {
            type Of = ($($t,)*);
            type Written = $written;

            fn all(self) -> Erasure<Self::Of> {
                Erasure(PhantomData)
            }

            fn written(self) -> Erasure<Self::Written> {
                Erasure(PhantomData)
            }
        }
    };
}

tuple_erasures!();
tuple_erasures!(@unary A);
tuple_erasures!(A, B);
tuple_erasures!(A, B, C);
tuple_erasures!(A, B, C, D);
tuple_erasures!(A, B, C, D, E);
tuple_erasures!(A, B, C, D, E, F);
tuple_erasures!(A, B, C, D, E, F, G);
tuple_erasures!(A, B, C, D, E, F, G, H);
tuple_erasures!(A, B, C, D, E, F, G, H, I);
tuple_erasures!(A, B, C, D, E, F, G, H, I, J);
tuple_erasures!(A, B, C, D, E, F, G, H, I, J, K);
tuple_erasures!(A, B, C, D, E, F, G, H, I, J, K, L);

#[cfg(test)]
mod held_tests {
    use super::*;

    struct Plain;

    impl Family for Plain {
        type At<'db> = u32;
    }

    impl Covariant for Plain {
        fn shrink<'s, 'l: 'd, 'd: 's>(x: &'s u32) -> &'s u32 {
            x
        }

        fn shrink_slice<'s, 'l: 'd, 'd: 's>(x: &'s [u32]) -> &'s [u32] {
            x
        }
    }

    #[test]
    fn a_value_with_no_lifetime_is_read_as_held_at_the_lifetime_of_its_holder() {
        let database = crate::DatabaseImpl::new();
        let held = crate::Held::of(crate::Uncollected::of_database(&database));
        let stored: u32 = 7;
        let read = Erasure::<Plain>::lifetime_free().restore_held(&stored, held);
        assert_eq!(*read, 7);
    }
}

#[cfg(test)]
mod held_slice_tests {
    use super::*;

    struct Plain;

    impl Family for Plain {
        type At<'db> = u32;
    }

    impl Covariant for Plain {
        fn shrink<'s, 'l: 'd, 'd: 's>(x: &'s u32) -> &'s u32 {
            x
        }

        fn shrink_slice<'s, 'l: 'd, 'd: 's>(x: &'s [u32]) -> &'s [u32] {
            x
        }
    }

    #[cfg(feature = "rustc_type_ir")]
    #[test]
    fn a_walked_family_is_read_at_the_lifetime_of_a_handle() {
        let database = crate::DatabaseImpl::new();
        let held = crate::Held::of(crate::Uncollected::of_database(&database));
        let erasure = Erasure::<Plain>::walked();
        let stored = erasure.erase(9);
        assert_eq!(*erasure.restore_held(&stored, held), 9);
    }

    #[test]
    fn a_slice_is_stored_and_read_at_a_shorter_lifetime() {
        let erasure = Erasure::<Plain>::lifetime_free();
        let values = [1u32, 2, 3];
        let stored = erasure.erase_slice(&values);
        assert_eq!(<Plain as Covariant>::shrink_slice(stored), &[1, 2, 3]);
    }
}
