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
    fn hello<'db, 'b>(
        query: &salsa::Query<'db, 'b, impl Needs>,
        bool: salsa::Branded<'db, 'b, Bool>,
    ) -> Result<(), salsa::Stopped> {
        if Bool::value_in(query.slotted(bool), query) {
            True::new_in(query);
        } else {
            False::new_in(query);
        };
        Ok(())
    }

    #[salsa::db(jars(Bool, True<'static>, False<'static>, hello))]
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

    impl Database for TestDb {}

    impl Needs for TestDb {}

    let (mut db, mut outside) = TestDb::open();
    let input = outside
        .session(&db, |session| {
            session.detach(Bool::new_in(session, false).key())
        })
        .unwrap()
        .to_db(&db);
    let run = |outside: &mut salsa::Outside<TestDb>, db: &TestDb| {
        outside
            .session(db, |session| {
                hello::in_session(session, session.adopt(input).unwrap()).unwrap()
            })
            .unwrap()
    };
    run(&mut outside, &db);
    Bool::set_value(input, &mut db).to(true);
    run(&mut outside, &db);
}
