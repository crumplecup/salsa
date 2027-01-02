#[test]
fn reclaimed_interned_handle_is_rejected() {
    use salsa::Setter;

    // The same shard must be revisited for its old entries to be reclaimed.
    #[derive(Clone, Debug, PartialEq, Eq)]
    struct SameShard(u32);
    impl std::hash::Hash for SameShard {
        fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
            state.write_u8(0);
        }
    }

    #[salsa::input]
    struct Input {
        #[returns(copy)]
        value: u32,
    }

    #[salsa::interned(revisions = 1)]
    struct Value<'db> {
        value: SameShard,
    }

    trait Needs:
        salsa::Database
        + salsa::Identity<Is = GcDb>
        + salsa::Has<Input>
        + salsa::Has<Value<'static>>
        + salsa::Has<intern_value>
    {
    }

    #[salsa::tracked(returns(copy))]
    fn intern_value<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
        input: salsa::Branded<'db, 'b, Input>,
    ) -> Result<salsa::Detached<Value<'static>, GcDb>, salsa::Stopped> {
        let value = Input::value_in(query.slotted(input), query);
        Ok({
            let made = Value::new_in(query, SameShard(value)).key();
            query.detach(made)
        })
    }

    #[salsa::db(jars(Input, Value<'static>, intern_value))]
    #[derive(Clone)]
    struct GcDb {
        storage: salsa::Storage<Self>,
    }

    impl GcDb {
        fn open() -> (Self, salsa::Outside<Self>) {
            let (storage, outside) = salsa::Storage::open();
            (Self { storage }, outside)
        }
    }
    impl salsa::Database for GcDb {}
    impl Needs for GcDb {}

    let (mut db, mut outside) = GcDb::open();
    let input = outside
        .session(&db, |session| {
            let made = Input::new_in(session, 0).key();
            session.detach(made)
        })
        .unwrap();
    let first = outside
        .session(&db, |session| {
            intern_value::in_session(session, session.attach(input).unwrap()).unwrap()
        })
        .unwrap();
    let mut reused = false;
    for value in 1..10 {
        Input::set_value(&mut outside, input, &mut db)
            .unwrap()
            .to(value);
        outside
            .session(&db, |session| {
                let current =
                    intern_value::in_session(session, session.attach(input).unwrap()).unwrap();
                reused |= first.id().index() == current.id().index();
                let slot = session.slotted(session.attach(current).unwrap());
                assert_eq!(Value::value_in(slot, session).0, value);
            })
            .unwrap();
    }
    assert!(reused, "the first slot was reused");
    outside
        .session(&db, |session| {
            assert!(
                session.attach::<Value<'_>>(first).is_err(),
                "the old generation was reclaimed"
            );
        })
        .unwrap();
}
