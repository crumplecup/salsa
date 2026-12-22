
trait Needs: salsa::Database + salsa::Has<MyTracked<'static>> + salsa::Has<my_fn> {}

#[salsa::db(jars(MyTracked<'static>, my_fn))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}
#[salsa::tracked]
pub struct MyTracked<'db> {
    field: u32,
}

#[salsa::tracked]
fn my_fn(db: &impl Needs) {
    let x = MyTracked::new(db, 22);
    x.field(22);
}

fn main() {
    let mut db = TestDb::default();
    my_fn(&db);
}
