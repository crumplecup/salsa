//! A value that the running query read is held and used again without being read again, and the query
//! depends on it all the same.

use std::sync::atomic::{AtomicUsize, Ordering};

use salsa::Setter;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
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
#[derive(Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl TestDb {
    fn open() -> (Self, salsa::Outside<Self>) {
        let (storage, outside) = salsa::Storage::open();
        (Self { storage }, outside)
    }
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

static DOUBLED: AtomicUsize = AtomicUsize::new(0);

#[salsa::input]
struct Cell {
    value: u32,
}

/// A new cell, as the database holds it.
fn cell(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    value: u32,
) -> salsa::Detached<Cell, TestDb> {
    outside
        .session(db, |session| {
            let made = Cell::new_in(session, value).key();
            session.detach(made)
        })
        .unwrap()
}

#[salsa::tracked(returns(copy))]
fn double<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    cell: salsa::Branded<'db, 'b, Cell>,
) -> Result<u32, salsa::Stopped> {
    DOUBLED.fetch_add(1, Ordering::SeqCst);
    Ok(*Cell::value_in(query.slotted(cell), query) * 2)
}

/// Reads `double` once, and uses what it read a thousand times.
#[salsa::tracked(returns(copy))]
fn many_doubles<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    cell: salsa::Branded<'db, 'b, Cell>,
) -> Result<u32, salsa::Stopped> {
    let doubled = double::in_query(query, cell)?;
    Ok((0..1000).map(|_| *doubled).sum())
}

/// What a query that is keyed on a cell gives for it.
macro_rules! ask {
    ($outside:expr, $db:expr, $query:ident, $cell:expr) => {{
        let cell = $cell;
        $outside
            .session($db, |session| {
                $query::in_session(session, session.attach(cell).unwrap()).unwrap()
            })
            .unwrap()
    }};
}

#[test]
fn a_value_that_a_query_read_is_used_without_being_read_again() {
    let (db, mut outside) = TestDb::open();
    let cell = cell(&mut outside, &db, 4);
    assert_eq!(ask!(outside, &db, many_doubles, cell), 8 * 1000);
    assert_eq!(DOUBLED.load(Ordering::SeqCst), 1);
}

#[test]
fn a_query_depends_on_a_value_that_it_read_and_held() {
    let (mut db, mut outside) = TestDb::open();
    let cell = cell(&mut outside, &db, 4);
    assert_eq!(ask!(outside, &db, many_doubles, cell), 8_000);

    // The dependency was recorded, so a change runs it again: a value that it had held without reading
    // would leave this at what it was.
    Cell::set_value(&mut outside, cell, &mut db).unwrap().to(5);
    assert_eq!(ask!(outside, &db, many_doubles, cell), 10_000);
}

// A tracked method is a query like any other, named by its type and the method.

static TRIPLED: AtomicUsize = AtomicUsize::new(0);

#[salsa::tracked]
impl Cell {
    #[salsa::tracked(returns(copy))]
    fn tripled<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
        this: salsa::Branded<'db, 'b, Cell>,
    ) -> Result<u32, salsa::Stopped> {
        TRIPLED.fetch_add(1, Ordering::SeqCst);
        Ok(*Cell::value_in(query.slotted(this), query) * 3)
    }

    /// An associated function of one salsa struct is keyed as a method of it is.
    #[salsa::tracked(returns(copy))]
    fn quadrupled<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
        this: salsa::Branded<'db, 'b, Cell>,
    ) -> Result<u32, salsa::Stopped> {
        Ok(*Cell::value_in(query.slotted(this), query) * 4)
    }

    /// More than one input is interned, so it is called and not read by key.
    #[salsa::tracked(returns(copy))]
    fn scaled<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
        this: salsa::Branded<'db, 'b, Cell>,
        by: u32,
    ) -> Result<u32, salsa::Stopped> {
        Ok(*Cell::value_in(query.slotted(this), query) * by)
    }
}

/// Reads the methods once, and holds what it read.
#[salsa::tracked(returns(copy))]
fn many_triples<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    cell: salsa::Branded<'db, 'b, Cell>,
) -> Result<u32, salsa::Stopped> {
    let tripled = Cell_tripled::in_query(query, cell)?;
    let quadrupled = Cell_quadrupled::in_query(query, cell)?;
    Ok((0..100).map(|_| *tripled + *quadrupled).sum())
}

#[test]
fn a_tracked_method_is_read_and_held() {
    let (db, mut outside) = TestDb::open();
    let cell = cell(&mut outside, &db, 2);
    assert_eq!(ask!(outside, &db, many_triples, cell), 100 * (6 + 8));
    assert_eq!(TRIPLED.load(Ordering::SeqCst), 1);
}

#[test]
fn a_query_depends_on_a_method_it_read() {
    let (mut db, mut outside) = TestDb::open();
    let cell = cell(&mut outside, &db, 2);
    assert_eq!(ask!(outside, &db, many_triples, cell), 1400);

    Cell::set_value(&mut outside, cell, &mut db).unwrap().to(3);
    assert_eq!(ask!(outside, &db, many_triples, cell), 100 * (9 + 12));
}

#[test]
fn a_method_is_called_with_all_its_keys() {
    let (db, mut outside) = TestDb::open();
    let cell = cell(&mut outside, &db, 5);
    outside
        .session(&db, |session| {
            let key = session.attach(cell).unwrap();
            assert_eq!(Cell_scaled::in_session(session, key, 7).unwrap(), 35);
            assert_eq!(Cell_tripled::in_session(session, key).unwrap(), 15);
        })
        .unwrap();
}
