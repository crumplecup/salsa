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

impl salsa::Database for TestDb {}

fn main() {
    let mut db = TestDb::default();
    let input = salsa::with_session(&db, |session| {
        let input = a::MyInput::new_in(session, 22);
        a::MyInput::field_in(input, session);
        session.detach(input.key()).to_db(&db)
    })
    .unwrap();

    a::MyInput::set_field(input, &mut db).to(23);
}
