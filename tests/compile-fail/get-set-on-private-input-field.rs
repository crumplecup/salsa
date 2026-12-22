mod a {
    #[salsa::input]
    pub struct MyInput {
        field: u32,
    }
}

#[salsa::db(jars(a::MyInput))]
#[derive(Default)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

fn main() {
    let mut db = TestDb::default();
    let input = a::MyInput::new(&mut db, 22);

    input.field(&db);
    input.set_field(&mut db).to(23);
}
