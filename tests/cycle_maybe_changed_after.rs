//! Tests for incremental validation for queries involved in a cycle.
mod common;

use salsa::{Database, Durability, Setter};

trait Needs:
    salsa::Database
    + salsa::Has<Input>
    + salsa::Has<Output<'static>>
    + salsa::Has<query_c>
    + salsa::Has<query_d>
{
}

#[salsa::input(debug)]
struct Input {
    #[returns(copy)]
    value: u32,
    #[returns(copy)]
    max: u32,
}

#[salsa::interned(debug)]
struct Output<'db> {
    #[returns(copy)]
    value: u32,
}

#[salsa::tracked(returns(copy), cycle_initial=query_a_initial)]
fn query_c<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<u32, salsa::Stopped> {
    Ok(*query_d::in_query(query, input)?)
}

#[salsa::tracked(returns(copy))]
fn query_d<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<u32, salsa::Stopped> {
    let value = *query_c::in_query(query, input)?;
    let slot = query.slotted(input);
    Ok(if value < Input::max_in(slot, query) * 2 {
        // Only the first iteration depends on value but the entire
        // cycle must re-run if input changes.
        let result = value + Input::value_in(slot, query);
        Output::new_in(query, result);
        result
    } else {
        value
    })
}

fn query_a_initial(
    _query: &mut salsa::Query<'_, '_, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    _id: salsa::Id,
    _last_provisional_value: Option<salsa::Provisional<'_, u32>>,
    _input: Input,
) -> u32 {
    0
}

/// Only the first iteration depends on `input.value`. It's important that the entire query
/// reruns if `input.value` changes. That's why salsa has to carry-over the inputs and outputs
/// from the previous iteration.
#[test_log::test]
fn first_iteration_input_only() {
    trait LocalNeeds: Needs + salsa::Has<query_a> + salsa::Has<query_b> {}

    common::event_logger_database!(
        jars(Input, Output<'static>, query_c, query_d, query_a, query_b)
    );
    impl Needs for EventLoggerDatabase {}
    impl LocalNeeds for EventLoggerDatabase {}

    #[salsa::tracked(returns(copy), cycle_initial=query_a_initial)]
    fn query_a<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl LocalNeeds, salsa::Anyone, salsa::Owns>,
        input: salsa::Branded<'db, 'b, Input>,
    ) -> Result<u32, salsa::Stopped> {
        Ok(*query_b::in_query(query, input)?)
    }

    #[salsa::tracked(returns(copy))]
    fn query_b<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl LocalNeeds>,
        input: salsa::Branded<'db, 'b, Input>,
    ) -> Result<u32, salsa::Stopped> {
        let value = *query_a::in_query(query, input)?;
        let slot = query.slotted(input);

        Ok(if value < Input::max_in(slot, query) {
            // Only the first iteration depends on value but the entire
            // cycle must re-run if input changes.
            value + Input::value_in(slot, query)
        } else {
            value
        })
    }

    let (mut db, mut outside) = EventLoggerDatabase::open();

    let input = outside
        .session(&db, |session| {
            let made = Input::builder(4, 5)
                .durability(Durability::MEDIUM)
                .new_in(session)
                .key();
            session.detach(made)
        })
        .unwrap();
    let run = |outside: &mut salsa::Outside<_>, db: &EventLoggerDatabase| {
        outside
            .session(db, |session| {
                {
                    let arg = session.attach(input).unwrap();
                    query_a::in_session(session, arg)
                }
                .unwrap()
            })
            .unwrap()
    };

    {
        assert_eq!(run(&mut outside, &db), 8);
    }

    {
        Input::set_value(&mut outside, input, &mut db)
            .unwrap()
            .to(3);

        assert_eq!(run(&mut outside, &db), 6);
    }
}

/// Very similar to the previous test, but the difference is that the called function
/// isn't the cycle head and that `cycle_participant` is called from
/// both the `cycle_head` and the `entry` function.
#[test_log::test]
fn nested_cycle_fewer_dependencies_in_first_iteration() {
    trait LocalNeeds:
        Needs
        + salsa::Identity<Is = EventLoggerDatabase>
        + salsa::Has<ClassLiteral<'static>>
        + salsa::Has<Scope<'static>>
        + salsa::Has<ClassLiteral_context>
        + salsa::Has<create_interned>
        + salsa::Has<cycle_head>
        + salsa::Has<cycle_outer>
        + salsa::Has<cycle_participant>
        + salsa::Has<index>
        + salsa::Has<entry>
    {
    }

    common::event_logger_database!(
        jars(
            Input,
            Output<'static>,
            query_c,
            query_d,
            ClassLiteral<'static>,
            Scope<'static>,
            ClassLiteral_context,
            create_interned,
            cycle_head,
            cycle_outer,
            cycle_participant,
            index,
            entry,
        )
    );
    impl Needs for EventLoggerDatabase {}
    impl LocalNeeds for EventLoggerDatabase {}

    #[salsa::interned(debug)]
    struct ClassLiteral<'db> {
        #[returns(copy)]
        scope: salsa::Detached<Scope<'static>, EventLoggerDatabase>,
    }

    #[salsa::tracked]
    impl<'db> ClassLiteral<'db> {
        #[salsa::tracked(returns(copy))]
        fn context<'db, 'b>(
            query: &mut salsa::Query<'db, 'b, '_, impl LocalNeeds>,
            this: salsa::Branded<'db, 'b, Self>,
        ) -> Result<u32, salsa::Stopped> {
            let scope = ClassLiteral::scope_in(query.slotted(this), query);
            // Access a field on `scope` that changed in the new revision.
            Ok(Scope::field_in(
                {
                    let made = query.attach::<Scope<'static>>(scope).unwrap();
                    query.slotted(made)
                },
                query,
            ))
        }
    }

    #[salsa::tracked(debug)]
    struct Scope<'db> {
        #[returns(copy)]
        field: u32,
    }

    #[salsa::tracked(returns(copy))]
    fn create_interned<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl LocalNeeds>,
        scope: salsa::Branded<'db, 'b, Scope<'db>>,
    ) -> Result<salsa::Detached<ClassLiteral<'static>, EventLoggerDatabase>, salsa::Stopped> {
        let scope = query.detach(scope);
        Ok({
            let made = ClassLiteral::new_in(query, scope).key();
            query.detach(made)
        })
    }

    #[derive(Eq, PartialEq, Debug)]
    struct Index {
        scope: salsa::Detached<Scope<'static>, EventLoggerDatabase>,
    }

    #[salsa::tracked(returns(copy), cycle_initial=head_initial)]
    fn cycle_head<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl LocalNeeds, salsa::Anyone, salsa::Owns>,
        input: salsa::Branded<'db, 'b, Input>,
    ) -> Result<Option<salsa::Detached<ClassLiteral<'static>, EventLoggerDatabase>>, salsa::Stopped>
    {
        let b = *cycle_outer::in_query(query, input)?;
        tracing::info!("query_b = {b:?}");

        Ok(match b {
            Some(b) => Some(b),
            None => {
                let scope = index::in_query(query, input)?.scope;
                Some(*{
                    let arg = query.attach::<Scope<'static>>(scope).unwrap();
                    create_interned::in_query(query, arg)
                }?)
            }
        })
    }

    type Head<D> = Option<salsa::Detached<ClassLiteral<'static>, <D as salsa::Identity>::Is>>;

    fn head_initial<D: LocalNeeds>(
        _query: &mut salsa::Query<'_, '_, '_, D, salsa::Anyone, salsa::Owns>,
        _id: salsa::Id,
        _last_provisional_value: Option<salsa::Provisional<'_, Head<D>>>,
        _input: Input,
    ) -> Head<D> {
        None
    }

    #[salsa::tracked(returns(copy))]
    fn cycle_outer<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl LocalNeeds>,
        input: salsa::Branded<'db, 'b, Input>,
    ) -> Result<Option<salsa::Detached<ClassLiteral<'static>, EventLoggerDatabase>>, salsa::Stopped>
    {
        Ok(*cycle_participant::in_query(query, input)?)
    }

    #[salsa::tracked(returns(copy))]
    fn cycle_participant<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl LocalNeeds>,
        input: salsa::Branded<'db, 'b, Input>,
    ) -> Result<Option<salsa::Detached<ClassLiteral<'static>, EventLoggerDatabase>>, salsa::Stopped>
    {
        let value = *cycle_head::in_query(query, input)?;
        tracing::info!("cycle_head = {value:?}");

        Ok(if let Some(value) = value {
            let class = query.attach::<ClassLiteral<'static>>(value).unwrap();
            ClassLiteral_context::in_query(query, class)?;
            Some(value)
        } else {
            None
        })
    }

    #[salsa::tracked(returns(ref))]
    fn index<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl LocalNeeds>,
        input: salsa::Branded<'db, 'b, Input>,
    ) -> Result<Index, salsa::Stopped> {
        let value = Input::value_in(query.slotted(input), query);
        let scope = Scope::new_in(query, value * 2);
        Ok(Index {
            scope: query.detach(scope.key()),
        })
    }

    #[salsa::tracked(returns(copy))]
    fn entry<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl LocalNeeds>,
        input: salsa::Branded<'db, 'b, Input>,
    ) -> Result<u32, salsa::Stopped> {
        let _ = Input::value_in(query.slotted(input), query);
        let head = *cycle_head::in_query(query, input)?;

        let participant = *cycle_participant::in_query(query, input)?;
        tracing::debug!("head: {head:?}, participant: {participant:?}");

        Ok(head
            .or(participant)
            .map(|class| {
                let made = query.attach::<ClassLiteral<'static>>(class).unwrap();
                let class = query.slotted(made);
                let scope = ClassLiteral::scope_in(class, query);
                Scope::field_in(
                    {
                        let made = query.attach::<Scope<'static>>(scope).unwrap();
                        query.slotted(made)
                    },
                    query,
                )
            })
            .unwrap_or(0))
    }

    let (mut db, mut outside) = EventLoggerDatabase::open();

    let input = outside
        .session(&db, |session| {
            let made = Input::builder(3, 5)
                .max_durability(Durability::HIGH)
                .value_durability(Durability::LOW)
                .new_in(session)
                .key();
            session.detach(made)
        })
        .unwrap();
    let run = |outside: &mut salsa::Outside<_>, db: &EventLoggerDatabase| {
        outside
            .session(db, |session| {
                {
                    let arg = session.attach(input).unwrap();
                    entry::in_session(session, arg)
                }
                .unwrap()
            })
            .unwrap()
    };

    {
        assert_eq!(run(&mut outside, &db), 6);
    }

    db.synthetic_write(&mut outside, salsa::Changeable::MEDIUM);

    {
        Input::set_value(&mut outside, input, &mut db)
            .unwrap()
            .to(4);
        assert_eq!(run(&mut outside, &db), 8);
    }
}
