trait Needs: salsa::Database + salsa::Has<MyInput> {}

#[salsa::db(jars(MyInput))]
#[derive(Default, Clone)]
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
pub struct MyInput {
    field: u32,
}

fn main() {
    let (mut db, mut outside) = TestDb::open();
    let input = outside.session(&db, |session| {
        let input = MyInput::new_in(session, 22);
        MyInput::field_in(input, session);
        session.detach(input.key()).to_db(&db)
    })
    .unwrap();
    MyInput::set_field(input, 22);
}
