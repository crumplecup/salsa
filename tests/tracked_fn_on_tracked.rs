//! Test that a `tracked` fn on a `salsa::input`
//! compiles and executes successfully.

trait Needs:
    salsa::Database + salsa::Has<MyInput> + salsa::Has<MyTracked<'static>> + salsa::Has<tracked_fn>
{
}

#[salsa::db(jars(MyInput, MyTracked<'static>, tracked_fn))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}
#[salsa::input]
struct MyInput {
    #[returns(copy)]
    field: u32,
}

#[salsa::tracked]
struct MyTracked<'db> {
    #[returns(copy)]
    field: u32,
}

#[salsa::tracked(returns(copy))]
fn tracked_fn(db: &impl Needs, input: MyInput) -> salsa::Detached<MyTracked<'static>, _> {
    salsa::with_query(db, |query| {
        query.detach(
            query
                .adopt({ MyTracked::new(db, input.field(db) * 2) })
                .unwrap(),
        )
    })
    .unwrap()
}

#[test]
fn execute() {
    let db = TestDb::default();
    let input = MyInput::new(&db, 22);
    assert_eq!(tracked_fn(&db, input).to_db(&db).field(&db), 44);
}
