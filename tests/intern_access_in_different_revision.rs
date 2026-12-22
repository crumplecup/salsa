
use salsa::{Durability, Setter};

trait Needs: salsa::Database + salsa::Has<Interned> + salsa::Has<Input> {}

#[salsa::db(jars(Interned, Input))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

#[salsa::interned(unsafe(no_lifetime), revisions = usize::MAX)]
struct Interned {
    #[returns(copy)]
    field: u32,
}

#[salsa::input]
struct Input {
    #[returns(copy)]
    field: i32,
}

#[test]
fn the_test() {
    let mut db = TestDb::default();
    let input = Input::builder(-123456)
        .field_durability(Durability::HIGH)
        .new(&db);
    // Create an intern in an early revision.
    let interned = Interned::new(&db, 0xDEADBEEF);
    // Trigger a new revision.
    input
        .set_field(&mut db)
        .with_durability(Durability::HIGH)
        .to(123456);
    // Read the interned value
    let _ = interned.field(&db);
}
