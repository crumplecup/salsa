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
    // A key adopted in a session cannot be kept after it.
    let kept = salsa::with_session(&db as &dyn Database, |session| session.adopt(cell).unwrap()).unwrap();
    let _ = kept;
}
