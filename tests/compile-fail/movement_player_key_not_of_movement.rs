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
    let db = salsa::DatabaseImpl::default();
    let cell = Cell::new(&db, 1);
    // A key admitted by a plain session is of that session, and a player of a movement does not take it.
    salsa::with_session(&db as &dyn Database, |session| {
        let key = session.adopt(cell).unwrap();
        salsa::with_movement(&db as &dyn Database, |movement| {
            movement
                .player(&db as &dyn Database, |player| {
                    double::in_session(player, key);
                })
                .unwrap();
        })
        .unwrap();
    })
    .unwrap();
}
