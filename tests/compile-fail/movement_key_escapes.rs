trait Needs: salsa::Database + salsa::Has<Cell> {}

#[salsa::db(jars(Cell))]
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

fn main() {
    let db = TestDb::default();
    let cell = salsa::with_session(&db, |session| {
        session.detach(Cell::new_in(session, 1).key()).to_db(&db).unwrap()
    })
    .unwrap();
    // A key of a movement does not outlast it, so it cannot be used in a later movement.
    let kept = salsa::with_movement(&db, |movement| movement.adopt(cell).unwrap()).unwrap();
    let _ = kept;
}
