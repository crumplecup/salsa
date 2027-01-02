use salsa::Setter;

mod deleted {
    use super::*;

    trait Needs:
        salsa::Database
        + salsa::Identity<Is = TestDb>
        + salsa::Has<Input>
        + salsa::Has<Entity<'static>>
        + salsa::Has<maybe_entity>
    {
    }

    #[salsa::db(jars(Input, Entity<'static>, maybe_entity))]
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
    struct Input {
        #[returns(copy)]
        enabled: bool,
    }

    #[salsa::tracked]
    struct Entity<'db> {
        #[returns(copy)]
        value: u32,
    }

    #[salsa::tracked(returns(copy))]
    fn maybe_entity<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
        input: salsa::Branded<'db, 'b, Input>,
    ) -> Result<Option<salsa::Detached<Entity<'static>, TestDb>>, salsa::Stopped> {
        Ok(Input::enabled_in(query.slotted(input), query).then(|| {
            let made = Entity::new_in(query, 22).slotted().key();
            query.detach(made)
        }))
    }

    #[test]
    fn deleted_tracked_structs_are_not_enumerated() {
        let (mut db, mut outside) = TestDb::open();
        let input = outside
            .session(&db, |session| {
                let made = Input::new_in(session, true).key();
                session.detach(made)
            })
            .unwrap();
        let maybe_entity_of = |outside: &mut salsa::Outside<TestDb>, db: &TestDb| {
            outside
                .session(db, |session| {
                    maybe_entity::in_session(session, session.attach(input).unwrap()).unwrap()
                })
                .unwrap()
        };
        assert!(maybe_entity_of(&mut outside, &db).is_some());

        Input::set_enabled(&mut outside, input, &mut db)
            .unwrap()
            .to(false);
        assert!(maybe_entity_of(&mut outside, &db).is_none());

        assert_eq!(
            salsa::plumbing::tracked_struct::IngredientImpl::entries(Entity::ingredient_bound(
                salsa::plumbing::ZalsaDatabase::zalsa(&db)
            ))
            .count(),
            0
        );
    }
}

mod stale {
    use super::*;

    trait Needs:
        salsa::Database
        + salsa::Identity<Is = TestDb>
        + salsa::Has<Input>
        + salsa::Has<Entity<'static>>
        + salsa::Has<make_entity>
    {
    }

    #[salsa::db(jars(Input, Entity<'static>, make_entity))]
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
    struct Input {
        #[returns(copy)]
        value: u32,
    }

    #[salsa::tracked]
    struct Entity<'db> {
        #[returns(copy)]
        value: u32,
    }

    #[salsa::tracked(returns(copy))]
    fn make_entity<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
        input: salsa::Branded<'db, 'b, Input>,
    ) -> Result<salsa::Detached<Entity<'static>, TestDb>, salsa::Stopped> {
        let value = Input::value_in(query.slotted(input), query);
        Ok({
            let made = Entity::new_in(query, value).slotted().key();
            query.detach(made)
        })
    }

    #[test]
    fn stale_tracked_structs_remain_enumerated() {
        let (mut db, mut outside) = TestDb::open();
        let input = outside
            .session(&db, |session| {
                let made = Input::new_in(session, 1).key();
                session.detach(made)
            })
            .unwrap();
        let made = |outside: &mut salsa::Outside<TestDb>, db: &TestDb| {
            outside
                .session(db, |session| {
                    let entity =
                        make_entity::in_session(session, session.attach(input).unwrap()).unwrap();
                    let entity =
                        session.slotted(session.attach::<Entity<'static>>(entity).unwrap());
                    Entity::value_in(entity, session)
                })
                .unwrap()
        };
        assert_eq!(made(&mut outside, &db), 1);

        Input::set_value(&mut outside, input, &mut db)
            .unwrap()
            .to(2);

        assert_eq!(
            salsa::plumbing::tracked_struct::IngredientImpl::entries(Entity::ingredient_bound(
                salsa::plumbing::ZalsaDatabase::zalsa(&db)
            ))
            .count(),
            1
        );
        assert_eq!(made(&mut outside, &db), 2);
    }
}
