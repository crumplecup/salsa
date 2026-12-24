trait Needs: salsa::Database + salsa::Has<Cell> + salsa::Has<Other> {}

#[salsa::db(jars(Cell, Other))]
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

#[salsa::input]
struct Other {
    value: u32,
}

fn main() {
    let db = TestDb::default();
    let kept = salsa::with_session(&db, |session| {
        session.detach(Cell::new_in(session, 1).key())
    })
    .unwrap();
    salsa::with_session(&db, |session| {
        // A handle of one kind of struct is not found again as another.
        let _ = session.attach::<Other>(kept);
    })
    .unwrap();
}
