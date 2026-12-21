use salsa::Database;

#[salsa::input]
struct Cell {
    value: u32,
}

#[salsa::input]
struct Other {
    value: u32,
}

fn main() {
    let db = salsa::DatabaseImpl::default();
    let cell = Cell::new(&db, 1);
    let kept = salsa::with_session(&db as &dyn Database, |session| {
        session.detach(session.adopt(cell).unwrap())
    })
    .unwrap();
    salsa::with_session(&db as &dyn Database, |session| {
        // A handle of one kind of struct is not found again as another.
        let _ = session.attach::<Other>(kept);
    })
    .unwrap();
}
