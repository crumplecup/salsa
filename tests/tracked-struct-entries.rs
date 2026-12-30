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
    #[derive(Default, Clone)]
    struct TestDb {
        storage: salsa::Storage<Self>,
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
        query: &salsa::Query<'db, 'b, impl Needs>,
        input: salsa::Branded<'db, 'b, Input>,
    ) -> Result<Option<salsa::Detached<Entity<'static>, TestDb>>, salsa::Stopped> {
        Ok(Input::enabled_in(query.slotted(input), query)
            .then(|| query.detach(Entity::new_in(query, 22).slotted().key())))
    }

    #[test]
    fn deleted_tracked_structs_are_not_enumerated() {
        let mut db = TestDb::default();
        let input = salsa::with_session(&db, |session| {
            session
                .detach(Input::new_in(session, true).key())
                .to_db(&db)
        })
        .unwrap();
        let maybe_entity_of = |db: &TestDb| {
            salsa::with_session(db, |session| {
                maybe_entity::in_session(session, session.adopt(input).unwrap()).unwrap()
            })
            .unwrap()
        };
        assert!(maybe_entity_of(&db).is_some());

        Input::set_enabled(input, &mut db).to(false);
        assert!(maybe_entity_of(&db).is_none());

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
    #[derive(Default, Clone)]
    struct TestDb {
        storage: salsa::Storage<Self>,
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
        query: &salsa::Query<'db, 'b, impl Needs>,
        input: salsa::Branded<'db, 'b, Input>,
    ) -> Result<salsa::Detached<Entity<'static>, TestDb>, salsa::Stopped> {
        let value = Input::value_in(query.slotted(input), query);
        Ok(query.detach(Entity::new_in(query, value).slotted().key()))
    }

    #[test]
    fn stale_tracked_structs_remain_enumerated() {
        let mut db = TestDb::default();
        let input = salsa::with_session(&db, |session| {
            session.detach(Input::new_in(session, 1).key()).to_db(&db)
        })
        .unwrap();
        let made = |db: &TestDb| {
            salsa::with_session(db, |session| {
                let entity =
                    make_entity::in_session(session, session.adopt(input).unwrap()).unwrap();
                let entity = session.slotted(session.attach::<Entity<'static>>(entity).unwrap());
                Entity::value_in(entity, session)
            })
            .unwrap()
        };
        assert_eq!(made(&db), 1);

        Input::set_value(input, &mut db).to(2);

        assert_eq!(
            salsa::plumbing::tracked_struct::IngredientImpl::entries(Entity::ingredient_bound(
                salsa::plumbing::ZalsaDatabase::zalsa(&db)
            ))
            .count(),
            1
        );
        assert_eq!(made(&db), 2);
    }
}
