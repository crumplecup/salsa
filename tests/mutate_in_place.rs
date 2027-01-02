//! Test that a setting a field on a `#[salsa::input]`
//! overwrites and returns the old value.

use salsa::Setter;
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

#[salsa::input]
struct MyInput {
    field: String,
}

#[test]
fn execute() {
    let (mut db, mut outside) = TestDb::open();

    let input = outside
        .session(&db, |session| {
            let made = MyInput::new_in(session, "Hello".to_string()).key();
            session.detach(made)
        })
        .unwrap();

    // Overwrite field with an empty String
    // and store the old value in my_string
    let mut my_string = MyInput::set_field(&mut outside, input, &mut db)
        .unwrap()
        .to(String::new())
        .into_previous();
    my_string.push_str(" World!");

    // Set the field back to out initial String,
    // expecting to get the empty one back
    assert_eq!(
        MyInput::set_field(&mut outside, input, &mut db)
            .unwrap()
            .to(my_string)
            .into_previous(),
        ""
    );

    // Check if the stored String is the one we expected
    outside
        .session(&db, |session| {
            let slot = session.attach_slot(input).unwrap();
            assert_eq!(MyInput::field_in(slot, session), "Hello World!");
        })
        .unwrap();
}
