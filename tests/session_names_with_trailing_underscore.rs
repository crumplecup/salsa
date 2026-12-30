//! The names of the session forms are the user's names with `_in` after them, so a constructor or a field written with
//! a trailing underscore gives a name with two, which must not trip `non_snake_case` in a crate that denies it.
#![deny(non_snake_case)]
#![allow(dead_code)]

trait Needs:
    salsa::Database + salsa::Has<Input> + salsa::Has<Name<'static>> + salsa::Has<Node<'static>>
{
}

#[salsa::db(jars(Input, Name<'static>, Node<'static>))]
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
#[salsa::input(constructor = new_)]
struct Input {
    count: u32,
    size_: u32,
}

#[salsa::interned(constructor = new_)]
struct Name<'db> {
    text_: String,
}

#[salsa::tracked(constructor = new_)]
struct Node<'db> {
    #[tracked]
    weight_: u32,
    label_: u32,
}

#[test]
fn names_with_a_trailing_underscore_compile_under_deny() {
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
            let input = Input::new__in(session, 1, 2);
            assert_eq!(*Input::count_in(input, session), 1);
            assert_eq!(*Input::size__in(input, session), 2);
            let name = Name::new__in(session, "a".to_string());
            assert_eq!(Name::text__in(name, session), "a");
        })
        .unwrap();
}
