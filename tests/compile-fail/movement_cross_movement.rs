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
    salsa::with_movement(&a, |movement_a| {
        let cell = movement_a.adopt(cell).unwrap();
        // A key that one movement admitted is not accepted by the players of another.
        salsa::with_movement(&b, |movement_b| {
            movement_b
                .player(&b, |session| {
                    double::in_session(session, cell);
                })
                .unwrap();
        })
        .unwrap();
    })
    .unwrap();
}
