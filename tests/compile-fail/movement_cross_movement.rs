use salsa::Database;

#[salsa::input]
struct Cell {
    value: u32,
}

#[salsa::tracked(returns(copy))]
fn double(db: &dyn Database, cell: Cell) -> u32 {
    cell.value(db) * 2
}

fn main() {
    let a = salsa::DatabaseImpl::default();
    let b = salsa::DatabaseImpl::default();
    let cell = Cell::new(&a, 1);
    salsa::with_movement(&a as &dyn Database, |movement_a| {
        let cell = movement_a.adopt(cell).unwrap();
        // A key that one movement admitted is not accepted by the players of another.
        salsa::with_movement(&b as &dyn Database, |movement_b| {
            movement_b
                .player(&b as &dyn Database, |session| {
                    double::in_session(session, cell);
                })
                .unwrap();
        })
        .unwrap();
    })
    .unwrap();
}
