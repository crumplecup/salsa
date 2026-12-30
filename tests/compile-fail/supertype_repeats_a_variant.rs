//! A variant is a variant of a supertype once: the relation between them is said by one impl, so the same type twice is refused where the
//! enum is written, and not when the database registers it.

#[salsa::interned(unsafe(no_lifetime), revisions = usize::MAX, debug)]
struct Name {
    text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, salsa::Supertype)]
enum Twice {
    First(Name),
    Second(Name),
}

fn main() {}
