//! A value that the running query read is held and used again without being read again, and the query
//! depends on it all the same.

use std::sync::atomic::{AtomicUsize, Ordering};

use salsa::Setter;

trait Needs:
    salsa::Database
    + salsa::Has<Cell>
    + salsa::Has<double>
    + salsa::Has<many_doubles>
    + salsa::Has<Cell_tripled>
    + salsa::Has<Cell_quadrupled>
    + salsa::Has<Cell_scaled>
    + salsa::Has<many_triples>
{
}

#[salsa::db(jars(
    Cell,
    double,
    many_doubles,
    Cell_tripled,
    Cell_quadrupled,
    Cell_scaled,
    many_triples
))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

static DOUBLED: AtomicUsize = AtomicUsize::new(0);

#[salsa::input]
struct Cell {
    value: u32,
}

#[salsa::tracked(returns(copy))]
fn double(db: &impl Needs, cell: Cell) -> u32 {
    DOUBLED.fetch_add(1, Ordering::SeqCst);
    *cell.value(db) * 2
}

/// Reads `double` once, and uses what it read a thousand times.
#[salsa::tracked(returns(copy))]
fn many_doubles(db: &impl Needs, cell: Cell) -> u32 {
    salsa::with_query(db, |query| {
        let key = query.adopt(cell).unwrap();
        let doubled = double::in_query(query, key);
        (0..1000).map(|_| *doubled).sum()
    })
    .unwrap()
}

#[test]
fn a_value_that_a_query_read_is_used_without_being_read_again() {
    let db = TestDb::default();
    let cell = Cell::new(&db, 4);
    assert_eq!(many_doubles(&db, cell), 8 * 1000);
    assert_eq!(DOUBLED.load(Ordering::SeqCst), 1);
}

#[test]
fn a_query_depends_on_a_value_that_it_read_and_held() {
    let mut db = TestDb::default();
    let cell = Cell::new(&db, 4);
    assert_eq!(many_doubles(&db, cell), 8_000);

    // The dependency was recorded, so a change runs it again: a value that it had held without reading
    // would leave this at what it was.
    cell.set_value(&mut db).to(5);
    assert_eq!(many_doubles(&db, cell), 10_000);
}

// A tracked method is defined inside its own body, where nothing outside can name it: it gives out a value that is it.

static TRIPLED: AtomicUsize = AtomicUsize::new(0);

#[salsa::tracked]
impl Cell {
    #[salsa::tracked(returns(copy))]
    fn tripled(self, db: &impl Needs) -> u32 {
        TRIPLED.fetch_add(1, Ordering::SeqCst);
        *self.value(db) * 3
    }

    /// An associated function of one salsa struct is keyed as a method of it is.
    #[salsa::tracked(returns(copy))]
    fn quadrupled(db: &impl Needs, this: Cell) -> u32 {
        *this.value(db) * 4
    }

    /// More than one input is interned, so it is called and not read by key.
    #[salsa::tracked(returns(copy))]
    fn scaled(self, db: &impl Needs, by: u32) -> u32 {
        *self.value(db) * by
    }
}

/// Reads the method once through what it gives out, and holds what it read.
#[salsa::tracked(returns(copy))]
fn many_triples(db: &impl Needs, cell: Cell) -> u32 {
    use salsa::plumbing::KeyedFn;
    salsa::with_query(db, |query| {
        let key = query.adopt(cell).unwrap();
        let tripled = Cell_tripled::handle().read(query, key);
        let quadrupled = Cell_quadrupled::handle().read(query, key);
        (0..100).map(|_| *tripled + *quadrupled).sum()
    })
    .unwrap()
}

#[test]
fn a_tracked_method_is_read_through_what_it_gives_out_and_held() {
    let db = TestDb::default();
    let cell = Cell::new(&db, 2);
    assert_eq!(many_triples(&db, cell), 100 * (6 + 8));
    assert_eq!(TRIPLED.load(Ordering::SeqCst), 1);
}

#[test]
fn a_query_depends_on_a_method_it_read_through_what_it_gives_out() {
    let mut db = TestDb::default();
    let cell = Cell::new(&db, 2);
    assert_eq!(many_triples(&db, cell), 1400);

    cell.set_value(&mut db).to(3);
    assert_eq!(many_triples(&db, cell), 100 * (9 + 12));
}

#[test]
fn what_a_method_gives_out_calls_it_as_the_method_is_called() {
    use salsa::plumbing::TrackedFn;
    let db = TestDb::default();
    let dyn_db = &db;
    let cell = Cell::new(&db, 5);

    assert_eq!(Cell_scaled::handle().call(dyn_db, (cell, 7)), 35);
    assert_eq!(cell.scaled(dyn_db, 7), 35);
    assert_eq!(Cell_tripled::handle().call(dyn_db, (cell,)), 15);
}
