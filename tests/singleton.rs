//! Basic Singleton struct test:
//!
//! Singleton structs are created only once. Subsequent `get`s and `new`s after creation return the same `Id`.

use expect_test::expect;
use test_log::test;

#[salsa::db(jars(MyInput))]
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

#[salsa::input(singleton, debug)]
struct MyInput {
    #[returns(copy)]
    field: u32,
    #[returns(copy)]
    id_field: u16,
}

#[test]
fn basic() {
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
            assert!(MyInput::get_in(session).is_none());
            let input1 = MyInput::new_in(session, 3, 4).unwrap();
            let input2 = MyInput::get_in(session).unwrap();
            assert_eq!(input1.id(), input2.id());
        })
        .unwrap();
    assert!(MyInput::try_get(&db).is_some());
}

#[test]
fn twice() {
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
            let input1 = MyInput::new_in(session, 3, 4).unwrap();
            let input2 = MyInput::get_in(session).unwrap();
            assert_eq!(input1.id(), input2.id());

            // A second one is refused, and the first is what is there.
            assert_eq!(
                MyInput::new_in(session, 3, 5).map(|_| ()),
                Err(salsa::SingletonMade)
            );
            assert_eq!(MyInput::get_in(session).unwrap().id(), input1.id());
        })
        .unwrap();
}

#[test]
fn debug() {
    let (db, mut outside) = TestDb::open();
    let input = outside
        .session(&db, |session| {
            let made = MyInput::new_in(session, 3, 4).unwrap().key();
            session.detach(made)
        })
        .unwrap();
    let actual = format!("{input:?}");
    let expected = expect!["Detached(Id(0))"];
    expected.assert_eq(&actual);
}
