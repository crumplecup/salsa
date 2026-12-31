#![deny(deprecated, unused_must_use)]


trait Needs: salsa::Database + salsa::Has<Input> + salsa::Has<query> + salsa::Has<Input_method> {}

#[salsa::db(jars(Input, query, Input_method))]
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
#[salsa::input]
struct Input {}

#[must_use = "use the query result"]
#[deprecated(note = "old query")]
#[salsa::tracked(returns(copy))]
fn query<'db, 'b>(_query: &mut salsa::Query<'db, 'b, '_, impl Needs>) -> Result<u32, salsa::Stopped> {
    Ok(1)
}

#[salsa::tracked]
impl Input {
    #[salsa::tracked(returns(copy))]
    #[must_use = "use the method result"]
    #[deprecated(note = "old method")]
    fn method<'db, 'b>(_query: &mut salsa::Query<'db, 'b, '_, impl Needs>) -> Result<u32, salsa::Stopped> {
        Ok(2)
    }
}

fn main() {
    let (db, mut outside) = TestDb::open();
    outside.session(&db, |session| {
        query::in_session(session);
        Input_method::in_session(session);
    })
    .unwrap();
}
