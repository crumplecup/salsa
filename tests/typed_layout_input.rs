use salsa::Setter;

#[salsa::input]
struct Input {
    x: u32,
}

#[salsa::db(jars(Input))]
#[derive(Default, Clone)]
struct Db {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for Db {}

#[test]
fn reads_what_was_set() {
    let mut db = Db::default();
    let input = Input::new(&db, 1);
    assert_eq!(*input.x(&db), 1);
    input.set_x(&mut db).to(2);
    assert_eq!(*input.x(&db), 2);
}
