
trait Needs: salsa::Database + salsa::Has<MyInput> {}

#[salsa::db(jars(MyInput))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}
#[salsa::input]
pub struct MyInput {
    field: u32,
}

fn main() {
    let mut db = TestDb::default();
    let input = MyInput::new(&mut db, 22);
    input.field(&db);
    input.set_field(22);
}
