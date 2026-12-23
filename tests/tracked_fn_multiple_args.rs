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
fn tracked_fn<'db>(
    db: &'db impl Needs,
    input: MyInput,
    interned: salsa::Detached<MyInterned<'static>, TestDb>,
) -> u32 {
    let interned = interned.to_db(db);

    input.field(db) + interned.field(db)
}

#[test]
fn execute() {
    let db = TestDb::default();
    let input = MyInput::new(&db, 22);
    let interned = MyInterned::new(&db, 33);
    assert_eq!(
        tracked_fn(
            &db,
            input,
            salsa::with_session(&db, |session| session
                .detach(session.adopt(interned).unwrap()))
            .unwrap()
        ),
        55
    );
}
