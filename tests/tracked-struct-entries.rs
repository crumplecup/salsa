use salsa::Setter;

mod deleted {
    use super::*;

    trait Needs:
        salsa::Database + salsa::Has<Input> + salsa::Has<Entity<'static>> + salsa::Has<maybe_entity>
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
    fn maybe_entity(db: &impl Needs, input: Input) -> Option<salsa::Detached<Entity<'static>, _>> {
        salsa::with_query(db, |query| {
            { input.enabled(db).then(|| Entity::new(db, 22)) }
                .map(|made| query.detach(query.adopt(made).unwrap()))
        })
        .unwrap()
    }

    #[test]
    fn deleted_tracked_structs_are_not_enumerated() {
        let mut db = TestDb::default();
        let input = Input::new(&db, true);
        assert!(maybe_entity(&db, input).is_some());

        input.set_enabled(&mut db).to(false);
        assert!(maybe_entity(&db, input).is_none());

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
        salsa::Database + salsa::Has<Input> + salsa::Has<Entity<'static>> + salsa::Has<make_entity>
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
    fn make_entity(db: &impl Needs, input: Input) -> salsa::Detached<Entity<'static>, _> {
        salsa::with_query(db, |query| {
            query.detach(query.adopt({ Entity::new(db, input.value(db)) }).unwrap())
        })
        .unwrap()
    }

    #[test]
    fn stale_tracked_structs_remain_enumerated() {
        let mut db = TestDb::default();
        let input = Input::new(&db, 1);
        assert_eq!(make_entity(&db, input).to_db(&db).value(&db), 1);

        input.set_value(&mut db).to(2);

        assert_eq!(
            salsa::plumbing::tracked_struct::IngredientImpl::entries(Entity::ingredient_bound(
                salsa::plumbing::ZalsaDatabase::zalsa(&db)
            ))
            .count(),
            1
        );
        assert_eq!(make_entity(&db, input).to_db(&db).value(&db), 2);
    }
}
