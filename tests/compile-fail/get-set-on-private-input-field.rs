use salsa::Setter;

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

impl TestDb {
    fn open() -> (Self, salsa::Outside<Self>) {
        let (storage, outside) = salsa::Storage::open();
        (Self { storage }, outside)
    }
}

impl salsa::Database for TestDb {}

fn main() {
    let (mut db, mut outside) = TestDb::open();
    let input = outside.session(&db, |session| {
        let input = a::MyInput::new_in(session, 22);
        a::MyInput::field_in(input, session);
        session.detach(input.key()).to_db(&db)
    })
    .unwrap();

    a::MyInput::set_field(input, &mut db).to(23);
}
