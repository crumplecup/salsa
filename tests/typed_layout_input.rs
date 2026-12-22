use salsa::Setter;

#[salsa::input]
struct Input {
    x: u32,
}

#[salsa::interned(debug)]
struct Name<'db> {
    text: String,
}

#[salsa::db(jars(Input, Name<'static>))]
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

#[test]
fn interns_equal_values_to_one() {
    let db = Db::default();
    let a = Name::new(&db, "a".to_string());
    let b = Name::new(&db, "a".to_string());
    assert_eq!(a, b);
    assert_eq!(a.text(&db), "a");
}
