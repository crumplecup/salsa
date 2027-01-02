#![allow(warnings)]

use common::{HasLogger, LogDatabase, Logger};
use expect_test::expect;
use salsa::plumbing::HasStorage;
use salsa::{Database, Durability, Event, EventKind, Setter};

mod common;

trait Needs: salsa::Database + salsa::Has<MyInput> + salsa::Has<tracked_fn> {}

common::event_logger_database!(jars(MyInput, tracked_fn));

impl Needs for EventLoggerDatabase {}

#[salsa::input]
struct MyInput {
    #[returns(copy)]
    field: u32,
}

#[salsa::tracked(returns(copy))]
fn tracked_fn<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<u32, salsa::Stopped> {
    Ok(MyInput::field_in(query.slotted(input), query) * 2)
}

fn run(
    outside: &mut salsa::Outside<EventLoggerDatabase>,
    db: &EventLoggerDatabase,
    input: salsa::Detached<MyInput, EventLoggerDatabase>,
) -> u32 {
    outside
        .session(db, |session| {
            tracked_fn::in_session(session, session.attach(input).unwrap()).unwrap()
        })
        .unwrap()
}

#[test]
fn execute() {
    let (mut db, mut outside) = EventLoggerDatabase::open();
    let [input_low, input_high] = outside
        .session(&db, |session| {
            [
                MyInput::new_in(session, 22),
                MyInput::builder(2200)
                    .durability(Durability::HIGH)
                    .new_in(session),
            ]
            .map(|input| session.detach(input.key()))
        })
        .unwrap()
        .map(|detached| detached);

    assert_eq!(run(&mut outside, &db, input_low), 44);
    assert_eq!(run(&mut outside, &db, input_high), 4400);

    db.assert_logs(expect![[r#"
        [
            "WillCheckCancellation",
            "WillExecute { database_key: tracked_fn(Id(0)) }",
            "WillCheckCancellation",
            "WillExecute { database_key: tracked_fn(Id(1)) }",
        ]"#]]);

    db.synthetic_write(&mut outside, salsa::Changeable::LOW);

    assert_eq!(run(&mut outside, &db, input_low), 44);
    assert_eq!(run(&mut outside, &db, input_high), 4400);

    // FIXME: There's currently no good way to verify whether an input was validated using shallow or deep comparison.
    // All we can do for now is verify that the values were validated.
    // Note: It maybe confusing why it validates `input_high` when the write has `Durability::LOW`.
    // This is because all values must be validated whenever a write occurs. It doesn't mean that it
    // executed the query.
    db.assert_logs(expect![[r#"
        [
            "DidSetCancellationFlag",
            "WillCheckCancellation",
            "DidValidateMemoizedValue { database_key: tracked_fn(Id(0)) }",
            "WillCheckCancellation",
            "DidValidateMemoizedValue { database_key: tracked_fn(Id(1)) }",
        ]"#]]);
}
