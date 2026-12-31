trait Needs: salsa::Database + salsa::Has<Cell> + salsa::Has<Other> {}

#[salsa::db(jars(Cell, Other))]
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

#[salsa::input]
struct Other {
    value: u32,
}

fn main() {
    let (db, mut outside) = TestDb::open();
    let kept = outside.session(&db, |session| {
        { let made = Cell::new_in(session, 1).key(); session.detach(made) }
    })
    .unwrap();
    outside.session(&db, |session| {
        // A handle of one kind of struct is not found again as another.
        let _ = session.attach::<Other>(kept);
    })
    .unwrap();
}
