#![cfg(all(
    feature = "persistence",
    feature = "inventory",
    feature = "accumulator"
))]

//! A restored database can verify memos and collect accumulated values through tracked functions
//! that nothing has called since the restore: each takes its database view from the storage's
//! registered views when it is first reached, without the host initializing view casters.

use salsa::{Accumulator, Database, Setter};

trait Needs: salsa::Database + salsa::Has<Cell> + salsa::Has<Sheet> + salsa::Has<Diagnostic> + salsa::Has<check> + salsa::Has<root> {}

#[salsa::db(jars(Cell, Sheet, Diagnostic, check, root))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

#[salsa::input(persist)]
struct Cell {
    #[returns(copy)]
    value: usize,
}

#[salsa::input(persist, singleton)]
struct Sheet {
    #[returns(ref)]
    cells: Vec<Cell>,
}

#[salsa::accumulator(persist)]
#[derive(Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Diagnostic(usize);

thread_local! {
    /// Checks run by this test's thread: tests run in parallel, and each database runs its
    /// queries on the thread that asks.
    static CHECKED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn checked() -> usize {
    CHECKED.get()
}

#[salsa::tracked(returns(copy), persist)]
fn check(db: &impl Needs, cell: Cell) -> usize {
    CHECKED.set(CHECKED.get() + 1);
    let value = cell.value(db);
    if value.is_multiple_of(2) {
        Diagnostic(value).accumulate(db);
    }
    value
}

#[salsa::tracked(returns(copy), persist)]
fn root(db: &impl Needs) -> usize {
    Sheet::get(db)
        .cells(db)
        .iter()
        .map(|&cell| check(db, cell))
        .sum()
}

fn saved() -> Vec<u8> {
    let mut db = TestDb::default();
    let cells = (0..5).map(|value| Cell::new(&db, value)).collect();
    Sheet::new(&db, cells);
    root(&db);
    let db: &mut impl Needs = &mut db;
    db.verify_persisted_memos();
    rmp_serde::to_vec(&db.as_serialize()).unwrap()
}

/// Restores without calling `init_view_casters`.
fn restored(saved: &[u8]) -> salsa::TestDb {
    let mut db = TestDb::default();
    <dyn Database>::try_deserialize(&mut db, &mut rmp_serde::Deserializer::new(saved)).unwrap();
    db
}

#[test]
fn accumulated_values_are_collected_through_functions_not_called_since_restore() {
    let db = restored(&saved());
    let before = checked();
    let diagnostics = root::accumulated::<Diagnostic>(&db);
    assert_eq!(
        diagnostics,
        [&Diagnostic(0), &Diagnostic(2), &Diagnostic(4)],
        "every contribution is collected"
    );
    assert_eq!(checked(), before, "no check ran again");
}

#[test]
fn restored_memos_are_verified_through_functions_not_called_since_restore() {
    let mut db = restored(&saved());
    let cell = Sheet::get(&db).cells(&db)[1];
    cell.set_value(&mut db).to(11);
    let before = checked();
    assert_eq!(root(&db), 20, "the edit reached the restored root");
    assert_eq!(checked(), before + 1, "only the edited check ran again");
}
