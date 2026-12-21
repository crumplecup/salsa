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
    salsa::with_session(&a as &dyn Database, |session_a| {
        let cell = session_a.adopt(cell).unwrap();
        // A key adopted by one session is not accepted by another.
        salsa::with_session(&b as &dyn Database, |session_b| {
            double::in_session(session_b, cell);
        });
    }).unwrap();
}
