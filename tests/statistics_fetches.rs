#![cfg(feature = "statistics")]

//! What the fetches of a query did, by query: a hit is a fetch that found its memo current, and a cold
//! one is every other, which verified the memo, restored it, or ran the query.

use salsa::{FetchCounts, Setter};

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<Cell>
    + salsa::Has<double>
    + salsa::Has<quad>
{
}

#[salsa::db(jars(Cell, double, quad))]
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
    Ok(*Cell::value_in(query.slotted(cell), query) * 2)
}

#[salsa::tracked(returns(copy))]
fn quad<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    cell: salsa::Branded<'db, 'b, Cell>,
) -> Result<u32, salsa::Stopped> {
    // The first read runs `double` and is not a hit, and the rest are.
    Ok(double::in_session(query, cell).unwrap()
        + double::in_session(query, cell).unwrap()
        + double::in_session(query, cell).unwrap()
        + double::in_session(query, cell).unwrap())
}

/// What a query that is keyed on a cell gives for it, asked of the database.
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

fn counts() -> FetchCounts {
    salsa::fetches_by_ingredient()
        .into_iter()
        .find(|(name, _)| name.ends_with("double"))
        .map(|(_, counts)| counts)
        .unwrap_or_default()
}

#[test]
fn a_fetch_is_counted_as_a_hit_or_a_cold_one_and_a_run_is_counted() {
    let (mut db, mut outside) = TestDb::open();
    let cell = cell(&mut outside, &db, 3);

    assert_eq!(ask!(outside, &db, double, cell), 6);
    assert_eq!(
        counts(),
        FetchCounts {
            hits: 0,
            cold: 1,
            executed: 1
        }
    );

    for _ in 0..3 {
        assert_eq!(ask!(outside, &db, double, cell), 6);
    }
    assert_eq!(counts().hits, 3);

    // A session reads the same memo, and its hits are hits.
    outside
        .session(&db, |session| {
            let key = session.attach(cell).unwrap();
            assert_eq!(double::in_session(session, key).unwrap(), 6);
            assert_eq!(double::in_session(session, key).unwrap(), 6);
        })
        .unwrap();
    assert_eq!(counts().hits, 5);

    // A write makes the memo out of date, so the next fetch is cold and runs the query again.
    Cell::set_value(&mut outside, cell, &mut db).to(4);
    assert_eq!(ask!(outside, &db, double, cell), 8);
    assert_eq!(
        counts(),
        FetchCounts {
            hits: 5,
            cold: 2,
            executed: 2
        }
    );
}

#[test]
fn a_hit_is_counted_for_the_query_that_made_it() {
    let (db, mut outside) = TestDb::open();
    let cell = cell(&mut outside, &db, 1);

    assert_eq!(ask!(outside, &db, quad, cell), 8);
    assert_eq!(ask!(outside, &db, double, cell), 2);

    let hits = |reader: Option<&str>, read: &str| -> u64 {
        salsa::hits_by_reader()
            .into_iter()
            .filter(|(r, q, _)| {
                q.ends_with(read) && r.map(|r| r.ends_with("quad")) == reader.map(|_| true)
            })
            .map(|(_, _, n)| n)
            .sum()
    };
    // `quad` read `double` four times: one ran it, and three found it.
    assert_eq!(hits(Some("quad"), "double"), 3);
    // The read from the test, with no query running, is a hit of its own and is not `quad`'s.
    assert_eq!(hits(None, "double"), 1);
}

#[test]
fn a_read_is_new_the_first_time_a_query_makes_it_and_a_repeat_after() {
    let (db, mut outside) = TestDb::open();
    let cell = cell(&mut outside, &db, 1);

    // `quad` reads `double` four times, which is one dependency and three repeats.
    assert_eq!(ask!(outside, &db, quad, cell), 8);

    let (new, repeat) = salsa::reads_by_ingredient()
        .into_iter()
        .filter(|(name, _)| name.ends_with("double"))
        .fold((0, 0), |(n, r), (_, (new, repeat))| (n + new, r + repeat));
    assert_eq!((new, repeat), (1, 3));
}
