//! The marking of a collection: which values are kept, and the visitor that what a collection walks is bound by.
//!
//! A collection keeps a value that something holds (a [`Pinned`](crate::Pinned)) or that the walk of what the
//! database keeps said ([`Tracer`](crate::Tracer)), and what each of them reaches. What a value reaches is found by
//! walking it with a [`Marker`] as the visitor: a type that is [`GenericTypeVisitable<Marker>`] says that it visits every
//! field (that is the contract of the trait, which is unsafe to implement by hand and derived otherwise), so a value of
//! such a type is walked whole. [`Erasure::walked`](crate::Erasure::walked) is made of that bound, which the compiler
//! checks, and no one says that a type is walked.

use rustc_hash::FxHashSet;

/// The visitor of a collection's walk, and what it has marked.
#[derive(Default)]
pub struct Marker {
    /// Where the values that are kept are.
    alive: FxHashSet<usize>,
    /// Where the values that a walk of what the database keeps said are.
    traced: FxHashSet<usize>,
}

impl Marker {
    /// The value at `address` is kept, if it was not before: whether it is new, which is whether what it reaches is
    /// still to be walked.
    #[inline]
    pub fn keep(&mut self, address: usize) -> bool {
        self.alive.insert(address)
    }

    /// Whether the value at `address` is kept.
    #[inline]
    pub fn is_kept(&self, address: usize) -> bool {
        self.alive.contains(&address)
    }

    /// Whether the walk of what the database keeps said the value at `address`.
    #[inline]
    pub fn is_traced(&self, address: usize) -> bool {
        self.traced.contains(&address)
    }

    /// How many values the walk said.
    pub fn traced_len(&self) -> usize {
        self.traced.len()
    }

    /// Room for `total` values to be kept, and none yet.
    pub fn reset(&mut self, total: usize) {
        self.alive.clear();
        self.alive.reserve(total);
    }
}

impl crate::Tracer for Marker {
    #[inline]
    fn mark(&mut self, address: usize) {
        self.traced.insert(address);
    }
}
