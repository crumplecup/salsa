//! Basic Singleton struct test:
//!
//! Singleton structs are created only once. Subsequent `get`s and `new`s after creation return the same `Id`.

use expect_test::expect;
use salsa::Database as _;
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
            let input1 = MyInput::new_in(session, 3, 4);
            let input2 = MyInput::get_in(session).unwrap();
            assert_eq!(input1.id(), input2.id());
        })
        .unwrap();
    assert!(MyInput::try_get(&db).is_some());
}

#[test]
#[should_panic]
fn twice() {
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
            let input1 = MyInput::new_in(session, 3, 4);
            let input2 = MyInput::get_in(session).unwrap();
            assert_eq!(input1.id(), input2.id());

            // should panic here
            _ = MyInput::new_in(session, 3, 5);
        })
        .unwrap();
}

#[test]
fn debug() {
    let (db, mut outside) = TestDb::open();
    db.attach(|db| {
        let input = outside
            .session(db, |session| {
                let made = MyInput::new_in(session, 3, 4).key();
                session.detach(made)
            })
            .unwrap();
        let actual = format!("{input:?}");
        let expected = expect!["Detached(Id(0))"];
        expected.assert_eq(&actual);
    });
}
