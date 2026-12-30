//! Tests that code using the builder's durability methods compiles.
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
    required_field: bool,
    #[default]
    #[returns(copy)]
    optional_field: usize,
}

#[test]
fn required_field_durability() {
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
            let input = MyInput::builder(true)
                .required_field_durability(Durability::HIGH)
                .new_in(session);
            assert!(MyInput::required_field_in(input, session));
            assert_eq!(MyInput::optional_field_in(input, session), 0);
        })
        .unwrap();
}

#[test]
fn optional_field_durability() {
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
            let input = MyInput::builder(true)
                .optional_field(20)
                .optional_field_durability(Durability::HIGH)
                .new_in(session);
            assert!(MyInput::required_field_in(input, session));
            assert_eq!(MyInput::optional_field_in(input, session), 20);
        })
        .unwrap();
}
