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
