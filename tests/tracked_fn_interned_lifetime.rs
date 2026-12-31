trait Needs:
    salsa::Database + salsa::Identity<Is = TestDb> + salsa::Has<Interned<'static>> + salsa::Has<foo>
{
}

#[salsa::db(jars(Interned<'static>, foo))]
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

impl Needs for TestDb {}

#[salsa::interned]
struct Interned<'db> {
    #[returns(copy)]
    field: i32,
}

#[salsa::tracked(returns(copy))]
fn foo(
    _db: &impl Needs,
    _: salsa::Detached<Interned<'static>, TestDb>,
    _: salsa::Detached<Interned<'static>, TestDb>,
) -> Result<(), salsa::Stopped> {
    Ok(())
}

#[test]
fn the_test() {
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
            let made = Interned::new_in(session, 123).key();
            let i = session.detach(made);
            foo::in_session(session, i, i).unwrap();
        })
        .unwrap();
}
