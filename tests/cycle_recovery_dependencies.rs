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
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<u32, salsa::Stopped> {
    Ok(*query::in_query(query, input)?)
}

#[salsa::tracked(returns(copy), cycle_fn=cycle_fn, cycle_initial=cycle_initial)]
fn query<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<u32, salsa::Stopped> {
    let val = *self::query::in_query(query, input)?;
    Ok(if val < 5 { val + 1 } else { val })
}

fn cycle_initial(
    _query: &mut salsa::Query<'_, '_, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    _id: salsa::Id,
    _last_provisional_value: Option<salsa::Provisional<'_, u32>>,
    _input: Input,
) -> u32 {
    0
}

fn cycle_fn(
    query: &mut salsa::Query<'_, '_, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    _cycle: &salsa::Cycle,
    _last_provisional_value: salsa::Provisional<'_, u32>,
    value: u32,
    input: Input,
) -> u32 {
    // Read for the dependency that it records.
    Input::value_in(query.slotted(query.adopt(input).unwrap()), query);
    value
}

#[test_log::test]
fn the_test() {
    let (mut db, mut outside) = EventLoggerDatabase::open();

    let input = outside
        .session(&db, |session| {
            let made = Input::new_in(session, 1).key();
            session.detach(made)
        })
        .unwrap();
    let run = |outside: &mut salsa::Outside<_>, db: &EventLoggerDatabase| {
        outside
            .session(db, |session| {
                entry::in_session(session, session.attach(input).unwrap()).unwrap()
            })
            .unwrap()
    };
    assert_eq!(run(&mut outside, &db), 5);
    db.assert_logs_len(16);

    Input::set_value(&mut outside, input, &mut db)
        .unwrap()
        .to(2);
    assert_eq!(run(&mut outside, &db), 5);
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
