trait Needs: salsa::Database + salsa::Has<MyInput> {}

#[salsa::db(jars(MyInput))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}
#[salsa::input]
pub struct MyInput {
    field: u32,
}

fn main() {
    let mut db = TestDb::default();
    let input = salsa::with_session(&db, |session| {
        let input = MyInput::new_in(session, 22);
        MyInput::field_in(input, session);
        session.detach(input.key()).to_db(&db)
    })
    .unwrap();
    MyInput::set_field(input, 22);
}
