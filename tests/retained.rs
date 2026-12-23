//! A value that holds handles a collection traces is kept across revisions without being a `SalsaValue`,
//! and without an `unsafe impl` in the type that holds them.

use std::marker::PhantomData;

use salsa::{Handle, Setter, Trace, Tracer};

trait Needs:
    salsa::Database
    + salsa::Has<Input>
    + salsa::Has<Holder<'static>>
    + salsa::Has<Interned<'static>>
    + salsa::Has<Key<'static>>
    + salsa::Has<Maker<'static>>
    + salsa::Has<pair_of>
    + salsa::Has<holder_of>
    + salsa::Has<plain>
    + salsa::Has<pair_of_key>
    + salsa::Has<make>
    + salsa::Has<pair_of_maker>
    + salsa::Has<by_thing>
{
}

#[salsa::db(jars(Input, Holder<'static>, Interned<'static>, Key<'static>, Maker<'static>, pair_of, holder_of, plain, pair_of_key, make, pair_of_maker, by_thing))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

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
fn pair_of<'db>(db: &'db impl Needs, input: Input) -> Pair<'db> {
    let n = *input.n(db);
    Pair {
        first: Thing(n, PhantomData),
        rest: vec![Thing(n + 1, PhantomData), Thing(n + 2, PhantomData)],
        count: 3,
    }
}

#[salsa::tracked]
fn holder_of<'db>(db: &'db impl Needs, input: Input) -> salsa::Detached<Holder<'static>, _> {
    salsa::with_query(db, |query| {
        query.detach(
            query
                .adopt({ Holder::new(db, pair_of(db, input).clone()) })
                .unwrap(),
        )
    })
    .unwrap()
}

#[test]
fn a_derived_value_is_a_query_output_and_a_field_and_says_every_handle() {
    let mut db = TestDb::default();
    let input = Input::new(&db, 10);
    assert_eq!(pair_of(&db, input).count, 3);
    assert_eq!(holder_of(&db, input).to_db(&db).pair(&db).first.0, 10);

    input.set_n(&mut db).to(20);
    let mut seen = Seen::default();
    holder_of(&db, input).to_db(&db).pair(&db).trace(&mut seen);
    seen.0.sort_unstable();
    assert_eq!(seen.0, [20, 21, 22]);
}

#[salsa::tracked]
fn plain(db: &impl Needs, input: Input) -> u32 {
    u32::try_from(*input.n(db)).unwrap()
}

/// The walker says every handle that any memo holds, and only those: a memo of a query whose output
/// holds none says nothing.
#[cfg(feature = "persistence")]
#[test]
fn the_walker_says_every_handle_the_memos_hold() {
    let mut db = TestDb::default();
    let a = Input::new(&db, 100);
    let b = Input::new(&db, 200);
    pair_of(&db, a);
    pair_of(&db, b);
    plain(&db, a);

    let mut seen = Seen::default();
    salsa::Database::trace_handles(&mut db, &mut seen);
    seen.0.sort_unstable();
    assert_eq!(seen.0, [100, 101, 102, 200, 201, 202]);

    // A memo that is read again after a change says its new handles, not its old.
    a.set_n(&mut db).to(300);
    pair_of(&db, a);
    let mut seen = Seen::default();
    salsa::Database::trace_handles(&mut db, &mut seen);
    seen.0.sort_unstable();
    assert_eq!(seen.0, [200, 201, 202, 300, 301, 302]);
}

/// The fields of tracked structs are walked too: the holder's field and the memo of the query it was cloned
/// from each say the same handles.
#[cfg(feature = "persistence")]
#[test]
fn the_walker_says_the_handles_in_struct_fields() {
    let mut db = TestDb::default();
    let a = Input::new(&db, 500);
    holder_of(&db, a);

    let mut seen = Seen::default();
    salsa::Database::trace_handles(&mut db, &mut seen);
    seen.0.sort_unstable();
    assert_eq!(seen.0, [500, 500, 501, 501, 502, 502]);
}

#[salsa::interned]
struct Interned<'db> {
    thing: Thing<'db>,
}

#[cfg(feature = "persistence")]
#[test]
fn the_walker_says_the_handles_in_interned_fields() {
    let mut db = TestDb::default();
    Interned::new(&db, Thing(900, PhantomData));
    Interned::new(&db, Thing(901, PhantomData));

    let mut seen = Seen::default();
    salsa::Database::trace_handles(&mut db, &mut seen);
    seen.0.sort_unstable();
    assert_eq!(seen.0, [900, 901]);
}

/// The exclusive proof says the same handles, so a caller can trace and then take the sole proof from it.
#[cfg(feature = "persistence")]
#[test]
fn the_exclusive_proof_says_the_handles_too() {
    let mut db = TestDb::default();
    let a = Input::new(&db, 700);
    pair_of(&db, a);

    let mut seen = Seen::default();
    {
        let mut exclusive = salsa::Database::exclusive(&mut db);
        exclusive.trace_handles(&mut seen);
    }
    seen.0.sort_unstable();
    assert_eq!(seen.0, [700, 701, 702]);
}

/// A counted handle: nothing stale (it is a `SalsaValue`), and yet it says where it is, as a type that is
/// kept by a count and traced both is while one replaces the other.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
struct Counted(usize);

impl Handle for Counted {
    fn address(&self) -> usize {
        self.0
    }
}

salsa::handle! {
    impl<> Counted;
}

// SAFETY: It holds a count of what it names, which keeps it, so nothing about it goes stale.
unsafe impl salsa::SalsaValue for Counted {}

#[derive(Clone, PartialEq, Eq, Hash, Debug, salsa::SalsaValue)]
struct Holds {
    counted: Counted,
    others: Vec<Counted>,
    name: String,
}

/// Deriving `SalsaValue` does not drop what its fields say.
#[test]
fn a_derived_salsa_value_says_what_its_fields_say() {
    let holds = Holds {
        counted: Counted(1),
        others: vec![Counted(2), Counted(3)],
        name: "x".into(),
    };
    let mut seen = Seen::default();
    holds.trace(&mut seen);
    seen.0.sort_unstable();
    assert_eq!(seen.0, [1, 2, 3]);
}

#[salsa::interned]
struct Key<'db> {
    n: usize,
}

#[salsa::tracked]
fn pair_of_key<'db>(db: &'db impl Needs, key: Key<'db>) -> Pair<'db> {
    let n = *key.n(db);
    Pair {
        first: Thing(n, PhantomData),
        rest: vec![Thing(n + 1, PhantomData)],
        count: 2,
    }
}

#[salsa::tracked]
struct Maker<'db> {
    n: usize,
}

#[salsa::tracked]
fn make<'db>(db: &'db impl Needs, input: Input) -> salsa::Detached<Maker<'static>, _> {
    salsa::with_query(db, |query| {
        query.detach(query.adopt({ Maker::new(db, *input.n(db)) }).unwrap())
    })
    .unwrap()
}

#[salsa::tracked]
fn pair_of_maker<'db>(db: &'db impl Needs, maker: Maker<'db>) -> Pair<'db> {
    let n = *maker.n(db);
    Pair {
        first: Thing(n, PhantomData),
        rest: vec![Thing(n + 1, PhantomData)],
        count: 2,
    }
}

/// A memo is found in the slot of whatever its query is asked of: an input (above), an interned value, or a tracked
/// struct. The slot is walked once, and says every memo in it.
#[cfg(feature = "persistence")]
#[test]
fn the_walker_says_the_memos_in_the_slots_of_interned_values_and_tracked_structs() {
    let mut db = TestDb::default();
    let key = Key::new(&db, 1000);
    pair_of_key(&db, key);
    let input = Input::new(&db, 2000);
    let maker = make(&db, input);
    pair_of_maker(&db, maker.to_db(&db));

    let mut seen = Seen::default();
    salsa::Database::trace_handles(&mut db, &mut seen);
    seen.0.sort_unstable();
    assert_eq!(seen.0, [1000, 1001, 2000, 2001]);
}

#[salsa::tracked]
fn by_thing<'db>(db: &'db impl Needs, input: Input, thing: Thing<'db>) -> usize {
    *input.n(db) + thing.0
}

/// A handle in the arguments of a query is held by the key the query's memo is found by, so the walk says it,
/// though the memo's own value holds none.
#[cfg(feature = "persistence")]
#[test]
fn the_walker_says_the_handles_in_the_arguments_of_a_query() {
    let mut db = TestDb::default();
    let input = Input::new(&db, 1);
    assert_eq!(*by_thing(&db, input, Thing(3000, PhantomData)), 3001);

    let mut seen = Seen::default();
    salsa::Database::trace_handles(&mut db, &mut seen);
    assert_eq!(seen.0, [3000]);
}
