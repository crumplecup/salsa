use std::hash::Hash;

#[test]
fn hello() {
    use salsa::{Database, Setter};

    #[salsa::input]
    struct Bool {
        #[returns(copy)]
        value: bool,
    }

    #[salsa::tracked]
    struct True<'db> {}

    #[salsa::tracked]
    struct False<'db> {}

    trait Needs:
        salsa::Database
        + salsa::Has<Bool>
        + salsa::Has<True<'static>>
        + salsa::Has<False<'static>>
        + salsa::Has<hello>
    {
    }

    #[salsa::tracked(returns(copy))]
    fn hello(db: &impl Needs, bool: Bool) {
        if bool.value(db) {
            True::new(db);
        } else {
            False::new(db);
        }
    }

    #[salsa::db(jars(Bool, True<'static>, False<'static>, hello))]
    #[derive(Default, Clone)]
    struct TestDb {
        storage: salsa::Storage<Self>,
    }

    impl Database for TestDb {}

    impl Needs for TestDb {}

    let mut db = TestDb::default();
    let input = Bool::new(&db, false);
    hello(&db, input);
    input.set_value(&mut db).to(true);
    hello(&db, input);
}
