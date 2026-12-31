//! A memo that a cycle's iteration has not settled is known to be so by holding an `Unsettled`, which only a round makes: by putting a
//! memo in it, or finding one there. Nothing that holds a memo can say that it is one.
use salsa::plumbing::function::{Inputs, Valued};
use salsa::plumbing::round::Unsettled;

fn pretend_unsettled<'a, C: Inputs>(memo: &'a Valued<C>) -> Unsettled<'a, C> {
    Unsettled {
        memo,
        current: true,
        round: std::marker::PhantomData,
    }
}

fn main() {}
