use salsa::prelude::*;

trait Needs: salsa::Database + salsa::Has<MyInput> + salsa::Has<MyTracked<'static>> + salsa::Has<tracked_fn> {}

#[salsa::db(jars(MyInput, MyTracked<'static>, tracked_fn))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

#[salsa::input]
struct MyInput {
    field: u32,
}

#[salsa::tracked]
struct MyTracked<'db> {
    field: u32,
}

#[salsa::tracked]
fn tracked_fn(db: &impl Needs, input: MyInput) -> salsa::Detached<MyTracked<'static>, _> {
    salsa::with_query(db, |query| {
        query.detach(query.adopt(MyTracked::new(db, input.field(db) / 2)).unwrap())
    })
    .unwrap()
}

fn main() {
    let mut db = TestDb::default();
    let input = MyInput::new(&db, 22);
    let tracked = tracked_fn(&db, input).to_db(&db);
    input.set_field(&mut db).to(24);
    tracked.field(&db); // tracked comes from prior revision
}
