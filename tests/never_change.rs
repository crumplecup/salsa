mod common;

use common::LogDatabase;
use expect_test::expect;
use salsa::{Database, Durability, Setter};
use test_log::test;

#[cfg(feature = "persistence")]
trait Needs:
    salsa::Database
    + LogDatabase
    + salsa::Has<MyInput>
    + salsa::Has<immutable_value>
    + salsa::Has<mixed_value>
    + salsa::Has<mixed_input_value>
{
}

#[cfg(not(feature = "persistence"))]
trait Needs:
    salsa::Database
    + LogDatabase
    + salsa::Has<MyInput>
    + salsa::Has<immutable_value>
    + salsa::Has<mixed_value>
    + salsa::Has<mixed_input_value>
    + salsa::Has<immutable_value_with_lru>
    + salsa::Has<value_from_lru>
{
}

/// What the queries that make outputs need: the database that they are made in is one.
trait OutputNeeds:
    Needs
    + salsa::Identity<Is = DiscardLoggerDatabase>
    + salsa::Has<Output<'static>>
    + salsa::Has<output>
    + salsa::Has<output_with_lru>
    + salsa::Has<specified>
{
}

common::logger_database!(jars(
    MyInput,
    immutable_value,
    mixed_value,
    mixed_input_value,
    #[cfg(not(feature = "persistence"))]
    immutable_value_with_lru,
    #[cfg(not(feature = "persistence"))]
    value_from_lru
));
common::discard_logger_database!(jars(MyInput, Output<'static>, immutable_value, mixed_value, mixed_input_value, #[cfg(not(feature = "persistence"))] immutable_value_with_lru, #[cfg(not(feature = "persistence"))] value_from_lru, output, output_with_lru, specified));
#[cfg(not(feature = "persistence"))]
common::execute_validate_logger_database!(jars(
    MyInput,
    immutable_value,
    mixed_value,
    mixed_input_value,
    #[cfg(not(feature = "persistence"))]
    immutable_value_with_lru,
    #[cfg(not(feature = "persistence"))]
    value_from_lru
));

impl Needs for LoggerDatabase {}
impl Needs for DiscardLoggerDatabase {}
#[cfg(not(feature = "persistence"))]
impl Needs for ExecuteValidateLoggerDatabase {}
impl OutputNeeds for DiscardLoggerDatabase {}

#[salsa::input]
struct MyInput {
    #[returns(copy)]
    value: u32,
}

#[salsa::tracked(returns(copy))]
fn immutable_value<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<u32, salsa::Stopped> {
    Ok(MyInput::value_in(query.slotted(input), query))
}

#[salsa::tracked(returns(copy))]
fn mixed_value<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    immutable_input: salsa::Branded<'db, 'b, MyInput>,
    mutable_input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<u32, salsa::Stopped> {
    Ok(*immutable_value::in_query(query, immutable_input)?
        + MyInput::value_in(query.slotted(mutable_input), query))
}

#[salsa::tracked(returns(copy))]
fn mixed_input_value<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    immutable_input: salsa::Branded<'db, 'b, MyInput>,
    mutable_input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<u32, salsa::Stopped> {
    Ok(MyInput::value_in(query.slotted(immutable_input), query)
        + MyInput::value_in(query.slotted(mutable_input), query))
}

#[salsa::tracked(returns(copy), lru = 1)]
#[cfg(not(feature = "persistence"))]
fn immutable_value_with_lru<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<u32, salsa::Stopped> {
    let value = MyInput::value_in(query.slotted(input), query);
    query
        .db()
        .push_log(format!("immutable_value_with_lru({value})"));
    Ok(value)
}

#[salsa::tracked(returns(copy))]
#[cfg(not(feature = "persistence"))]
fn value_from_lru<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<u32, salsa::Stopped> {
    let value = MyInput::value_in(query.slotted(input), query);
    query.db().push_log(format!("value_from_lru({value})"));
    Ok(*immutable_value_with_lru::in_query(query, input)?)
}

#[salsa::tracked]
struct Output<'db> {
    #[returns(copy)]
    value: u32,
}

#[salsa::tracked(returns(copy))]
fn output<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl OutputNeeds>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<salsa::Detached<Output<'static>, DiscardLoggerDatabase>, salsa::Stopped> {
    let value = MyInput::value_in(query.slotted(input), query);
    let output = Output::new_in(query, value);
    let output = specified::specify_in(query, output, value + 1);
    Ok(query.detach(output.key()))
}

#[salsa::tracked(returns(copy), lru = 1)]
fn output_with_lru<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl OutputNeeds>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<salsa::Detached<Output<'static>, DiscardLoggerDatabase>, salsa::Stopped> {
    let value = MyInput::value_in(query.slotted(input), query);
    let output = Output::new_in(query, value);
    let output = specified::specify_in(query, output, value + 1);
    Ok(query.detach(output.key()))
}

#[salsa::tracked(returns(copy), specify)]
fn specified<'db, 'b>(
    _query: &mut salsa::Query<'db, 'b, '_, impl OutputNeeds>,
    _output: salsa::Branded<'db, 'b, Output<'db>>,
) -> Result<u32, salsa::Stopped> {
    Ok(0)
}

fn new_input<Db>(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    value: u32,
) -> salsa::Detached<MyInput, Db>
where
    Db: salsa::Database + salsa::Identity<Is = Db> + salsa::Has<MyInput>,
{
    outside
        .session(db, |session| {
            let made = MyInput::new_in(session, value).key();
            session.detach(made)
        })
        .unwrap()
}

fn never_change_input<Db>(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    value: u32,
) -> salsa::Detached<MyInput, Db>
where
    Db: salsa::Database + salsa::Identity<Is = Db> + salsa::Has<MyInput>,
{
    outside
        .session(db, |session| {
            let input = MyInput::builder(value)
                .durability(Durability::NEVER_CHANGE)
                .new_in(session);
            session.detach(input.key())
        })
        .unwrap()
}

/// What `mixed_value` gives for the two inputs.
#[cfg(not(feature = "persistence"))]
fn mixed<Db: Needs + salsa::Identity<Is = Db>>(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    a: salsa::Detached<MyInput, Db>,
    b: salsa::Detached<MyInput, Db>,
) -> u32 {
    outside
        .session(db, |session| {
            mixed_value::in_session(
                session,
                session.attach(a).unwrap(),
                session.attach(b).unwrap(),
            )
            .unwrap()
        })
        .unwrap()
}

/// What `mixed_input_value` gives for the two inputs.
#[cfg(all(not(feature = "persistence"), feature = "salsa_unstable"))]
fn mixed_input<Db: Needs + salsa::Identity<Is = Db>>(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    a: salsa::Detached<MyInput, Db>,
    b: salsa::Detached<MyInput, Db>,
) -> u32 {
    outside
        .session(db, |session| {
            mixed_input_value::in_session(
                session,
                session.attach(a).unwrap(),
                session.attach(b).unwrap(),
            )
            .unwrap()
        })
        .unwrap()
}

/// The value of the output that the query gives, and what is specified of it.
fn read_output(
    outside: &mut salsa::Outside<DiscardLoggerDatabase>,
    db: &DiscardLoggerDatabase,
    run: impl for<'s, 'b> FnOnce(
        &mut salsa::Session<'s, 'b, '_, DiscardLoggerDatabase, salsa::Outer>,
    ) -> salsa::Detached<Output<'static>, DiscardLoggerDatabase>,
) -> (u32, u32) {
    outside
        .session(db, |session| {
            let ran = run(session);
            let output = session.attach::<Output<'static>>(ran).unwrap();
            (
                Output::value_in(session.slotted(output), session),
                specified::in_session(session, output).unwrap(),
            )
        })
        .unwrap()
}

#[test]
#[cfg(not(feature = "persistence"))]
fn skip_dependency_edge_to_never_change_query() {
    let (mut db, mut outside) = ExecuteValidateLoggerDatabase::open();
    let immutable_input = never_change_input(&mut outside, &db, 10);
    let mutable_input = new_input(&mut outside, &db, 20);

    assert_eq!(mixed(&mut outside, &db, immutable_input, mutable_input), 30);
    db.assert_logs(expect![[r#"
        [
            "salsa_event(WillExecute { database_key: mixed_value(Id(80)) })",
            "salsa_event(WillExecute { database_key: immutable_value(Id(0)) })",
        ]"#]]);

    db.synthetic_write(&mut outside, salsa::Changeable::LOW);

    assert_eq!(mixed(&mut outside, &db, immutable_input, mutable_input), 30);
    db.assert_logs(expect![[r#"
        [
            "salsa_event(DidValidateMemoizedValue { database_key: mixed_value(Id(80)) })",
        ]"#]]);
}

#[test]
#[cfg(all(not(feature = "persistence"), feature = "salsa_unstable"))]
fn skip_dependency_edge_to_never_change_input() {
    let (mut db, mut outside) = LoggerDatabase::open();
    let immutable_input = never_change_input(&mut outside, &db, 10);
    let mutable_input = new_input(&mut outside, &db, 20);

    assert_eq!(mixed(&mut outside, &db, immutable_input, mutable_input), 30);
    assert_eq!(
        mixed_input(&mut outside, &db, immutable_input, mutable_input),
        30
    );

    let memory_usage = salsa::MemoryUsageExt::memory_usage(&mut db, &mut outside);
    assert_eq!(
        memory_usage.queries["mixed_input_value"].size_of_metadata(),
        memory_usage.queries["mixed_value"].size_of_metadata()
    );
}

#[test]
fn never_change_input_cannot_be_mutated() {
    let (mut db, mut outside) = LoggerDatabase::open();
    let input = never_change_input(&mut outside, &db, 10);

    // A field that never changes is refused where the setter is asked for: nothing is written.
    let refused = MyInput::set_value(&mut outside, input, &mut db)
        .err()
        .unwrap();
    assert_eq!(refused, salsa::NeverChanges);
}

#[test]
#[cfg(not(feature = "persistence"))]
fn callers_can_omit_edges_to_never_change_lru_queries() {
    let (mut db, mut outside) = LoggerDatabase::open();
    let input1 = never_change_input(&mut outside, &db, 10);
    let input2 = never_change_input(&mut outside, &db, 20);
    let from_lru = |outside: &mut salsa::Outside<LoggerDatabase>,
                    db: &LoggerDatabase,
                    input: salsa::Detached<MyInput, LoggerDatabase>| {
        outside
            .session(db, |session| {
                value_from_lru::in_session(session, session.attach(input).unwrap()).unwrap()
            })
            .unwrap()
    };
    let with_lru = |outside: &mut salsa::Outside<LoggerDatabase>,
                    db: &LoggerDatabase,
                    input: salsa::Detached<MyInput, LoggerDatabase>| {
        outside
            .session(db, |session| {
                immutable_value_with_lru::in_session(session, session.attach(input).unwrap())
                    .unwrap()
            })
            .unwrap()
    };

    assert_eq!(from_lru(&mut outside, &db, input1), 10);
    assert_eq!(with_lru(&mut outside, &db, input2), 20);
    db.clear_logs();

    db.synthetic_write(&mut outside, salsa::Changeable::HIGH);

    assert_eq!(from_lru(&mut outside, &db, input1), 10);
    db.assert_logs(expect!["[]"]);

    assert_eq!(with_lru(&mut outside, &db, input1), 10);
    db.assert_logs(expect![[r#"
        [
            "immutable_value_with_lru(10)",
        ]"#]]);
}

#[test]
fn never_change_lru_query_recreates_outputs_after_eviction() {
    let (mut db, mut outside) = DiscardLoggerDatabase::open();
    let input1 = never_change_input(&mut outside, &db, 10);
    let input2 = never_change_input(&mut outside, &db, 20);
    let make = |input: salsa::Detached<MyInput, DiscardLoggerDatabase>| {
        move |session: &mut salsa::Session<'_, '_, '_, DiscardLoggerDatabase, salsa::Outer>| {
            output_with_lru::in_session(session, session.attach(input).unwrap()).unwrap()
        }
    };

    assert_eq!(read_output(&mut outside, &db, make(input1)), (10, 11));
    assert_eq!(read_output(&mut outside, &db, make(input2)), (20, 21));

    db.synthetic_write(&mut outside, salsa::Changeable::HIGH);

    assert_eq!(read_output(&mut outside, &db, make(input1)), (10, 11));
}

#[test]
fn becoming_never_change_preserves_recreated_outputs() {
    let (mut db, mut outside) = DiscardLoggerDatabase::open();
    let input = new_input(&mut outside, &db, 10);
    let make = || {
        move |session: &mut salsa::Session<'_, '_, '_, DiscardLoggerDatabase, salsa::Outer>| {
            output::in_session(session, session.attach(input).unwrap()).unwrap()
        }
    };

    assert_eq!(read_output(&mut outside, &db, make()), (10, 11));

    MyInput::set_value(&mut outside, input, &mut db)
        .unwrap()
        .with_durability(Durability::NEVER_CHANGE)
        .to(10);

    assert_eq!(read_output(&mut outside, &db, make()), (10, 11));

    db.synthetic_write(&mut outside, salsa::Changeable::LOW);

    assert_eq!(read_output(&mut outside, &db, make()), (10, 11));
    db.assert_logs(expect!["[]"]);
}
