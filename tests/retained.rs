//! A value that holds handles a collection traces is kept across revisions without being a `SalsaValue`,
//! and without an `unsafe impl` in the type that holds them.

use std::marker::PhantomData;

use salsa::{Database, Handle, Setter, Trace, Tracer};

/// A handle to something a collection frees, named by the database lifetime.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Thing<'db>(usize, PhantomData<&'db ()>);

impl Handle for Thing<'_> {
    fn address(&self) -> usize {
        self.0
    }
}

salsa::handle! {
    impl<'db> Thing<'db>;
}

/// What holds several, which derives what it needs: every field must be `Retained`, and all are traced.
#[derive(Clone, PartialEq, Eq, Hash, Debug, salsa::Retained)]
struct Pair<'db> {
    first: Thing<'db>,
    rest: Vec<Thing<'db>>,
    count: u32,
}

#[derive(Default)]
struct Seen(Vec<usize>);

impl Tracer for Seen {
    fn mark(&mut self, address: usize) {
        self.0.push(address);
    }
}

#[salsa::input]
struct Input {
    n: usize,
}

#[salsa::tracked]
struct Holder<'db> {
    pair: Pair<'db>,
}

#[salsa::tracked]
fn pair_of<'db>(db: &'db dyn Database, input: Input) -> Pair<'db> {
    let n = *input.n(db);
    Pair {
        first: Thing(n, PhantomData),
        rest: vec![Thing(n + 1, PhantomData), Thing(n + 2, PhantomData)],
        count: 3,
    }
}

#[salsa::tracked]
fn holder_of<'db>(db: &'db dyn Database, input: Input) -> Holder<'db> {
    Holder::new(db, pair_of(db, input).clone())
}

#[test]
fn a_derived_value_is_a_query_output_and_a_field_and_says_every_handle() {
    let mut db = salsa::DatabaseImpl::new();
    let input = Input::new(&db, 10);
    assert_eq!(pair_of(&db, input).count, 3);
    assert_eq!(holder_of(&db, input).pair(&db).first.0, 10);

    input.set_n(&mut db).to(20);
    let mut seen = Seen::default();
    holder_of(&db, input).pair(&db).trace(&mut seen);
    seen.0.sort_unstable();
    assert_eq!(seen.0, [20, 21, 22]);
}
