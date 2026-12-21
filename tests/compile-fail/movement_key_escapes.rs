use salsa::Database;

#[salsa::input]
struct Cell {
    value: u32,
}

fn main() {
    let db = salsa::DatabaseImpl::default();
    let cell = Cell::new(&db, 1);
    // A key of a movement does not outlast it, so it cannot be used in a later movement.
    let kept = salsa::with_movement(&db as &dyn Database, |movement| movement.adopt(cell).unwrap()).unwrap();
    let _ = kept;
}
