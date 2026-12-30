//! Tests that fields attributed with `#[default]` are initialized with `Default::default()`.

use salsa::Durability;
use test_log::test;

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

#[salsa::input]
struct MyInput {
    #[returns(copy)]
    required: bool,
    #[default]
    #[returns(copy)]
    optional: usize,
}

#[test]
fn new_constructor() {
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
            let input = MyInput::new_in(session, true);
            assert!(MyInput::required_in(input, session));
            assert_eq!(MyInput::optional_in(input, session), 0);
        })
        .unwrap();
}

#[test]
fn builder_specify_optional() {
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
            let input = MyInput::builder(true).optional(20).new_in(session);
            assert!(MyInput::required_in(input, session));
            assert_eq!(MyInput::optional_in(input, session), 20);
        })
        .unwrap();
}

#[test]
fn builder_default_optional_value() {
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
            let input = MyInput::builder(true)
                .required_durability(Durability::HIGH)
                .new_in(session);
            assert!(MyInput::required_in(input, session));
            assert_eq!(MyInput::optional_in(input, session), 0);
        })
        .unwrap();
}
