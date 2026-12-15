#![cfg(all(feature = "statistics", feature = "inventory"))]

//! What the fetches of a query did, by query: a hit is a fetch that found its memo current, and a cold
//! one is every other, which verified the memo, restored it, or ran the query.

use salsa::{Database, FetchCounts, Setter};

#[salsa::input]
struct Cell {
    value: u32,
}

#[salsa::tracked(returns(copy))]
fn double(db: &dyn Database, cell: Cell) -> u32 {
    *cell.value(db) * 2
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
    let mut db = salsa::DatabaseImpl::default();
    let cell = Cell::new(&db, 3);

    assert_eq!(double(&db, cell), 6);
    assert_eq!(
        counts(),
        FetchCounts {
            hits: 0,
            cold: 1,
            executed: 1
        }
    );

    for _ in 0..3 {
        assert_eq!(double(&db, cell), 6);
    }
    assert_eq!(counts().hits, 3);

    // A session reads the same memo, and its hits are hits.
    salsa::with_session(&db as &dyn Database, |session| {
        let key = session.adopt(cell);
        assert_eq!(double::in_session(session, key), 6);
        assert_eq!(double::in_session(session, key), 6);
    })
    .unwrap();
    assert_eq!(counts().hits, 5);

    // A write makes the memo out of date, so the next fetch is cold and runs the query again.
    cell.set_value(&mut db).to(4);
    assert_eq!(double(&db, cell), 8);
    assert_eq!(
        counts(),
        FetchCounts {
            hits: 5,
            cold: 2,
            executed: 2
        }
    );
}
