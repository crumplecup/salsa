#![cfg(feature = "inventory")]

//! A value that the running query read is held and used again without being read again, and the query
//! depends on it all the same.

use std::sync::atomic::{AtomicUsize, Ordering};

use salsa::{Database, Setter};

static DOUBLED: AtomicUsize = AtomicUsize::new(0);

#[salsa::input]
struct Cell {
    value: u32,
}

#[salsa::tracked(returns(copy))]
fn double(db: &dyn Database, cell: Cell) -> u32 {
    DOUBLED.fetch_add(1, Ordering::SeqCst);
    *cell.value(db) * 2
}

/// Reads `double` once, and uses what it read a thousand times.
#[salsa::tracked(returns(copy))]
fn many_doubles(db: &dyn Database, cell: Cell) -> u32 {
    salsa::with_query(db, |query| {
        let key = query.adopt(cell);
        let doubled = double::in_query(query, key);
        (0..1000).map(|_| *doubled).sum()
    })
}

#[test]
fn a_value_that_a_query_read_is_used_without_being_read_again() {
    let db = salsa::DatabaseImpl::default();
    let cell = Cell::new(&db, 4);
    assert_eq!(many_doubles(&db, cell), 8 * 1000);
    assert_eq!(DOUBLED.load(Ordering::SeqCst), 1);
}

#[test]
fn a_query_depends_on_a_value_that_it_read_and_held() {
    let mut db = salsa::DatabaseImpl::default();
    let cell = Cell::new(&db, 4);
    assert_eq!(many_doubles(&db, cell), 8_000);

    // The dependency was recorded, so a change runs it again: a value that it had held without reading
    // would leave this at what it was.
    cell.set_value(&mut db).to(5);
    assert_eq!(many_doubles(&db, cell), 10_000);
}
