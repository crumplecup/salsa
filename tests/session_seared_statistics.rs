#![cfg(all(feature = "inventory", feature = "statistics"))]

//! What holding a value is for: the reads that repeat one the query already made are the ones that go away.

use salsa::Database;

#[salsa::input]
struct Cell {
    value: u32,
}

#[salsa::tracked(returns(copy))]
fn double(db: &dyn Database, cell: Cell) -> u32 {
    *cell.value(db) * 2
}

/// Reads it again every time.
#[salsa::tracked(returns(copy))]
fn read_each_time(db: &dyn Database, cell: Cell) -> u32 {
    salsa::with_query(db, |query| {
        let key = query.adopt(cell);
        (0..100).map(|_| double::in_session(query, key)).sum()
    })
}

/// Reads it once.
#[salsa::tracked(returns(copy))]
fn read_once(db: &dyn Database, cell: Cell) -> u32 {
    salsa::with_query(db, |query| {
        let key = query.adopt(cell);
        let doubled = double::in_query(query, key);
        (0..100).map(|_| *doubled).sum()
    })
}

fn reads_of_double() -> (u64, u64) {
    salsa::reads_by_ingredient()
        .into_iter()
        .filter(|(name, _)| name.ends_with("double"))
        .fold((0, 0), |(n, r), (_, (new, repeat))| (n + new, r + repeat))
}

#[test]
fn reading_each_time_repeats_the_read_and_holding_does_not() {
    let db = salsa::DatabaseImpl::default();
    let cell = Cell::new(&db, 1);

    assert_eq!(read_each_time(&db, cell), 200);
    assert_eq!(reads_of_double(), (1, 99));
}

#[test]
fn holding_the_value_is_one_read() {
    let db = salsa::DatabaseImpl::default();
    let cell = Cell::new(&db, 1);

    assert_eq!(read_once(&db, cell), 200);
    assert_eq!(reads_of_double(), (1, 0));
}
