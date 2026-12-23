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
fn query_c(db: &impl Needs, input: Input) -> u32 {
    query_d(db, input)
}

#[salsa::tracked(returns(copy))]
fn query_d(db: &impl Needs, input: Input) -> u32 {
    let value = query_c(db, input);
    if value < input.max(db) * 2 {
        // Only the first iteration depends on value but the entire
        // cycle must re-run if input changes.
        let result = value + input.value(db);
        Output::new(db, result);
        result
    } else {
        value
    }
}

fn query_a_initial(
    _db: &impl Needs,
    _id: salsa::Id,
    _last_provisional_value: Option<&u32>,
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
    fn query_a(db: &impl LocalNeeds, input: Input) -> u32 {
        query_b(db, input)
    }

    #[salsa::tracked(returns(copy))]
    fn query_b(db: &impl LocalNeeds, input: Input) -> u32 {
        let value = query_a(db, input);

        if value < input.max(db) {
            // Only the first iteration depends on value but the entire
            // cycle must re-run if input changes.
            value + input.value(db)
        } else {
            value
        }
    }

    let mut db = EventLoggerDatabase::default();

    let input = Input::builder(4, 5).durability(Durability::MEDIUM).new(&db);

    {
        let result = query_a(&db, input);

        assert_eq!(result, 8);
    }

    {
        input.set_value(&mut db).to(3);

        let result = query_a(&db, input);
        assert_eq!(result, 6);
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
        fn context(self, db: &'db impl LocalNeeds) -> u32 {
            let scope = self.scope(db).to_db(db);

            // Access a field on `scope` that changed in the new revision.
            scope.field(db)
        }
    }

    #[salsa::tracked(debug)]
    struct Scope<'db> {
        #[returns(copy)]
        field: u32,
    }

    #[salsa::tracked(returns(copy))]
    fn create_interned<'db>(
        db: &'db impl LocalNeeds,
        scope: Scope<'db>,
    ) -> salsa::Detached<ClassLiteral<'static>, _> {
        salsa::with_query(db, |query| {
            let scope = query.detach(query.adopt(scope).unwrap());
            query.detach(query.adopt(ClassLiteral::new(db, scope)).unwrap())
        })
        .unwrap()
    }

    #[derive(Eq, PartialEq, Debug)]
    struct Index {
        scope: salsa::Detached<Scope<'static>, EventLoggerDatabase>,
    }

    #[salsa::tracked(returns(copy), cycle_initial=head_initial)]
    fn cycle_head(
        db: &impl LocalNeeds,
        input: Input,
    ) -> Option<salsa::Detached<ClassLiteral<'static>, _>> {
        let b = cycle_outer(db, input);
        tracing::info!("query_b = {b:?}");

        b.or_else(|| {
            let index = index(db, input);
            Some(create_interned(db, index.scope.to_db(db)))
        })
    }

    fn head_initial<D: LocalNeeds>(
        _db: &D,
        _id: salsa::Id,
        _last_provisional_value: Option<
            &Option<salsa::Detached<ClassLiteral<'static>, <D as salsa::Identity>::Is>>,
        >,
        _input: Input,
    ) -> Option<salsa::Detached<ClassLiteral<'static>, <D as salsa::Identity>::Is>> {
        None
    }

    #[salsa::tracked(returns(copy))]
    fn cycle_outer(
        db: &impl LocalNeeds,
        input: Input,
    ) -> Option<salsa::Detached<ClassLiteral<'static>, _>> {
        cycle_participant(db, input)
    }

    #[salsa::tracked(returns(copy))]
    fn cycle_participant(
        db: &impl LocalNeeds,
        input: Input,
    ) -> Option<salsa::Detached<ClassLiteral<'static>, _>> {
        let value = cycle_head(db, input);
        tracing::info!("cycle_head = {value:?}");

        if let Some(value) = value {
            value.to_db(db).context(db);
            Some(value)
        } else {
            None
        }
    }

    #[salsa::tracked(returns(ref))]
    fn index(db: &impl LocalNeeds, input: Input) -> Index {
        let scope = Scope::new(db, input.value(db) * 2);
        Index {
            scope: salsa::with_query(db, |query| query.detach(query.adopt(scope).unwrap()))
                .unwrap(),
        }
    }

    #[salsa::tracked(returns(copy))]
    fn entry(db: &impl LocalNeeds, input: Input) -> u32 {
        let _ = input.value(db);
        let head = cycle_head(db, input);

        let participant = cycle_participant(db, input);
        tracing::debug!("head: {head:?}, participant: {participant:?}");

        head.or(participant)
            .map(|class| class.to_db(db).scope(db).to_db(db).field(db))
            .unwrap_or(0)
    }

    let mut db = EventLoggerDatabase::default();

    let input = Input::builder(3, 5)
        .max_durability(Durability::HIGH)
        .value_durability(Durability::LOW)
        .new(&db);

    {
        let result = entry(&db, input);

        assert_eq!(result, 6);
    }

    db.synthetic_write(Durability::MEDIUM);

    {
        input.set_value(&mut db).to(4);
        let result = entry(&db, input);
        assert_eq!(result, 8);
    }
}
