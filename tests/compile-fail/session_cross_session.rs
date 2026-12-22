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
    let a = TestDb::default();
    let b = TestDb::default();
    let cell = Cell::new(&a, 1);
    salsa::with_session(&a, |session_a| {
        let cell = session_a.adopt(cell).unwrap();
        // A key adopted by one session is not accepted by another.
        salsa::with_session(&b, |session_b| {
            double::in_session(session_b, cell);
        });
    }).unwrap();
}
