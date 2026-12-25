//! What can become of the slot of a struct is a type of its kind: a tracked struct can be gone, and so can an interned value that is
//! reclaimed (every one but `revisions = usize::MAX`), an input cannot, and a supertype can be gone when one of its variants can. A read of the memos of a slot by an id that may be stale has to ask, and for a kind that
//! is never gone it has nothing to ask.

use salsa::plumbing::{Immortal, Mortal, SalsaStructInDb};

#[salsa::input(debug)]
struct Input {
    value: u32,
}

#[salsa::interned(debug)]
struct Interned<'db> {
    value: u32,
}

#[salsa::tracked(debug)]
struct Tracked<'db> {
    value: u32,
}

#[salsa::interned(debug, revisions = usize::MAX)]
struct Kept<'db> {
    value: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, salsa::Supertype)]
enum Never<'db> {
    Input(Input),
    Kept(Kept<'db>),
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, salsa::Supertype)]
enum Reclaimed<'db> {
    Input(Input),
    Interned(Interned<'db>),
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, salsa::Supertype)]
enum Sometimes<'db> {
    Input(Input),
    Tracked(Tracked<'db>),
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, salsa::Supertype)]
enum Nested<'db> {
    Never(Never<'db>),
    Sometimes(Sometimes<'db>),
}

/// Compiles only if the fate of `S` is `F`. (An interned struct is `Mortal` as a type, and says by its flag whether it reclaims.)
const fn is<S: SalsaStructInDb<Fate = F>, F>() {}

const _: () = {
    is::<Input, Immortal>();
    is::<Interned<'static>, Mortal>();
    is::<Kept<'static>, Mortal>();
    is::<Reclaimed<'static>, Mortal>();
    is::<Tracked<'static>, Mortal>();
    is::<Never<'static>, Immortal>();
    is::<Sometimes<'static>, Mortal>();
    is::<Nested<'static>, Mortal>();
};

/// The flag that a read of the memos of a slot looks at is what the fate says.
const _: () = {
    assert!(!<Input as SalsaStructInDb>::CAN_BE_GONE);
    assert!(!<Kept<'static> as SalsaStructInDb>::CAN_BE_GONE);
    assert!(!<Never<'static> as SalsaStructInDb>::CAN_BE_GONE);
    assert!(<Interned<'static> as SalsaStructInDb>::CAN_BE_GONE);
    assert!(<Reclaimed<'static> as SalsaStructInDb>::CAN_BE_GONE);
    assert!(<Tracked<'static> as SalsaStructInDb>::CAN_BE_GONE);
    assert!(<Sometimes<'static> as SalsaStructInDb>::CAN_BE_GONE);
    assert!(<Nested<'static> as SalsaStructInDb>::CAN_BE_GONE);
};

/// What a query with several arguments may take: everything but a tracked struct.
const _: () = {
    assert!(<Input as SalsaStructInDb>::REOPENABLE);
    assert!(<Interned<'static> as SalsaStructInDb>::REOPENABLE);
    assert!(<Reclaimed<'static> as SalsaStructInDb>::REOPENABLE);
    assert!(!<Tracked<'static> as SalsaStructInDb>::REOPENABLE);
    assert!(!<Sometimes<'static> as SalsaStructInDb>::REOPENABLE);
    assert!(!<Nested<'static> as SalsaStructInDb>::REOPENABLE);
};

#[test]
fn the_kinds_have_the_fates_that_were_checked_at_compile_time() {}
