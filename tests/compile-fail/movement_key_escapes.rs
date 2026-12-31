trait Needs: salsa::Database + salsa::Has<Cell> {}

#[salsa::db(jars(Cell))]
#[derive(Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl TestDb {
    fn open() -> (Self, salsa::Outside<Self>) {
        let (storage, outside) = salsa::Storage::open();
        (Self { storage }, outside)
    }
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

#[salsa::input]
struct Cell {
    value: u32,
}

fn main() {
    let (db, mut outside) = TestDb::open();
    let cell = outside
        .session(&db, |session| {
            { let made = Cell::new_in(session, 1).key(); session.detach(made) }
        })
        .unwrap();
    // A key of a movement does not outlast it, so it cannot be used in a later movement.
    let kept = salsa::with_movement(&db, |movement| movement.attach::<Cell>(cell).unwrap()).unwrap();
    let _ = kept;
}
