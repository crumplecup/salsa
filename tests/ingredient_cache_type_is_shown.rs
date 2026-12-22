//! A cache of an ingredient is not told by its caller that the jar's ingredient at an offset has the
//! type that was asked for: it looks, before it keeps the index, and what it keeps was looked at. A
//! position that is not of the type asked for is a panic where it is first asked, and no reference
//! of the wrong type is made.
#![cfg(all(feature = "accumulator"))]

use salsa::plumbing::{IngredientCache, ZalsaDatabase, accumulator};

trait Needs: salsa::Database + salsa::Has<Log> + salsa::Has<Cell> + salsa::Has<double> {}

#[salsa::db(jars(Log, Cell, double))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

#[salsa::accumulator]
struct Log(#[allow(dead_code)] u32);

#[salsa::input]
struct Cell {
    value: u32,
}

#[salsa::tracked]
fn double(db: &impl Needs, cell: Cell) -> u32 {
    *cell.value(db) * 2
}

#[test]
fn the_type_a_jar_has_at_its_offset_is_given() {
    let db = TestDb::default();
    let cache = IngredientCache::<accumulator::IngredientImpl<Log>>::new();

    let first = cache.get_or_create::<accumulator::JarImpl<Log>, 0>(db.zalsa());
    // Asked again, it is the cached index that is used, and it is the same ingredient.
    let again = cache.get_or_create::<accumulator::JarImpl<Log>, 0>(db.zalsa());
    assert!(std::ptr::eq(first.ingredient(), again.ingredient()));
}

#[test]
#[should_panic(expected = "is not of type")]
fn a_type_the_jar_does_not_have_there_is_a_panic() {
    let db = TestDb::default();
    // The ingredient at offset 0 of the query's jar is the query, not an accumulator.
    let cache = IngredientCache::<accumulator::IngredientImpl<Log>>::new();
    let _ = cache.get_or_create::<double, 0>(db.zalsa());
}

#[test]
#[should_panic(expected = "is not of type")]
fn a_wrong_type_is_a_panic_every_time_it_is_asked_not_only_the_first() {
    let db = TestDb::default();
    let cache = IngredientCache::<accumulator::IngredientImpl<Log>>::new();
    // Nothing was cached by the first, which panicked and was caught, so the second is looked at too.
    let first = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = cache.get_or_create::<double, 0>(db.zalsa());
    }));
    assert!(first.is_err());
    let _ = cache.get_or_create::<double, 0>(db.zalsa());
}

#[test]
fn it_still_works_for_a_query_that_is_run() {
    let db = TestDb::default();
    let cell = Cell::new(&db, 4);
    assert_eq!(*double(&db, cell), 8);
}
