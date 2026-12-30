//! Test that a `tracked` fn on multiple salsa struct args
//! compiles and executes successfully.

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<MyInput>
    + salsa::Has<MyInterned<'static>>
    + salsa::Has<tracked_fn>
{
}

#[salsa::db(jars(MyInput, MyInterned<'static>, tracked_fn))]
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

impl Needs for TestDb {}
#[salsa::input]
struct MyInput {
    #[returns(copy)]
    field: u32,
}

#[salsa::interned]
struct MyInterned<'db> {
    #[returns(copy)]
    field: u32,
}

#[salsa::tracked(returns(copy))]
fn tracked_fn<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
    interned: salsa::Branded<'db, 'b, MyInterned<'db>>,
) -> Result<u32, salsa::Stopped> {
    Ok(MyInput::field_in(query.slotted(input), query)
        + MyInterned::field_in(query.slotted(interned), query))
}

#[test]
fn execute() {
    let (db, mut outside) = TestDb::open();
    let total = outside
        .session(&db, |session| {
            let input = MyInput::new_in(session, 22);
            let interned = MyInterned::new_in(session, 33);
            tracked_fn::in_session(session, input.key(), interned.key()).unwrap()
        })
        .unwrap();
    assert_eq!(total, 55);
}
