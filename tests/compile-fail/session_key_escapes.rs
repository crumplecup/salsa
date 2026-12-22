trait Needs: salsa::Database + salsa::Has<Cell> + salsa::Has<double> {}

#[salsa::db(jars(Cell, double))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

#[salsa::input]
struct Cell {
    value: u32,
}

#[salsa::tracked(returns(copy))]
fn double(db: &impl Needs, cell: Cell) -> u32 {
    cell.value(db) * 2
}

fn main() {
    let db = TestDb::default();
    let cell = Cell::new(&db, 1);
    // A key adopted in a session cannot be kept after it.
    let kept = salsa::with_session(&db, |session| session.adopt(cell).unwrap()).unwrap();
    let _ = kept;
}
