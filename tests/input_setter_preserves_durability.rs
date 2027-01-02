use salsa::plumbing::ZalsaDatabase;
use salsa::{Durability, Setter};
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
    #[returns(copy)]
    required_field: bool,

    #[default]
    #[returns(copy)]
    optional_field: usize,
}

#[test]
fn execute() {
    let (mut db, mut outside) = TestDb::open();

    let input = outside
        .session(&db, |session| {
            let input = MyInput::builder(true)
                .required_field_durability(Durability::HIGH)
                .new_in(session);
            session.detach(input.key())
        })
        .unwrap();

    // Change the field value. It should preserve high durability.
    MyInput::set_required_field(&mut outside, input, &mut db)
        .unwrap()
        .to(false);

    let last_high_revision = db.zalsa().last_changed_revision(Durability::HIGH);

    // Changing the value again should **again** dump the high durability revision.
    MyInput::set_required_field(&mut outside, input, &mut db)
        .unwrap()
        .to(false);

    assert_ne!(
        db.zalsa().last_changed_revision(Durability::HIGH),
        last_high_revision
    );
}
