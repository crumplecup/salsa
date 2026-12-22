//! Values that hold handles which the owner of the handles keeps alive only because it can find them.
//!
//! [`SalsaValue`](crate::SalsaValue) is for a value that holds nothing that can go stale. A value that holds
//! a handle to something that is freed by a collection, which is run when the database is changed, is not
//! one, unless the collection can find the handle. [`Trace`] is how: the collection walks the values that
//! the database keeps, and each says which handles it holds. What a value does not say is not found, so a
//! type that holds a field has to say it by tracing the field: the impls here are for the containers of the
//! standard library, and a derive does the same for a struct.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::rc::Rc;

use crate::Retained;
use crate::sync::Arc;

/// What a [`Trace`] says its handles to. It is the collection's: salsa does not know what is collected, so
/// a handle is said by where it is, which the collection knows its own handles by.
pub trait Tracer {
    /// The handle that is at `address` is held.
    fn mark(&mut self, address: usize);
}

/// A value that says which handles it holds, to a [`Tracer`].
pub trait Trace {
    /// Says each handle that `self` holds to `tracer`, and traces what `self` holds that holds handles.
    fn trace(&self, tracer: &mut impl Tracer);
}

/// A handle to something that a collection frees.
///
/// All a handle can say is where it is: [`handle!`](crate::handle) makes it a [`Trace`] and a
/// [`Retained`](crate::Retained) that says exactly that, so a type cannot be one and leave itself out.
pub trait Handle {
    /// Where the collection finds what this handle names.
    fn address(&self) -> usize;
}

/// Makes the handle types `Trace` and `Retained`, which says the handle: the one `unsafe impl` a handle needs,
/// here and checked, so that the types of a collection hold no `unsafe` for it.
#[macro_export]
macro_rules! handle {
    ($(impl<$($lt:lifetime),*> $ty:ty;)+) => {
        $(
            impl<$($lt),*> $crate::Trace for $ty {
                #[inline(always)]
                fn trace(&self, tracer: &mut impl $crate::Tracer) {
                    tracer.mark($crate::Handle::address(self));
                }
            }

            // SAFETY: `trace` says the handle's address, which is all that `Handle` lets it be, so a
            // collection that frees only what was not said never frees what is held.
            unsafe impl<$($lt),*> $crate::Retained for $ty {}
        )+
    };
}

/// Values that hold no handle: nothing to say.
macro_rules! trace_nothing {
    ($($ty:ty),* $(,)?) => {
        $(
            impl Trace for $ty {
                #[inline(always)]
                fn trace(&self, _tracer: &mut impl Tracer) {}
            }

            // SAFETY: A value of this type holds no handle, so there is nothing for `trace` to leave out.
            unsafe impl Retained for $ty {}
        )*
    };
}

trace_nothing! {
    (), bool, char, f32, f64, i8, i16, i32, i64, i128, isize, u8, u16, u32, u64, u128, usize,
    String, str, std::path::PathBuf, std::path::Path,
    std::num::NonZeroI8, std::num::NonZeroI16, std::num::NonZeroI32, std::num::NonZeroI64,
    std::num::NonZeroI128, std::num::NonZeroIsize, std::num::NonZeroU8, std::num::NonZeroU16,
    std::num::NonZeroU32, std::num::NonZeroU64, std::num::NonZeroU128, std::num::NonZeroUsize,
    crate::Id, std::collections::hash_map::RandomState, std::convert::Infallible, rustc_hash::FxBuildHasher,
}

impl<T> Trace for std::hash::BuildHasherDefault<T> {
    #[inline(always)]
    fn trace(&self, _tracer: &mut impl Tracer) {}
}

#[cfg(feature = "compact_str")]
trace_nothing!(compact_str::CompactString);

impl<T: ?Sized> Trace for std::marker::PhantomData<T> {
    #[inline(always)]
    fn trace(&self, _tracer: &mut impl Tracer) {}
}

impl<T: ?Sized> Trace for &'static T {
    #[inline(always)]
    fn trace(&self, _tracer: &mut impl Tracer) {}
}

impl<T: Trace> Trace for [T] {
    fn trace(&self, tracer: &mut impl Tracer) {
        self.iter().for_each(|it| it.trace(tracer));
    }
}

impl<T: Trace, const N: usize> Trace for [T; N] {
    fn trace(&self, tracer: &mut impl Tracer) {
        self.as_slice().trace(tracer);
    }
}

impl<T: Trace> Trace for Vec<T> {
    fn trace(&self, tracer: &mut impl Tracer) {
        self.as_slice().trace(tracer);
    }
}

impl<T: Trace> Trace for Option<T> {
    fn trace(&self, tracer: &mut impl Tracer) {
        if let Some(it) = self {
            it.trace(tracer);
        }
    }
}

impl<T: Trace, E: Trace> Trace for Result<T, E> {
    fn trace(&self, tracer: &mut impl Tracer) {
        match self {
            Ok(it) => it.trace(tracer),
            Err(it) => it.trace(tracer),
        }
    }
}

impl<T: ?Sized + Trace> Trace for Box<T> {
    fn trace(&self, tracer: &mut impl Tracer) {
        (**self).trace(tracer);
    }
}

impl<T: ?Sized + Trace> Trace for Arc<T> {
    fn trace(&self, tracer: &mut impl Tracer) {
        (**self).trace(tracer);
    }
}

impl<T: ?Sized + Trace> Trace for Rc<T> {
    fn trace(&self, tracer: &mut impl Tracer) {
        (**self).trace(tracer);
    }
}

impl<K: Trace, V: Trace, S> Trace for HashMap<K, V, S> {
    fn trace(&self, tracer: &mut impl Tracer) {
        for (key, value) in self {
            key.trace(tracer);
            value.trace(tracer);
        }
    }
}

impl<K: Trace, S> Trace for HashSet<K, S> {
    fn trace(&self, tracer: &mut impl Tracer) {
        self.iter().for_each(|it| it.trace(tracer));
    }
}

impl<K: Trace, V: Trace> Trace for BTreeMap<K, V> {
    fn trace(&self, tracer: &mut impl Tracer) {
        for (key, value) in self {
            key.trace(tracer);
            value.trace(tracer);
        }
    }
}

impl<K: Trace> Trace for BTreeSet<K> {
    fn trace(&self, tracer: &mut impl Tracer) {
        self.iter().for_each(|it| it.trace(tracer));
    }
}

impl<T: Trace> Trace for thin_vec::ThinVec<T> {
    fn trace(&self, tracer: &mut impl Tracer) {
        self.as_slice().trace(tracer);
    }
}

impl<T: Trace> Trace for std::ops::Range<T> {
    fn trace(&self, tracer: &mut impl Tracer) {
        self.start.trace(tracer);
        self.end.trace(tracer);
    }
}

impl<T: Trace> Trace for std::ops::RangeInclusive<T> {
    fn trace(&self, tracer: &mut impl Tracer) {
        self.start().trace(tracer);
        self.end().trace(tracer);
    }
}

// SAFETY: What it holds is `Retained`, and `trace` traces all of it.
unsafe impl<A: smallvec::Array> Retained for smallvec::SmallVec<A> where A::Item: Retained {}

impl<A: smallvec::Array> Trace for smallvec::SmallVec<A>
where
    A::Item: Trace,
{
    fn trace(&self, tracer: &mut impl Tracer) {
        self.as_slice().trace(tracer);
    }
}

impl<K: Trace, V: Trace, S> Trace for hashbrown::HashMap<K, V, S> {
    fn trace(&self, tracer: &mut impl Tracer) {
        for (key, value) in self {
            key.trace(tracer);
            value.trace(tracer);
        }
    }
}

impl<K: Trace, S> Trace for hashbrown::HashSet<K, S> {
    fn trace(&self, tracer: &mut impl Tracer) {
        self.iter().for_each(|it| it.trace(tracer));
    }
}

impl<K: Trace, V: Trace, S> Trace for indexmap::IndexMap<K, V, S> {
    fn trace(&self, tracer: &mut impl Tracer) {
        for (key, value) in self {
            key.trace(tracer);
            value.trace(tracer);
        }
    }
}

impl<K: Trace, S> Trace for indexmap::IndexSet<K, S> {
    fn trace(&self, tracer: &mut impl Tracer) {
        self.iter().for_each(|it| it.trace(tracer));
    }
}

#[cfg(feature = "ordermap")]
impl<K: Trace, V: Trace, S> Trace for ordermap::OrderMap<K, V, S> {
    fn trace(&self, tracer: &mut impl Tracer) {
        for (key, value) in self {
            key.trace(tracer);
            value.trace(tracer);
        }
    }
}

#[cfg(feature = "ordermap")]
impl<K: Trace, S> Trace for ordermap::OrderSet<K, S> {
    fn trace(&self, tracer: &mut impl Tracer) {
        self.iter().for_each(|it| it.trace(tracer));
    }
}

#[cfg(feature = "rayon")]
impl<L: Trace, R: Trace> Trace for rayon::iter::Either<L, R> {
    fn trace(&self, tracer: &mut impl Tracer) {
        match self {
            rayon::iter::Either::Left(it) => it.trace(tracer),
            rayon::iter::Either::Right(it) => it.trace(tracer),
        }
    }
}

#[cfg(feature = "triomphe")]
impl<T: ?Sized + Trace> Trace for triomphe::Arc<T> {
    fn trace(&self, tracer: &mut impl Tracer) {
        (**self).trace(tracer);
    }
}

// SAFETY: What it holds is `Retained`, and `trace` traces all of it.
unsafe impl<T> Retained for std::hash::BuildHasherDefault<T> {}

// SAFETY: What it holds is `Retained`, and `trace` traces all of it.
unsafe impl<T: ?Sized> Retained for std::marker::PhantomData<T> {}

// SAFETY: What it holds is `Retained`, and `trace` traces all of it.
unsafe impl<T: ?Sized> Retained for &'static T {}

// SAFETY: What it holds is `Retained`, and `trace` traces all of it.
unsafe impl<T: Retained> Retained for [T] {}

// SAFETY: What it holds is `Retained`, and `trace` traces all of it.
unsafe impl<T: Retained, const N: usize> Retained for [T; N] {}

// SAFETY: What it holds is `Retained`, and `trace` traces all of it.
unsafe impl<T: Retained> Retained for Vec<T> {}

// SAFETY: What it holds is `Retained`, and `trace` traces all of it.
unsafe impl<T: Retained> Retained for Option<T> {}

// SAFETY: What it holds is `Retained`, and `trace` traces all of it.
unsafe impl<T: Retained, E: Retained> Retained for Result<T, E> {}

// SAFETY: What it holds is `Retained`, and `trace` traces all of it.
unsafe impl<T: ?Sized + Retained> Retained for Box<T> {}

// SAFETY: What it holds is `Retained`, and `trace` traces all of it.
unsafe impl<T: ?Sized + Retained> Retained for Arc<T> {}

// SAFETY: What it holds is `Retained`, and `trace` traces all of it.
unsafe impl<T: ?Sized + Retained> Retained for Rc<T> {}

// SAFETY: What it holds is `Retained`, and `trace` traces all of it.
unsafe impl<K: Retained, V: Retained, S> Retained for HashMap<K, V, S> {}

// SAFETY: What it holds is `Retained`, and `trace` traces all of it.
unsafe impl<K: Retained, S> Retained for HashSet<K, S> {}

// SAFETY: What it holds is `Retained`, and `trace` traces all of it.
unsafe impl<K: Retained, V: Retained> Retained for BTreeMap<K, V> {}

// SAFETY: What it holds is `Retained`, and `trace` traces all of it.
unsafe impl<K: Retained> Retained for BTreeSet<K> {}

// SAFETY: What it holds is `Retained`, and `trace` traces all of it.
unsafe impl<T: Retained> Retained for thin_vec::ThinVec<T> {}

// SAFETY: What it holds is `Retained`, and `trace` traces all of it.
unsafe impl<T: Retained> Retained for std::ops::Range<T> {}

// SAFETY: What it holds is `Retained`, and `trace` traces all of it.
unsafe impl<T: Retained> Retained for std::ops::RangeInclusive<T> {}

// SAFETY: What it holds is `Retained`, and `trace` traces all of it.
unsafe impl<K: Retained, V: Retained, S> Retained for hashbrown::HashMap<K, V, S> {}

// SAFETY: What it holds is `Retained`, and `trace` traces all of it.
unsafe impl<K: Retained, S> Retained for hashbrown::HashSet<K, S> {}

// SAFETY: What it holds is `Retained`, and `trace` traces all of it.
unsafe impl<K: Retained, V: Retained, S> Retained for indexmap::IndexMap<K, V, S> {}

// SAFETY: What it holds is `Retained`, and `trace` traces all of it.
unsafe impl<K: Retained, S> Retained for indexmap::IndexSet<K, S> {}

#[cfg(feature = "ordermap")]
// SAFETY: What it holds is `Retained`, and `trace` traces all of it.
unsafe impl<K: Retained, V: Retained, S> Retained for ordermap::OrderMap<K, V, S> {}

#[cfg(feature = "ordermap")]
// SAFETY: What it holds is `Retained`, and `trace` traces all of it.
unsafe impl<K: Retained, S> Retained for ordermap::OrderSet<K, S> {}

#[cfg(feature = "rayon")]
// SAFETY: What it holds is `Retained`, and `trace` traces all of it.
unsafe impl<L: Retained, R: Retained> Retained for rayon::iter::Either<L, R> {}

#[cfg(feature = "triomphe")]
// SAFETY: What it holds is `Retained`, and `trace` traces all of it.
unsafe impl<T: ?Sized + Retained> Retained for triomphe::Arc<T> {}

macro_rules! trace_tuple {
    ($($t:ident),+) => {
        // SAFETY: Every element is `Retained`, and `trace` traces every element.
        unsafe impl<$($t: Retained),+> Retained for ($($t,)+) {}

        impl<$($t: Trace),+> Trace for ($($t,)+) {
            #[allow(non_snake_case)]
            fn trace(&self, tracer: &mut impl Tracer) {
                let ($($t,)+) = self;
                $($t.trace(tracer);)+
            }
        }
    };
}

trace_tuple!(A);
trace_tuple!(A, B);
trace_tuple!(A, B, C);
trace_tuple!(A, B, C, D);
trace_tuple!(A, B, C, D, E);
trace_tuple!(A, B, C, D, E, F);
trace_tuple!(A, B, C, D, E, F, G);
trace_tuple!(A, B, C, D, E, F, G, H);
trace_tuple!(A, B, C, D, E, F, G, H, I);
trace_tuple!(A, B, C, D, E, F, G, H, I, J);
trace_tuple!(A, B, C, D, E, F, G, H, I, J, K);
trace_tuple!(A, B, C, D, E, F, G, H, I, J, K, L);

/// Picks how a query's output says its handles: an output that is [`Trace`] says them, and any other, which
/// is `'static` or is checked not to hold any, says nothing.
#[doc(hidden)]
pub mod dispatch {
    use std::marker::PhantomData;

    use super::{Trace, Tracer};

    pub struct Dispatch<T>(PhantomData<T>);

    impl<T: Trace> Dispatch<T> {
        pub fn trace(value: &T, tracer: &mut impl Tracer) {
            value.trace(tracer);
        }
    }

    pub trait Fallback<T> {
        fn trace(value: &T, tracer: &mut impl Tracer);
    }

    impl<T> Fallback<T> for Dispatch<T> {
        fn trace(_: &T, _: &mut impl Tracer) {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tracer that records the addresses it is told of.
    #[derive(Default)]
    struct Seen(Vec<usize>);

    impl Tracer for Seen {
        fn mark(&mut self, address: usize) {
            self.0.push(address);
        }
    }

    struct Thing(usize);

    impl Handle for Thing {
        fn address(&self) -> usize {
            self.0
        }
    }

    handle! {
        impl<> Thing;
    }

    #[test]
    fn a_container_says_every_handle_it_holds() {
        let mut seen = Seen::default();
        let held = (
            vec![Thing(1), Thing(2)],
            Some(Box::new(Thing(3))),
            HashMap::from([(1_u32, [Thing(4), Thing(5)])]),
            7_usize,
        );
        held.trace(&mut seen);
        seen.0.sort_unstable();
        assert_eq!(seen.0, [1, 2, 3, 4, 5]);
    }

    #[test]
    fn a_value_with_no_handle_says_nothing() {
        let mut seen = Seen::default();
        (String::from("a"), 1_u8, Some(2_i32)).trace(&mut seen);
        assert!(seen.0.is_empty());
    }
}
