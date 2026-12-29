//! Queries or inputs read within the cycle recovery function
//! are tracked on the cycle function and don't "leak" into the
//! function calling the query with cycle handling.

use expect_test::expect;
use salsa::Setter as _;

use crate::common::LogDatabase;

mod common;

trait Needs: salsa::Database + salsa::Has<Input> + salsa::Has<entry> + salsa::Has<query> {}

common::event_logger_database!(jars(Input, entry, query));

impl Needs for EventLoggerDatabase {}

#[salsa::input]
struct Input {
    #[returns(copy)]
    value: u32,
}

#[salsa::tracked(returns(copy))]
fn entry<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<u32, salsa::Failed> {
    Ok(*query::in_query(query, input)?)
}

#[salsa::tracked(returns(copy), cycle_fn=cycle_fn, cycle_initial=cycle_initial)]
fn query<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<u32, salsa::Failed> {
    let val = *self::query::in_query(query, input)?;
    Ok(if val < 5 { val + 1 } else { val })
}

fn cycle_initial(
    _db: &impl Needs,
    _id: salsa::Id,
    _last_provisional_value: Option<&Result<u32, salsa::Failed>>,
    _input: Input,
) -> Result<u32, salsa::Failed> {
    Ok(0)
}

fn cycle_fn(
    db: &impl Needs,
    _cycle: &salsa::Cycle,
    _last_provisional_value: &Result<u32, salsa::Failed>,
    value: Result<u32, salsa::Failed>,
    input: Input,
) -> Result<u32, salsa::Failed> {
    salsa::with_query(db, |query| {
        Input::value_in(query.slotted(query.adopt(input).unwrap()), query)
    })
    .unwrap();
    value
}

#[test_log::test]
fn the_test() {
    let mut db = EventLoggerDatabase::default();

    let input = salsa::with_session(&db, |session| {
        session.detach(Input::new_in(session, 1).key()).to_db(&db)
    })
    .unwrap();
    let run = |db: &EventLoggerDatabase| {
        salsa::with_session(db, |session| {
            entry::in_session(session, session.adopt(input).unwrap()).unwrap()
        })
        .unwrap()
    };
    assert_eq!(run(&db), 5);
    db.assert_logs_len(16);

    input.set_value(&mut db).to(2);
    assert_eq!(run(&db), 5);
    db.assert_logs(expect![[r#"
        [
            "DidSetCancellationFlag",
            "WillCheckCancellation",
            "WillCheckCancellation",
            "WillExecute { database_key: query(Id(0)) }",
            "WillCheckCancellation",
            "WillIterateCycle { database_key: query(Id(0)), iteration: 1 }",
            "WillCheckCancellation",
            "WillIterateCycle { database_key: query(Id(0)), iteration: 2 }",
            "WillCheckCancellation",
            "WillIterateCycle { database_key: query(Id(0)), iteration: 3 }",
            "WillCheckCancellation",
            "WillIterateCycle { database_key: query(Id(0)), iteration: 4 }",
            "WillCheckCancellation",
            "WillIterateCycle { database_key: query(Id(0)), iteration: 5 }",
            "WillCheckCancellation",
            "DidFinalizeCycle { database_key: query(Id(0)), iteration: 5 }",
            "DidValidateMemoizedValue { database_key: entry(Id(0)) }",
        ]"#]]);
}
