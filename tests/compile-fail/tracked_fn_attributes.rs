#![deny(deprecated, unused_must_use)]


trait Needs: salsa::Database + salsa::Has<Input> + salsa::Has<query> + salsa::Has<Input_method> + salsa::Has<Input_associated> {}

#[salsa::db(jars(Input, query, Input_method, Input_associated))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}
#[salsa::input]
struct Input {}

#[must_use = "use the query result"]
#[deprecated(note = "old query")]
#[salsa::tracked(returns(copy))]
fn query(_db: &impl Needs) -> u32 {
    1
}

#[salsa::tracked]
impl Input {
    #[salsa::tracked(returns(copy))]
    #[must_use = "use the method result"]
    #[deprecated(note = "old method")]
    fn method(self, _db: &impl Needs) -> u32 {
        2
    }

    #[salsa::tracked(returns(copy))]
    #[cfg_attr(
        all(),
        must_use = "use the associated function result",
        deprecated(note = "old associated function")
    )]
    fn associated(_db: &impl Needs) -> u32 {
        3
    }
}

fn main() {
    let db = TestDb::default();
    let input = Input::new(&db);
    query(&db);
    input.method(&db);
    Input::associated(&db);
}
